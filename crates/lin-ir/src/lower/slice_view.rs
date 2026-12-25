//! A `take`, `drop` or `slice` that is only read is a view of its source instead of a copy of it.
//!
//! That needs two things: the list made must go nowhere it could be kept, so it is only indexed or
//! passed to a stdlib function that reads its argument and answers with something else, or to a
//! function of the program that does no more with it; and no list may be written while it lives,
//! since the copy would not have seen the write. No list can be written that nothing else can reach:
//! one made here and only ever read through its own name.

use super::*;
use crate::ir::ListRange;
use crate::lower::joined_ranges::{operand, peel_widening, Operand};
use crate::monomorphize::for_each_child;

/// Stdlib functions that only read the list given as their first argument and keep no hold of it.
const READERS: &[&str] = &[
    "length", "for", "map", "filter", "reduce", "some", "every", "find", "findMap", "findIndex", "indexOf", "contains", "min",
    "max", "sum", "product", "join",
];

/// The slice `expr` makes, when its result can be a view.
fn viewable<'a>(expr: &'a TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<Operand<'a>> {
    let ty = expr.ty();
    if !matches!(ty, Type::Array(_)) {
        return None;
    }
    let operand = operand(expr, &ty, builder, ctx)?;
    (operand.range != ListRange::Whole && matches!(operand.list.ty(), Type::Array(_))).then_some(operand)
}

