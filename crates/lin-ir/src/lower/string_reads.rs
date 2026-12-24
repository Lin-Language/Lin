//! Index reads of a string in a counted loop.
//!
//! `s.charCode(i)` and `s.at(i)` test on every read that `s` is all ASCII and `i` is in range, and
//! call the runtime otherwise. Where `i` is the element of a `range` and `s` cannot change while the
//! loop runs, one test of the range before the loop answers for every read, so the loop is lowered
//! twice: with reads that load the byte and nothing else, and as written.

use std::collections::HashSet;

use lin_check::typed_ir::{for_each_child_mut, TypedExpr, TypedStmt};

use crate::monomorphize::collect_local_slots_expr;

use super::packed_source::node_count;
use super::*;

/// The most nodes of callbacks and initial value worth emitting twice.
const MAX_DUPLICATED_NODES: usize = 48;

const WRAPPERS: [(&str, &str); 2] =
    [("std_string_charCode", "lin_string_ascii_code"), ("std_string_at", "lin_string_ascii_char")];
const INTRINSICS: [(&str, &str); 2] =
    [("lin_string_char_code", "lin_string_ascii_code"), ("lin_string_char_at", "lin_string_ascii_char")];

/// The unchecked read a call of `func` turns into.
fn ascii_read(func: &TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<&'static str> {
    let TypedExpr::LocalGet { slot, .. } = func else { return None };
    if let Some(intrinsic) = builder.intrinsic_slots.get(slot) {
        return INTRINSICS.iter().find(|(read, _)| read == intrinsic).map(|(_, ascii)| *ascii);
    }
    let (symbol, _) = ctx.import_fn_slots.get(slot)?;
    if ctx.replaced_syms.contains(symbol) {
        return None;
    }
    WRAPPERS.iter().find(|(read, _)| read == symbol).map(|(_, ascii)| *ascii)
}

/// Whether `slot` holds one string from before the loop to its end: it is stored as a `String`, which
/// a read's narrowed type does not show, it is bound outside the callback, and nothing assigns it.
fn unchanging(slot: usize, inner: &HashSet<usize>, builder: &FuncBuilder, ctx: &LowerCtx) -> bool {
    let stored = match builder.slots.get(&slot) {
        Some(temp) => builder.temp_types.get(temp),
        None => ctx.global_val_slots.get(&slot),
    };
    matches!(stored, Some(Type::Str))
        && !inner.contains(&slot)
        && !ctx.global_var_slots.contains(&slot)
        && !ctx.mutable_cell_slots.contains(&slot)
}

