//! Two elements of a list changing places through a temporary. The list holds the same elements
//! afterwards, so the slots are exchanged without reading either element or counting it.

use std::collections::HashSet;

use lin_check::typed_ir::{TypedExpr, TypedStmt};
use lin_check::types::Type;
use lin_common::Span;

use super::expr::{expr_mentions, lower_expr};
use super::{FuncBuilder, LowerCtx};
use crate::ir::{CallTarget, FlatElemKind, Instruction, Intrinsic, Temp};

/// `list[first]` and `list[second]` exchanged by the first `len` statements.
pub(super) struct Swap<'a> {
    pub len: usize,
    list: &'a TypedExpr,
    first: (&'a TypedExpr, Span),
    second: (&'a TypedExpr, Span),
}

/// Matches `val t = a[i]; a[i] = a[j]; a[j] = t`, and `val t = a[i]; val u = a[j]; a[i] = u; a[j] = t`,
/// where `a` is a list of anything but numbers, `t` and `u` are `val` or `var`, `i` and `j` are names,
/// literals or arithmetic on them, and neither temporary is used afterwards.
pub(super) fn swap_at<'a>(stmts: &'a [TypedStmt], block_expr: Option<&TypedExpr>, ctx: &LowerCtx) -> Option<Swap<'a>> {
    let (held, list, i, first_span) = element_binding(stmts.first()?, ctx)?;
    let TypedExpr::LocalGet { slot: a, ty: Type::Array(element), .. } = list else { return None };
    // Numbers are read and written in place, which the call would only get in the way of.
    if FlatElemKind::from_type(element).is_some() {
        return None;
    }
    let second_held = stmts.get(1).and_then(|s| element_binding(s, ctx));
    let len = if second_held.is_some() { 4 } else { 3 };
    let (first_set, second_set) = (element_store(stmts.get(len - 2)?, *a)?, element_store(stmts.get(len - 1)?, *a)?);
    let (j, second_span) = match (second_held, first_set.1) {
        (Some((u, _, j, span)), TypedExpr::LocalGet { slot, .. }) if *slot == u => (j, span),
        (None, TypedExpr::Index { object, key, result_type, span })
            if is_local(object, *a) && result_type == element.as_ref() =>
        {
            (key.as_ref(), *span)
        }
        _ => return None,
    };
    let same = is_pure_index(i, held) && is_pure_index(j, held)
        && same_index(first_set.0, i)
        && same_index(second_set.0, j)
        && matches!(second_set.1, TypedExpr::LocalGet { slot, .. } if *slot == held);
    if !same {
        return None;
    }
    let temporaries: Vec<usize> = std::iter::once(held).chain(second_held.map(|s| s.0)).collect();
    if temporaries.iter().any(|t| !is_pure_index(i, *t) || !is_pure_index(j, *t)) {
        return None;
    }
    let mut later = HashSet::new();
    for stmt in &stmts[len..] {
        match stmt {
            TypedStmt::Expr(e) => expr_mentions(e, &mut later),
            TypedStmt::Val { value, .. }
            | TypedStmt::Var { value, .. }
            | TypedStmt::Destructure { value, .. }
            | TypedStmt::ArrayDestructure { value, .. } => expr_mentions(value, &mut later),
            TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => {}
        }
    }
    if let Some(e) = block_expr {
        expr_mentions(e, &mut later);
    }
    if temporaries.iter().any(|t| later.contains(t)) {
        return None;
    }
    Some(Swap { len, list, first: (i, first_span), second: (j, second_span) })
}

/// A block whose last statements a function body keeps in a block of their own, ahead of its `Null`,
/// read as one block when a swap runs across the two.
pub(super) fn joined_for_swap(
    stmts: &[TypedStmt],
    expr: &TypedExpr,
    ty: &Type,
    span: Span,
    ctx: &LowerCtx,
) -> Option<TypedExpr> {
    let TypedExpr::Block { stmts: tail, expr: last, ty: Type::Null, .. } = expr else { return None };
    if !matches!(last.as_ref(), TypedExpr::NullLit(_)) || tail.len() > 3 {
        return None;
    }
    let joined: Vec<TypedStmt> = stmts.iter().chain(tail).cloned().collect();
    let across = (stmts.len().saturating_sub(3)..stmts.len())
        .any(|i| swap_at(&joined[i..], Some(last), ctx).is_some_and(|s| i + s.len > stmts.len()));
    across.then(|| TypedExpr::Block { stmts: joined, expr: last.clone(), ty: ty.clone(), span })
}

/// `e`, whose value nobody reads, rewritten to yield `Null` where one of its blocks ends in a swap
/// whose last write is the block's value.
pub(super) fn discarded(e: &TypedExpr, ctx: &LowerCtx) -> Option<TypedExpr> {
    match e {
        TypedExpr::Coerce { expr, to: Type::Null, .. } => discarded(expr, ctx),
        TypedExpr::Block { stmts, expr, span, .. } => {
            let (stmts, expr) = if matches!(expr.as_ref(), TypedExpr::IndexSet { .. }) {
                let joined: Vec<TypedStmt> = stmts.iter().cloned().chain([TypedStmt::Expr((**expr).clone())]).collect();
                let ends_in_swap = (joined.len().saturating_sub(4)..joined.len())
                    .any(|i| swap_at(&joined[i..], None, ctx).is_some_and(|s| i + s.len == joined.len()));
                if !ends_in_swap {
                    return None;
                }
                (joined, TypedExpr::NullLit(*span))
            } else {
                (stmts.clone(), discarded(expr, ctx)?)
            };
            Some(TypedExpr::Block { stmts, expr: Box::new(expr), ty: Type::Null, span: *span })
        }
        TypedExpr::If { cond, then_br, else_br, span, .. } => {
            let (then, other) = (discarded(then_br, ctx), discarded(else_br, ctx));
            if then.is_none() && other.is_none() {
                return None;
            }
            let null = |branch: TypedExpr| match branch.ty() {
                Type::Null | Type::Never => branch,
                _ => TypedExpr::Block {
                    stmts: vec![TypedStmt::Expr(branch)],
                    expr: Box::new(TypedExpr::NullLit(*span)),
                    ty: Type::Null,
                    span: *span,
                },
            };
            Some(TypedExpr::If {
                cond: cond.clone(),
                then_br: Box::new(null(then.unwrap_or_else(|| (**then_br).clone()))),
                else_br: Box::new(null(other.unwrap_or_else(|| (**else_br).clone()))),
                result_type: Type::Null,
                span: *span,
            })
        }
        _ => None,
    }
}