/// The name of the stdlib function `func` refers to.
pub(crate) fn callee_name(func: &TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<String> {
    let TypedExpr::LocalGet { slot, .. } = func else { return None };
    if let Some(name) = ctx.combinator_spec_slots.get(slot) {
        return Some(name.to_string());
    }
    if let Some(intrinsic) = builder.intrinsic_slots.get(slot) {
        return Some(intrinsic.strip_prefix("lin_").unwrap_or(intrinsic).to_string());
    }
    if let Some(name) = ctx.reader_spec_slots.get(slot) {
        return Some(name.to_string());
    }
    let (symbol, _) = ctx.import_fn_slots.get(slot)?;
    let base = symbol.split('$').next().unwrap_or(symbol);
    let name = ["std_array_", "std_iter_", "std_string_"].iter().find_map(|module| base.strip_prefix(module))?;
    Some(name.to_string())
}

pub(crate) fn is_reader(func: &TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> bool {
    callee_name(func, builder, ctx).is_some_and(|name| READERS.contains(&name.as_str()))
}

/// Whether the call hands its first argument to something that keeps no hold of it. A tail call
/// would leave the frame the view's header lives in.
fn takes_view(func: &TypedExpr, is_tail: bool, builder: &FuncBuilder, ctx: &LowerCtx) -> bool {
    // A test's mock of a function is not the body looked at.
    is_reader(func, builder, ctx) || !is_tail && ctx.replaced_syms.is_empty() && ctx.effects.keeps_no_hold(func, 0)
}

/// The reader `base` names, for tagging a specialisation of one.
pub(crate) fn reader_name(base: &str) -> Option<&'static str> {
    READERS.iter().copied().find(|name| *name == base)
}

fn is_slot(expr: &TypedExpr, slot: usize) -> bool {
    matches!(peel_widening(expr), TypedExpr::LocalGet { slot: s, .. } if *s == slot)
}

/// Whether every use of the list in `slot` within `expr` only reads it.
fn only_read(slot: usize, expr: &TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> bool {
    match expr {
        TypedExpr::LocalGet { slot: s, .. } => *s != slot,
        TypedExpr::LocalSet { slot: s, value, .. } => *s != slot && only_read(slot, value, builder, ctx),
        TypedExpr::Index { object, key, .. } if is_slot(object, slot) => only_read(slot, key, builder, ctx),
        TypedExpr::Call { func, args, partial: false, is_tail, .. }
            if args.first().is_some_and(|list| is_slot(list, slot)) && takes_view(func, *is_tail, builder, ctx) =>
        {
            args[1..].iter().all(|a| only_read(slot, a, builder, ctx))
        }
        TypedExpr::Function { captures, .. } => captures.iter().all(|c| c.outer_slot != slot),
        _ => {
            let mut ok = true;
            for_each_child(expr, &mut |child| ok = ok && only_read(slot, child, builder, ctx));
            ok
        }
    }
}

/// Stdlib functions that answer with a list of their own, never one somebody else holds.
const MAKERS: &[&str] = &["map", "filter", "sort", "sortBy", "reverse", "slice", "take", "drop"];

/// Remember `slot`, bound to `value` ahead of `rest` and `result`, when the list it names is made
/// there and every use of the name only reads it.
pub(crate) fn note_private_list(
    slot: usize,
    value: &TypedExpr,
    rest: &[TypedStmt],
    result: Option<&TypedExpr>,
    builder: &FuncBuilder,
    ctx: &mut LowerCtx,
) {
    let made = match peel_widening(value) {
        TypedExpr::MakeArray { .. } => true,
        TypedExpr::Call { func, partial: false, .. } => {
            callee_name(func, builder, ctx).is_some_and(|name| MAKERS.contains(&name.as_str()))
        }
        _ => false,
    };
    // A test's mock of one of those may hand out a list it keeps.
    if !made || !matches!(value.ty(), Type::Array(_)) || ctx.global_val_slots.contains_key(&slot) || !ctx.replaced_syms.is_empty() {
        return;
    }
    let read = |e: &TypedExpr| reads_only(slot, e, builder, ctx);
    let stays = rest.iter().all(|stmt| match stmt {
        TypedStmt::Expr(e) => read(e),
        TypedStmt::Val { value, .. } | TypedStmt::Var { value, .. } => read(value),
        _ => false,
    });
    if stays && result.is_none_or(read) {
        ctx.private_lists.insert(slot);
    }
}

/// Whether every use of the name `slot` in `expr`, in the functions written there too, reads the
/// list and gives nobody else a hold of it.
fn reads_only(slot: usize, expr: &TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> bool {
    let all = |args: &[TypedExpr]| args.iter().all(|a| reads_only(slot, a, builder, ctx));
    match expr {
        TypedExpr::LocalGet { slot: s, .. } => *s != slot,
        TypedExpr::LocalSet { slot: s, value, .. } => *s != slot && reads_only(slot, value, builder, ctx),
        TypedExpr::Index { object, key, .. } if is_slot(object, slot) => reads_only(slot, key, builder, ctx),
        TypedExpr::Call { func, args, partial: false, .. }
            if args.first().is_some_and(|list| is_slot(list, slot))
                && callee_name(func, builder, ctx)
                    .is_some_and(|name| READERS.contains(&name.as_str()) || MAKERS.contains(&name.as_str())) =>
        {
            all(&args[1..])
        }
        TypedExpr::Function { params, body, .. } => {
            params.iter().filter_map(|p| p.default.as_deref()).all(|d| reads_only(slot, d, builder, ctx))
                && reads_only(slot, body, builder, ctx)
        }
        _ => {
            let mut ok = true;
            for_each_child(expr, &mut |child| ok = ok && reads_only(slot, child, builder, ctx));
            ok
        }
    }
}

fn private(list: &TypedExpr, ctx: &LowerCtx) -> bool {
    matches!(peel_widening(list), TypedExpr::LocalGet { slot, .. } if ctx.private_lists.contains(slot))
}

fn emit(operand: &Operand, ty: &Type, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Temp {
    let list = lower_expr(operand.list, builder, ctx);
    let mut bounds: Vec<Temp> = operand.bounds.iter().map(|b| lower_expr(b, builder, ctx)).collect();
    // `slice` without an end runs to the end of the list.
    let missing = if operand.range == ListRange::Slice { i32::MAX } else { 0 };
    while bounds.len() < 2 {
        let fill = if bounds.is_empty() { 0 } else { missing.into() };
        bounds.push(builder.const_temp(Const::Int(fill, Type::Int32)));
    }
    let dst = builder.alloc_temp(ty.clone());
    builder.emit(Instruction::CallIntrinsic {
        dst,
        intrinsic: Intrinsic::ListView { range: operand.range },
        args: vec![list, bounds[0], bounds[1]],
        ret_ty: ty.clone(),
    });
    dst
}

/// `val slot = value`, followed by `rest` and `result`, as a view when that cannot be told from the
/// copy.
pub(crate) fn lower_view_binding(
    slot: usize,
    value: &TypedExpr,
    rest: &[TypedStmt],
    result: Option<&TypedExpr>,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> bool {
    // What a test replaces is not the body whose writes were looked at.
    if ctx.global_val_slots.contains_key(&slot) || !ctx.replaced_syms.is_empty() {
        return false;
    }
    let Some(operand) = viewable(value, builder, ctx) else { return false };
    let after: Vec<&TypedExpr> = rest
        .iter()
        .map(|stmt| match stmt {
            TypedStmt::Expr(e) => Some(e),
            TypedStmt::Val { value, .. } | TypedStmt::Var { value, .. } => Some(value),
            _ => None,
        })
        .chain(result.map(Some))
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default();
    if after.len() != rest.len() + result.is_some() as usize
        || !after.iter().all(|e| {
            only_read(slot, e, builder, ctx) && (private(operand.list, ctx) || !ctx.effects.of_body(&[], e).writes_lists())
        })
    {
        return false;
    }
    let view = emit(&operand, &value.ty(), builder, ctx);
    builder.slots.insert(slot, view);
    true
}

/// A slice passed straight to a reader, `xs.slice(a, b).sum()`: the arguments with the slice made a
/// view and bound to a slot of its own.
pub(crate) fn view_argument(
    func: &TypedExpr,
    args: &[TypedExpr],
    result_type: &Type,
    is_tail: bool,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<Vec<TypedExpr>> {
    let first = args.first()?;
    let inner = peel_widening(first);
    let operand = viewable(inner, builder, ctx)?;
    if !ctx.replaced_syms.is_empty() || !takes_view(func, is_tail, builder, ctx) {
        return None;
    }
    // The call as a whole: a function passed by value runs, which reading it alone would not show.
    let call = TypedExpr::Call {
        func: Box::new(func.clone()),
        args: args.to_vec(),
        result_type: result_type.clone(),
        is_tail: false,
        partial: false,
        span: first.span(),
    };
    if !private(operand.list, ctx) && ctx.effects.of_body(&[], &call).writes_lists() {
        return None;
    }
    let view = emit(&operand, &inner.ty(), builder, ctx);
    let slot = ctx.fresh_view_slot();
    builder.slots.insert(slot, view);
    let mut bound = TypedExpr::LocalGet { slot, ty: inner.ty(), span: inner.span() };
    if let TypedExpr::Coerce { from, to, span, .. } = first {
        bound = TypedExpr::Coerce { expr: Box::new(bound), from: from.clone(), to: to.clone(), span: *span };
    }
    let mut args = args.to_vec();
    args[0] = bound;
    Some(args)
}
