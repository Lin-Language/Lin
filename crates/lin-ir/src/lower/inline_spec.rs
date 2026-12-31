//! A library search or mapping given a lambda written at the call takes the library function's body
//! in the caller, with the lambda in place of the calls to it: the walk inside is then an ordinary
//! loop, and the lambda's captures cost no closure or cell.

use std::collections::HashMap;

use super::*;
use lin_check::typed_ir::{for_each_child_mut, Capture};

/// The library functions this is done for, with the module each comes from.
pub(crate) const INLINED_SPECS: [(&str, &str); 3] = [("findMap", "std/iter"), ("tryMap", "std/iter"), ("findLast", "std/array")];

/// The call `func(list, callback)` rewritten to the callee's body, when the callee is one of
/// [`INLINED_SPECS`] specialised for a list and the callback is written out.
pub(crate) fn rewrite_inlined_spec(
    func: &TypedExpr,
    args: &[TypedExpr],
    result_type: &Type,
    span: lin_common::Span,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<TypedExpr> {
    let TypedExpr::LocalGet { slot, .. } = func else { return None };
    let (params, body) = ctx.inlined_spec_bodies.get(slot)?;
    let [list, callback] = args else { return None };
    let [list_param, callback_param] = params.as_slice() else { return None };
    if !matches!(list.ty(), Type::Array(_)) || !matches!(list_param.ty, Type::Array(_)) {
        return None;
    }
    inlinable_capturing_lambda(callback, builder, ctx)?;
    let (list_slot, list_ty, callback_slot) = (list_param.slot, list_param.ty.clone(), callback_param.slot);
    let mut body = body.clone();

    let mut bound = HashMap::from([(list_slot, ctx.fresh_slot())]);
    take_list_branch(&mut body, list_slot, builder);
    if !collect_bound(&mut body, &mut bound, &mut || ctx.fresh_slot()) {
        return None;
    }
    for (from, to) in &bound {
        if ctx.mutable_cell_slots.contains(from) {
            ctx.mutable_cell_slots.insert(*to);
        }
    }
    rename(&mut body, &bound);
    let mut callback = callback.clone();
    let TypedExpr::Function { params: lambda_params, captures, .. } = &mut callback else { return None };
    let captures = captures.clone();
    let mut calls = 0;
    let arity = lambda_params.len();
    let ok = apply_callback(&mut body, callback_slot, &callback, arity, &captures, &mut calls);
    if !ok || calls == 0 {
        return None;
    }
    // Of a `reverse(list)`, bind `list` and reverse where the walk reads it, so that a walk that may
    // go backwards over `list` itself makes no copy.
    let mut list = list.clone();
    let source = reversed_list(&list, ctx).cloned();
    if let Some(source) = source.filter(|_| !terminal_effects(&callback, &[], builder, ctx).writes_lists()) {
        let mut reversed = list.clone();
        if let TypedExpr::Call { args, .. } = &mut reversed {
            args[0] = TypedExpr::LocalGet { slot: bound[&list_slot], ty: list_ty.clone(), span };
        }
        if reads(&mut body, bound[&list_slot]) == 1 {
            ctx.reversed_walks.insert(reversed.span());
            substitute(&mut body, bound[&list_slot], &reversed);
            list = source;
        }
    }
    let param = TypedParam { slot: bound[&list_slot], name: String::new(), ty: list_ty, default: None };
    let walk = TypedExpr::Function {
        thread_bound: false,
        name: None,
        params: vec![param],
        body: Box::new(body),
        ret_type: result_type.clone(),
        captures,
        span,
        lambda_id: 0,
    };
    Some(TypedExpr::Call {
        func: Box::new(walk),
        args: vec![list.clone()],
        result_type: result_type.clone(),
        is_tail: false,
        partial: false,
        span,
    })
}

/// A specialisation for a list of records starts by asking whether the list is stored as records,
/// for the reads its own body makes. A walk written in the caller asks for itself, so the branch for
/// records serves any list.
fn take_list_branch(e: &mut TypedExpr, list: usize, builder: &FuncBuilder) {
    if let TypedExpr::If { cond, then_br, .. } = e {
        if let TypedExpr::Call { func, .. } = cond.as_ref() {
            if matches!(func.as_ref(), TypedExpr::LocalGet { slot, .. }
                if builder.intrinsic_slots.get(slot).is_some_and(|n| n == "lin_array_is_records"))
            {
                let mut taken = (**then_br).clone();
                take_list_branch(&mut taken, list, builder);
                *e = taken;
                return;
            }
        }
    }
    for_each_child_mut(e, &mut |child| take_list_branch(child, list, builder));
}

/// Give every binding `e` makes a fresh slot in `bound`, so that two copies of a body, one inside the
/// other, keep their own variables. False for a form of binding this does not rename.
pub(super) fn collect_bound(e: &mut TypedExpr, bound: &mut HashMap<usize, usize>, fresh: &mut dyn FnMut() -> usize) -> bool {
    let mut supported = true;
    let mut bind = |slot: usize, bound: &mut HashMap<usize, usize>| {
        bound.entry(slot).or_insert_with(&mut *fresh);
    };
    match e {
        TypedExpr::Block { stmts, .. } => {
            for stmt in stmts.iter() {
                match stmt {
                    TypedStmt::Val { slot, .. } | TypedStmt::Var { slot, .. } => bind(*slot, bound),
                    TypedStmt::Expr(_) => {}
                    _ => supported = false,
                }
            }
        }
        TypedExpr::Function { params, .. } => params.iter().for_each(|p| bind(p.slot, bound)),
        TypedExpr::Match { arms, .. } => {
            supported = arms.iter().all(|arm| {
                matches!(
                    &arm.pattern,
                    TypedMatchPattern::Else
                        | TypedMatchPattern::Is(TypedPattern::TypeCheck(..) | TypedPattern::TypeCheckDeep(..))
                )
            });
        }
        _ => {}
    }
    for_each_child_mut(e, &mut |child| supported = supported && collect_bound(child, bound, fresh));
    supported
}

pub(super) fn rename(e: &mut TypedExpr, bound: &HashMap<usize, usize>) {
    let renamed = |slot: &mut usize| {
        if let Some(new) = bound.get(slot) {
            *slot = *new;
        }
    };
    match e {
        TypedExpr::LocalGet { slot, .. } | TypedExpr::LocalSet { slot, .. } => renamed(slot),
        TypedExpr::Block { stmts, .. } => {
            for stmt in stmts.iter_mut() {
                if let TypedStmt::Val { slot, .. } | TypedStmt::Var { slot, .. } = stmt {
                    renamed(slot);
                }
            }
        }
        TypedExpr::Function { params, captures, .. } => {
            params.iter_mut().for_each(|p| renamed(&mut p.slot));
            captures.iter_mut().for_each(|c| renamed(&mut c.outer_slot));
        }
        _ => {}
    }
    for_each_child_mut(e, &mut |child| rename(child, bound));
}

fn reads(e: &mut TypedExpr, slot: usize) -> usize {
    let mut found = usize::from(matches!(e, TypedExpr::LocalGet { slot: read, .. } if *read == slot));
    for_each_child_mut(e, &mut |child| found += reads(child, slot));
    found
}

fn substitute(e: &mut TypedExpr, slot: usize, with: &TypedExpr) {
    if matches!(e, TypedExpr::LocalGet { slot: read, .. } if *read == slot) {
        *e = with.clone();
        return;
    }
    for_each_child_mut(e, &mut |child| substitute(child, slot, with));
}

/// Replace each call of the callback slot with the lambda applied, and give the functions around it
/// the lambda's captures in place of the callback. False when the callback is used any other way.
fn apply_callback(
    e: &mut TypedExpr,
    slot: usize,
    callback: &TypedExpr,
    arity: usize,
    captures: &[Capture],
    calls: &mut u32,
) -> bool {
    if let TypedExpr::LocalGet { slot: read, .. } = e {
        return *read != slot;
    }
    let mut ok = true;
    if let TypedExpr::Call { func, args, is_tail, .. } = e {
        if matches!(func.as_ref(), TypedExpr::LocalGet { slot: callee, .. } if *callee == slot) {
            if args.len() < arity {
                return false;
            }
            args.truncate(arity);
            *is_tail = false;
            **func = callback.clone();
            *calls += 1;
            return args.iter_mut().all(|a| apply_callback(a, slot, callback, arity, captures, calls));
        }
    }
    let before = *calls;
    for_each_child_mut(e, &mut |child| ok = ok && apply_callback(child, slot, callback, arity, captures, calls));
    if let TypedExpr::Function { captures: held, .. } = e {
        held.retain(|c| c.outer_slot != slot);
        if *calls > before {
            for capture in captures {
                if !held.iter().any(|c| c.outer_slot == capture.outer_slot) {
                    held.push(capture.clone());
                }
            }
        }
    }
    ok
}
