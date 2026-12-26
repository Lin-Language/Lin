//! A minimum or maximum of three written as `if a <= b && a <= c then a else <that of b and c>`,
//! rewritten to compare `a` with the result for `b` and `c`. Each step is then a choice between two
//! values already held, which LLVM makes without a branch.

use lin_check::typed_ir::{TypedExpr, TypedStmt};
use lin_parse::ast::BinOp;

use super::LowerCtx;

/// `e`, an integer minimum or maximum of three or more names and literals, rewritten as nested
/// choices between two.
pub(super) fn chained(e: &TypedExpr, ctx: &mut LowerCtx) -> Option<TypedExpr> {
    let TypedExpr::If { cond, then_br, else_br, result_type, span } = e else { return None };
    let TypedExpr::BinaryOp { left, op: BinOp::And, right, .. } = cond.as_ref() else { return None };
    let kept = peel(then_br);
    if !result_type.is_integer() || !is_atom(kept) {
        return None;
    }
    let (first, second) = (other_than(left, kept)?, other_than(right, kept)?);
    let rest = peel(else_br);
    let (inner_max, operands) = extreme(rest)?;
    let (max, b) = first;
    let (second_max, c) = second;
    let both = [b, c].iter().all(|x| operands.iter().any(|o| same(o, x)))
        && operands.iter().all(|o| same(o, b) || same(o, c));
    if max != second_max || max != inner_max || !both {
        return None;
    }
    let slot = ctx.fresh_slot();
    let ty = result_type.clone();
    let other = TypedExpr::LocalGet { slot, ty: ty.clone(), span: *span };
    let choice = TypedExpr::If {
        cond: Box::new(TypedExpr::BinaryOp {
            left: Box::new(kept.clone()),
            op: if max { BinOp::GtEq } else { BinOp::LtEq },
            right: Box::new(other.clone()),
            result_type: lin_check::types::Type::Bool,
            span: *span,
        }),
        then_br: Box::new(kept.clone()),
        else_br: Box::new(other),
        result_type: ty.clone(),
        span: *span,
    };
    let bind = TypedStmt::Val { slot, name: None, value: rest.clone(), ty: ty.clone(), annotated: false, span: *span };
    Some(TypedExpr::Block { stmts: vec![bind], expr: Box::new(choice), ty, span: *span })
}

/// Whether `e` is a maximum (else a minimum) and of which values.
fn extreme(e: &TypedExpr) -> Option<(bool, Vec<&TypedExpr>)> {
    let TypedExpr::If { cond, then_br, else_br, result_type, .. } = e else { return None };
    if !result_type.is_integer() {
        return None;
    }
    let (then, other) = (peel(then_br), peel(else_br));
    match cond.as_ref() {
        TypedExpr::BinaryOp { op: BinOp::And, left, right, .. } => {
            let ((max, b), (max2, c)) = (other_than(left, then)?, other_than(right, then)?);
            let (inner_max, mut operands) = extreme(other)?;
            let both = [b, c].iter().all(|x| operands.iter().any(|o| same(o, x)))
                && operands.iter().all(|o| same(o, b) || same(o, c));
            if max != max2 || max != inner_max || !both || !is_atom(then) {
                return None;
            }
            operands.push(then);
            Some((max, operands))
        }
        _ => {
            let (max, rival) = other_than(cond, then)?;
            (is_atom(then) && same(rival, other)).then(|| (max, vec![then, other]))
        }
    }
}

/// For a comparison of `kept` with another value: whether it holds when `kept` is the larger, and
/// that value.
fn other_than<'a>(cond: &'a TypedExpr, kept: &TypedExpr) -> Option<(bool, &'a TypedExpr)> {
    let TypedExpr::BinaryOp { left, op, right, .. } = cond else { return None };
    let greater = match op {
        BinOp::Lt | BinOp::LtEq => false,
        BinOp::Gt | BinOp::GtEq => true,
        _ => return None,
    };
    let (greater, rival) = if same(left, kept) {
        (greater, right.as_ref())
    } else if same(right, kept) {
        (!greater, left.as_ref())
    } else {
        return None;
    };
    (is_atom(rival) && rival.ty() == kept.ty()).then_some((greater, rival))
}

fn peel(e: &TypedExpr) -> &TypedExpr {
    match e {
        TypedExpr::Block { stmts, expr, .. } if stmts.is_empty() => peel(expr),
        other => other,
    }
}

/// A value read without a fault or an effect.
fn is_atom(e: &TypedExpr) -> bool {
    matches!(e, TypedExpr::LocalGet { .. } | TypedExpr::IntLit(..)) && e.ty().is_integer()
}

fn same(a: &TypedExpr, b: &TypedExpr) -> bool {
    match (a, b) {
        (TypedExpr::LocalGet { slot: x, .. }, TypedExpr::LocalGet { slot: y, .. }) => x == y,
        (TypedExpr::IntLit(x, ..), TypedExpr::IntLit(y, ..)) => x == y,
        _ => false,
    }
}