/// Points each read `s.f(index)` in `e` at its unchecked form, and records `s`.
fn retarget(
    e: &mut TypedExpr,
    index: usize,
    inner: &HashSet<usize>,
    reads: &mut Vec<(usize, TypedExpr)>,
    fresh: &mut Vec<(usize, &'static str)>,
    builder: &FuncBuilder,
    ctx: &mut LowerCtx,
) {
    if let TypedExpr::Call { func, args, partial: false, .. } = e {
        if let [string @ TypedExpr::LocalGet { slot, .. }, TypedExpr::LocalGet { slot: at, .. }] = args.as_slice() {
            let slot = *slot;
            if *at == index && matches!(string.ty(), Type::Str) && unchanging(slot, inner, builder, ctx) {
                if let Some(ascii) = ascii_read(func, builder, ctx) {
                    if !reads.iter().any(|(s, _)| *s == slot) {
                        reads.push((slot, string.clone()));
                    }
                    let to = ctx.fresh_slot();
                    fresh.push((to, ascii));
                    let TypedExpr::LocalGet { slot: callee, .. } = func.as_mut() else { unreachable!("a named read") };
                    *callee = to;
                }
            }
        }
    }
    for_each_child_mut(e, &mut |c| retarget(c, index, inner, reads, fresh, builder, ctx));
}

pub(crate) fn version_over_string_reads(
    name: &str,
    args: &[TypedExpr],
    result_type: &Type,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Temp> {
    let (mut callback, mut element) = match name {
        "lin_for" | "lin_some" | "lin_every" | "lin_find" if args.len() == 2 => (&args[1], 0),
        "lin_reduce" if args.len() == 3 => (&args[2], 1),
        _ => return None,
    };
    // Down the chain to the `range`: the callback applied to it is the one that sees its elements.
    let mut source = &args[0];
    let mut depth = 0;
    let mut copied = vec![callback];
    copied.extend((name == "lin_reduce").then(|| &args[1]));
    let (start, end) = loop {
        match range_for_bounds(source, builder, ctx) {
            Some((start, end, None)) => break (start.clone(), end.clone()),
            Some(_) => return None,
            None => {}
        }
        let step = combinator_callee_name(source, builder, ctx)?;
        let TypedExpr::Call { args: inner, .. } = source else { return None };
        if !matches!(step, "map" | "filter") || inner.len() != 2 {
            return None;
        }
        (callback, element) = (&inner[1], 0);
        copied.push(callback);
        source = &inner[0];
        depth += 1;
    };
    if matches!(&start, TypedExpr::LocalGet { slot, .. } if ctx.string_read_ranges.contains(slot)) {
        return None;
    }
    let TypedExpr::Function { params, .. } = callback else { return None };
    let index = params.get(element)?.slot;
    let nodes = copied.into_iter().map(|e| match e {
        TypedExpr::Function { body, .. } => node_count(body),
        other => node_count(other),
    });
    if nodes.sum::<Option<usize>>()? > MAX_DUPLICATED_NODES {
        return None;
    }
    let mut ascii_callback = callback.clone();
    let (mut reads, mut fresh) = (Vec::new(), Vec::new());
    let TypedExpr::Function { params, body, .. } = &mut ascii_callback else { unreachable!("matched above") };
    let mut inner: HashSet<usize> = params.iter().map(|p| p.slot).collect();
    collect_local_slots_expr(body, &mut inner);
    retarget(body, index, &inner, &mut reads, &mut fresh, builder, ctx);
    if reads.is_empty() {
        return None;
    }

    let span = source.span();
    let local = |slot: usize, ty: &Type| TypedExpr::LocalGet { slot, ty: ty.clone(), span };
    let bind = |slot: usize, value: TypedExpr| TypedStmt::Val {
        slot, name: None, ty: value.ty(), value, annotated: false, span,
    };
    let [from, to, combinator, covers] = std::array::from_fn(|_| ctx.fresh_slot());
    ctx.string_read_ranges.insert(from);
    builder.intrinsic_slots.insert(combinator, name.to_string());
    builder.intrinsic_slots.insert(covers, "lin_string_ascii_covers".to_string());
    builder.intrinsic_slots.extend(fresh.iter().map(|(slot, read)| (*slot, read.to_string())));

    let bounds = [local(from, &Type::Int32), local(to, &Type::Int32)];
    // The type the loop itself coerces its bounds to.
    let int32 = |bound: TypedExpr| {
        let from = bound.ty();
        if from == Type::Int32 {
            return bound;
        }
        TypedExpr::Coerce { expr: Box::new(bound), from, to: Type::Int32, span }
    };
    let over = |with: Option<&TypedExpr>| {
        let mut args = args.to_vec();
        let mut call_args = &mut args;
        for _ in 0..depth {
            let TypedExpr::Call { args: inner, .. } = &mut call_args[0] else { unreachable!("a chain step is a call") };
            call_args = inner;
        }
        if let Some(with) = with {
            let at = if depth == 0 && name == "lin_reduce" { 2 } else { 1 };
            call_args[at] = with.clone();
        }
        let TypedExpr::Call { args: range, .. } = &mut call_args[0] else { unreachable!("the chain ends at a range") };
        range[0] = bounds[0].clone();
        range[1] = bounds[1].clone();
        TypedExpr::Call {
            func: Box::new(local(combinator, &Type::Null)),
            args,
            result_type: result_type.clone(),
            is_tail: false,
            partial: false,
            span,
        }
    };
    let cond = reads
        .iter()
        .map(|(_, string)| TypedExpr::Call {
            func: Box::new(local(covers, &Type::Null)),
            args: vec![string.clone(), bounds[0].clone(), bounds[1].clone()],
            result_type: Type::Bool,
            is_tail: false,
            partial: false,
            span,
        })
        .reduce(|all, one| TypedExpr::If {
            cond: Box::new(all),
            then_br: Box::new(one),
            else_br: Box::new(TypedExpr::BoolLit(false, span)),
            result_type: Type::Bool,
            span,
        })?;
    let versioned = TypedExpr::Block {
        stmts: vec![bind(from, int32(start)), bind(to, int32(end))],
        expr: Box::new(TypedExpr::If {
            cond: Box::new(cond),
            then_br: Box::new(over(Some(&ascii_callback))),
            else_br: Box::new(over(None)),
            result_type: result_type.clone(),
            span,
        }),
        ty: result_type.clone(),
        span,
    };
    Some(lower_expr(&versioned, builder, ctx))
}
