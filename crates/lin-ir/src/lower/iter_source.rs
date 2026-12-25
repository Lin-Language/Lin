//! `iterOf(list)` consumed where it is made: the consumer walks the list itself, not a copy of it.

use super::*;

/// The consumer call `func(args)` with the `iterOf(list)` its receiver is made from, directly or
/// through `map` and `filter` stages, replaced by `list`, where nothing can tell: the copy would have
/// been made before any of those callbacks and the consumer's other arguments ran, and a fused chain
/// runs them while the list is still being walked, so none of them may write a list.
pub(crate) fn rewrite_iter_source(
    func: &TypedExpr,
    args: &[TypedExpr],
    result_type: &Type,
    span: lin_common::Span,
    builder: &mut FuncBuilder,
    ctx: &mut LowerCtx,
) -> Option<TypedExpr> {
    let consumer = zip::callee(func, builder, ctx)?;
    let callback_at = match consumer.as_str() {
        "reduce" if args.len() == 3 => 2,
        "for" | "while" | "map" | "filter" | "find" | "some" | "every" if args.len() == 2 => 1,
        _ => return None,
    };
    let mut stages = Vec::new();
    let receiver = over_list(args.first()?, &mut stages, builder, ctx)?;
    stages.push((&args[callback_at], args[1..callback_at].iter().collect()));
    for (callback, others) in stages {
        if combinator::terminal_effects(callback, &others, builder, ctx).writes_lists() {
            return None;
        }
    }
    let mut args = args.to_vec();
    args[0] = receiver;
    Some(TypedExpr::Call {
        func: Box::new(func.clone()),
        args,
        result_type: result_type.clone(),
        is_tail: false,
        partial: false,
        span,
    })
}

/// A callback and the values evaluated before it first runs.
type Stage<'a> = (&'a TypedExpr, Vec<&'a TypedExpr>);

/// `receiver` over the list itself where it is made from `iterOf(list)`, collecting the callbacks of
/// the stages in between.
fn over_list<'a>(
    receiver: &'a TypedExpr,
    stages: &mut Vec<Stage<'a>>,
    builder: &FuncBuilder,
    ctx: &LowerCtx,
) -> Option<TypedExpr> {
    if let Some(list) = iter_of_list(receiver, ctx) {
        return Some(list.clone());
    }
    let TypedExpr::Call { func, args, result_type, partial: false, span, .. } = receiver else { return None };
    let [source, callback] = args.as_slice() else { return None };
    if !matches!(zip::callee(func, builder, ctx)?.as_str(), "map" | "filter") {
        return None;
    }
    let source = over_list(source, stages, builder, ctx)?;
    stages.push((callback, Vec::new()));
    Some(TypedExpr::Call {
        func: func.clone(),
        args: vec![source, callback.clone()],
        result_type: result_type.clone(),
        is_tail: false,
        partial: false,
        span: *span,
    })
}

/// The list of `iterOf(list)`.
fn iter_of_list<'a>(e: &'a TypedExpr, ctx: &LowerCtx) -> Option<&'a TypedExpr> {
    let TypedExpr::Call { func, args, partial: false, .. } = e else { return None };
    let TypedExpr::LocalGet { slot, .. } = func.as_ref() else { return None };
    let imported = ctx.import_fn_slots.get(slot).is_some_and(|(sym, _)| {
        sym.split('$').next() == Some("std_iter_iterOf") && !ctx.replaced_syms.contains(sym)
    });
    let [list] = args.as_slice() else { return None };
    ((imported || ctx.iter_of_spec_slots.contains(slot)) && matches!(list.ty(), Type::Array(_))).then_some(list)
}
