//! `concat` and `reverse` over `take`, `drop` and `slice` build one list: the parts are copied
//! straight from their sources instead of into lists that are dropped at once. Nothing runs between
//! taking the parts, because every operand after the first is free of side effects.

use super::*;
use crate::ir::ListRange;

pub(crate) struct Operand<'a> {
    pub(crate) list: &'a TypedExpr,
    pub(crate) range: ListRange,
    pub(crate) bounds: &'a [TypedExpr],
}

/// Lower `expr` when it is a chain this module builds in one go.
pub(crate) fn lower_joined_ranges(expr: &TypedExpr, builder: &mut FuncBuilder, ctx: &mut LowerCtx) -> Option<Temp> {
    let ty = expr.ty();
    let Type::Array(elem) = &ty else { return None };
    if !(elem.is_flat_scalar() || **elem == Type::Str) {
        return None;
    }
    let (inner, reversed) = match call_of(peel_widening(expr), builder, ctx) {
        Some(("reverse", [list])) => (peel_widening(list), true),
        _ => (peel_widening(expr), false),
    };
    let (first, second) = match concat_of(inner, builder, ctx) {
        Some((a, b)) => (operand(a, &ty, builder, ctx)?, Some(operand(b, &ty, builder, ctx)?)),
        None => (operand(inner, &ty, builder, ctx)?, None),
    };
    // One range alone is already one list, and a plain first operand is left to `concat`, which
    // extends it in place when it may.
    if (second.is_none() && !reversed) || first.range == ListRange::Whole && !(reversed && second.is_some()) {
        return None;
    }
    let later = second.iter().flat_map(|o| std::iter::once(o.list).chain(o.bounds));
    if !first.bounds.iter().chain(later).all(|e| is_pure(e, builder)) {
        return None;
    }
    let lower = |o: &Operand, builder: &mut FuncBuilder, ctx: &mut LowerCtx| {
        let list = lower_expr(o.list, builder, ctx);
        let mut bounds = o.bounds.iter().map(|b| lower_expr(b, builder, ctx)).collect::<Vec<_>>();
        // `slice` without an end runs to the end of the list.
        let missing = if o.range == ListRange::Slice { i32::MAX } else { 0 };
        while bounds.len() < 2 {
            bounds.push(builder.const_temp(Const::Int(if bounds.is_empty() { 0 } else { missing.into() }, Type::Int32)));
        }
        [list, bounds[0], bounds[1]]
    };
    let mut args = lower(&first, builder, ctx).to_vec();
    match &second {
        Some(second) => args.extend(lower(second, builder, ctx)),
        None => args.extend_from_within(..),
    }
    let intrinsic = Intrinsic::ListJoined {
        first: first.range,
        second: second.map_or(ListRange::Absent, |o| o.range),
        reversed,
    };
    let dst = builder.alloc_temp(ty.clone());
    builder.emit(Instruction::CallIntrinsic { dst, intrinsic, args, ret_ty: ty.clone() });
    Some(dst)
}

/// The expression behind a conversion of a list to the union a parameter declares.
pub(crate) fn peel_widening(expr: &TypedExpr) -> &TypedExpr {
    match expr {
        TypedExpr::Coerce { expr: inner, to, .. } if is_union_ty(to) && matches!(inner.ty(), Type::Array(_)) => {
            peel_widening(inner)
        }
        _ => expr,
    }
}

/// The stdlib list function `expr` calls, with its arguments.
fn call_of<'a>(expr: &'a TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<(&'static str, &'a [TypedExpr])> {
    let TypedExpr::Call { args, partial: false, .. } = expr else { return None };
    Some((combinator_callee_name(expr, builder, ctx)?, args))
}

/// The operands of a `concat` of two lists, whose `AnyVal` result the checker converts to a list.
fn concat_of<'a>(expr: &'a TypedExpr, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<(&'a TypedExpr, &'a TypedExpr)> {
    let TypedExpr::Coerce { expr: call, .. } = expr else { return None };
    match call_of(call, builder, ctx)? {
        ("concat", [a, b]) => Some((a, b)),
        _ => None,
    }
}

pub(crate) fn operand<'a>(expr: &'a TypedExpr, ty: &Type, builder: &FuncBuilder, ctx: &LowerCtx) -> Option<Operand<'a>> {
    let expr = peel_widening(expr);
    let (list, range, bounds) = match call_of(expr, builder, ctx) {
        Some(("take", [list, n @ ..])) if n.len() == 1 => (list, ListRange::Take, n),
        Some(("drop", [list, n @ ..])) if n.len() == 1 => (list, ListRange::Drop, n),
        Some(("slice", [list, bounds @ ..])) if (1..=2).contains(&bounds.len()) => (list, ListRange::Slice, bounds),
        _ => (expr, ListRange::Whole, &[][..]),
    };
    let list = peel_widening(list);
    (list.ty() == *ty && bounds.iter().all(|b| b.ty() == Type::Int32)).then_some(Operand { list, range, bounds })
}

/// Whether evaluating `expr` only reads: no call but `length`, so no write and no fault the order of
/// the copies could be seen through.
fn is_pure(expr: &TypedExpr, builder: &FuncBuilder) -> bool {
    match expr {
        TypedExpr::LocalGet { .. } | TypedExpr::IntLit(..) => true,
        TypedExpr::BinaryOp { left, right, .. } => is_pure(left, builder) && is_pure(right, builder),
        TypedExpr::UnaryOp { operand, .. } => is_pure(operand, builder),
        TypedExpr::Coerce { expr, .. } => is_pure(expr, builder),
        TypedExpr::Call { func, args, .. } => {
            matches!(func.as_ref(), TypedExpr::LocalGet { slot, .. }
                if builder.intrinsic_slots.get(slot).is_some_and(|n| n == "lin_length"))
                && args.iter().all(|a| is_pure(a, builder))
        }
        _ => false,
    }
}