/// [`discarded`] of the body of a callback written where its result is ignored.
pub(super) fn discarding_callback(f: &TypedExpr, ctx: &LowerCtx) -> Option<TypedExpr> {
    let mut f = f.clone();
    let TypedExpr::Function { body, ret_type, .. } = &mut f else { return None };
    **body = discarded(body, ctx)?;
    *ret_type = Type::Null;
    Some(f)
}

/// Both indices are checked, each where its element was read, and the slots exchanged.
pub(super) fn lower_swap(swap: &Swap, builder: &mut FuncBuilder, ctx: &mut LowerCtx) {
    let list = lower_expr(swap.list, builder, ctx);
    let mut keys = Vec::new();
    for (key, span) in [swap.first, swap.second] {
        let raw = lower_expr(key, builder, ctx);
        let key = super::coerce::coerce_scalar_exact(raw, &key.ty(), &Type::Int64, builder);
        let saved = builder.current_span;
        builder.set_span(span);
        let len = emit_intrinsic(builder, Intrinsic::Length, vec![list], Type::Int64);
        emit_intrinsic(builder, Intrinsic::CheckIndex, vec![key, len], Type::Null);
        builder.current_span = saved;
        keys.push(key);
    }
    let dst = builder.alloc_temp(Type::Null);
    builder.emit(Instruction::Call {
        dst,
        callee: CallTarget::Named("lin_list_swap".to_string()),
        args: vec![list, keys[0], keys[1]],
        ret_ty: Type::Null,
    });
}

fn emit_intrinsic(builder: &mut FuncBuilder, intrinsic: Intrinsic, args: Vec<Temp>, ret_ty: Type) -> Temp {
    let dst = builder.alloc_temp(ret_ty.clone());
    builder.emit(Instruction::CallIntrinsic { dst, intrinsic, args, ret_ty });
    dst
}

/// `val slot = list[key]`, at the element's own type, where nothing outside the block sees `slot`.
fn element_binding<'a>(stmt: &'a TypedStmt, ctx: &LowerCtx) -> Option<(usize, &'a TypedExpr, &'a TypedExpr, Span)> {
    let (TypedStmt::Val { slot, value: TypedExpr::Index { object, key, result_type, span }, ty, .. }
    | TypedStmt::Var { slot, value: TypedExpr::Index { object, key, result_type, span }, ty, .. }) = stmt
    else {
        return None;
    };
    let Type::Array(element) = object.ty() else { return None };
    if ctx.global_val_slots.contains_key(slot) || *element != *result_type || *element != *ty {
        return None;
    }
    Some((*slot, object.as_ref(), key.as_ref(), *span))
}

/// `list[key] = value` for the list in `list`, as `(key, value)`.
fn element_store(stmt: &TypedStmt, list: usize) -> Option<(&TypedExpr, &TypedExpr)> {
    let TypedStmt::Expr(TypedExpr::IndexSet { object, key, value, .. }) = stmt else { return None };
    is_local(object, list).then_some((key.as_ref(), value.as_ref()))
}

fn is_local(e: &TypedExpr, slot: usize) -> bool {
    matches!(e, TypedExpr::LocalGet { slot: s, .. } if *s == slot)
}

/// An index that reads only names other than `held`, so it has one value throughout the swap.
fn is_pure_index(e: &TypedExpr, held: usize) -> bool {
    use lin_parse::ast::BinOp;
    match e {
        TypedExpr::IntLit(..) => true,
        TypedExpr::LocalGet { slot, ty, .. } => *slot != held && ty.is_integer(),
        TypedExpr::BinaryOp { left, op: BinOp::Add | BinOp::Sub | BinOp::Mul, right, .. } => {
            is_pure_index(left, held) && is_pure_index(right, held)
        }
        // A literal divisor other than zero cannot fault.
        TypedExpr::BinaryOp { left, op: BinOp::Div | BinOp::Mod, right, result_type, .. } => {
            result_type.is_integer() && matches!(right.as_ref(), TypedExpr::IntLit(d, ..) if *d > 0) && is_pure_index(left, held)
        }
        _ => false,
    }
}

fn same_index(a: &TypedExpr, b: &TypedExpr) -> bool {
    use TypedExpr::{BinaryOp, IntLit, LocalGet};
    match (a, b) {
        (IntLit(x, ..), IntLit(y, ..)) => x == y,
        (LocalGet { slot: x, .. }, LocalGet { slot: y, .. }) => x == y,
        (BinaryOp { left: l, op, right: r, .. }, BinaryOp { left: l2, op: op2, right: r2, .. }) => {
            op == op2 && same_index(l, l2) && same_index(r, r2)
        }
        _ => false,
    }
}
