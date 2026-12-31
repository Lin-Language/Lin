//! A `flatMap` callback which names a function of the module, or only calls a function, is read as
//! that function's body written at the call, so that the list it makes can be spliced or written to the result.

use std::collections::{HashMap, HashSet};

use lin_check::typed_ir::{for_each_child, TypedExpr, TypedParam, TypedStmt};
use lin_check::types::Type;

use super::call::not_tail;
use super::combinator::{capture_resolvable, has_return, inlinable_local_fn, makes_a_new_list};
use super::inline_spec::{collect_bound, rename};
use super::*;

/// A function is copied into its callers only up to this size, in expression nodes.
const MAX_EXPANDED_NODES: usize = 60;

/// A top-level function which may be read as written where it is called.
pub(crate) struct Expandable {
    params: Vec<TypedParam>,
    body: TypedExpr,
}

fn size(e: &TypedExpr) -> usize {
    let mut nodes = 1;
    for_each_child(e, &mut |child| nodes += size(child));
    nodes
}

fn reads(e: &TypedExpr, out: &mut Vec<usize>) {
    if let TypedExpr::LocalGet { slot, .. } = e {
        out.push(*slot);
    }
    for_each_child(e, &mut |child| reads(child, out));
}

/// Whether `function`, held in `slot`, may be copied into a caller: it returns a list, is small, has
/// no early `return` and does not reach itself through the functions `get` knows.
fn copyable<'a>(slot: usize, function: &'a TypedExpr, get: &dyn Fn(usize) -> Option<&'a TypedExpr>) -> bool {
    let TypedExpr::Function { params, body, ret_type, thread_bound, .. } = function else { return false };
    if *thread_bound
        || !matches!(ret_type, Type::Array(_))
        || params.iter().any(|p| p.default.is_some())
        || size(body) > MAX_EXPANDED_NODES
        || has_return(body)
    {
        return false;
    }
    let (mut pending, mut seen) = (Vec::new(), HashSet::new());
    reads(body, &mut pending);
    while let Some(read) = pending.pop() {
        if read == slot {
            return false;
        }
        if let Some(other) = get(read) {
            if seen.insert(read) {
                reads(other, &mut pending);
            }
        }
    }
    true
}

/// Record the copyable functions of a module. An imported specialisation is left alone.
pub(crate) fn note(module: &TypedModule, ctx: &mut LowerCtx) {
    let functions: HashMap<usize, &TypedExpr> = module
        .statements
        .iter()
        .filter_map(|stmt| match stmt {
            TypedStmt::Val { slot, value: value @ TypedExpr::Function { .. }, .. } => Some((*slot, value)),
            _ => None,
        })
        .collect();
    for (&slot, &function) in &functions {
        let TypedExpr::Function { params, body, .. } = function else { continue };
        if !module.spec_origins.contains_key(&slot) && copyable(slot, function, &|s| functions.get(&s).copied()) {
            ctx.expandable.insert(slot, Expandable { params: params.clone(), body: (**body).clone() });
        }
    }
}

/// `params` and `body` with fresh slots for everything they bind, or nothing when one of those is a
/// `var` shared with a closure.
fn copy_of(params: &[TypedParam], body: &TypedExpr, ctx: &LowerCtx) -> Option<(Vec<TypedParam>, TypedExpr)> {
    let mut params = params.to_vec();
    let mut body = body.clone();
    let mut bound: HashMap<usize, usize> = params.iter().map(|p| (p.slot, ctx.fresh_copy_slot())).collect();
    let supported = collect_bound(&mut body, &mut bound, &mut || ctx.fresh_copy_slot());
    if !supported || bound.keys().any(|slot| ctx.mutable_cell_slots.contains(slot)) {
        return None;
    }
    rename(&mut body, &bound);
    for param in &mut params {
        param.slot = bound[&param.slot];
    }
    not_tail(&mut body);
    Some((params, body))
}

/// A copy of the function a call of `slot` runs: one of the module's, or a local one whose captures
/// can be read here.
fn callee(slot: usize, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<(Vec<TypedParam>, TypedExpr)> {
    if let Some(function) = ctx.expandable.get(&slot) {
        return copy_of(&function.params, &function.body, ctx);
    }
    let function = builder.local_fn_exprs.get(&slot)?;
    let TypedExpr::Function { params, body, captures, .. } = function else { return None };
    (copyable(slot, function, &|s| builder.local_fn_exprs.get(&s))
        && captures.iter().all(|c| capture_resolvable(c, builder, ctx)))
    .then(|| copy_of(params, body, ctx))?
}

/// Whether a value of type `from` can be bound to a parameter of type `to` as it can be passed.
fn passed_as_is(from: &Type, to: &Type) -> bool {
    from.erase_lambda_sets() == to.erase_lambda_sets() || (from.is_numeric() && to.is_numeric())
}

/// The callback as the body of the function it names or only calls.
fn expanded(callback: &TypedExpr, elem: &Type, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<(Vec<TypedParam>, TypedExpr)> {
    if !ctx.splice_helpers || !ctx.replaced_syms.is_empty() {
        return None;
    }
    if let TypedExpr::LocalGet { slot, .. } = callback {
        if ctx.expandable.contains_key(slot) {
            let (params, body) = callee(*slot, builder, ctx)?;
            let takes_the_loop_values = match params.as_slice() {
                [item] => item.ty == *elem,
                [item, index] => item.ty == *elem && index.ty == Type::Int32,
                _ => false,
            };
            return takes_the_loop_values.then_some((params, body));
        }
    }
    let (lambda_params, mut call) = inlinable_local_fn(callback, builder, ctx)?;
    while let TypedExpr::Block { stmts, expr, .. } = call {
        if !stmts.is_empty() {
            return None;
        }
        call = *expr;
    }
    let TypedExpr::Call { func, args, result_type, partial: false, span, .. } = call else { return None };
    let TypedExpr::LocalGet { slot, .. } = *func else { return None };
    let (params, body) = callee(slot, builder, ctx)?;
    if params.len() != args.len() || !params.iter().zip(&args).all(|(p, a)| passed_as_is(&a.ty(), &p.ty)) {
        return None;
    }
    let stmts = params
        .into_iter()
        .zip(args)
        .map(|(p, value)| TypedStmt::Val { slot: p.slot, name: Some(p.name), value, ty: p.ty, annotated: true, span })
        .collect();
    Some((lambda_params, TypedExpr::Block { stmts, expr: Box::new(body), ty: result_type, span }))
}

/// The parameters and body a `flatMap` over `elem`s is lowered from: those of the function its
/// callback names or calls, where that function's list is made in its body, else the callback's own.
pub(crate) fn flatmap_callback(
    callback: &TypedExpr,
    elem: &Type,
    builder: &FuncBuilder,
    ctx: &LowerCtx,
) -> Option<(Vec<TypedParam>, TypedExpr)> {
    expanded(callback, elem, builder, ctx)
        .filter(|(_, body)| makes_a_new_list(body, builder, ctx))
        .or_else(|| inlinable_local_fn(callback, builder, ctx))
}
