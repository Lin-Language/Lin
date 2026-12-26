//! Comparators that only ask for the natural order of their two arguments, found by evaluating the
//! body for each way `a` and `b` can stand to each other.

use lin_check::typed_ir::{TypedExpr, TypedParam, TypedStmt};
use lin_parse::ast::{BinOp, UnaryOp};
use std::cmp::Ordering;
use std::collections::HashMap;

/// What a body does: gives a value (an integer, or nothing that matters) or returns early.
enum Step {
    Value(Option<i64>),
    Return(i64),
}

/// Note `stmt` in `orders`, by slot, when it binds an immutable name to such a comparator.
pub(crate) fn note(stmt: &TypedStmt, orders: &mut HashMap<usize, NaturalOrder>) {
    let TypedStmt::Val { slot, value: TypedExpr::Function { params, body, .. }, .. } = stmt else { return };
    if let Some(order) = natural_order(params, body) {
        orders.insert(*slot, order);
    }
}

/// [`natural_order`] of a comparator written at the call, or named by a `val` that [`note`] saw.
pub(crate) fn of_comparator(cmp: &TypedExpr, orders: &HashMap<usize, NaturalOrder>) -> Option<NaturalOrder> {
    match cmp {
        TypedExpr::Function { params, body, .. } => natural_order(params, body),
        TypedExpr::LocalGet { slot, .. } => orders.get(slot).copied(),
        _ => None,
    }
}

struct Case {
    a: usize,
    b: usize,
    /// How `a` stands to `b`.
    order: Ordering,
}

/// What a natural-order comparator asks for.
#[derive(Clone, Copy)]
pub(crate) struct NaturalOrder {
    pub(crate) descending: bool,
    /// Its result for equal elements is not positive, so a merge leaves them in their order.
    pub(crate) ties_kept: bool,
}

/// `Some` when a comparator over `params` with this `body` sorts as the natural order of its elements
/// does: a merge sort asks only whether the result is positive, which here holds for `a > b` and not
/// for `a < b` (the other way about when descending).
pub(crate) fn natural_order(params: &[TypedParam], body: &TypedExpr) -> Option<NaturalOrder> {
    let [a, b] = params else { return None };
    let positive = |order| {
        let case = Case { a: a.slot, b: b.slot, order };
        match case.run(body)? {
            Step::Value(Some(v)) | Step::Return(v) => Some(v > 0),
            Step::Value(None) => None,
        }
    };
    let ties_kept = !positive(Ordering::Equal)?;
    match (positive(Ordering::Less)?, positive(Ordering::Greater)?) {
        (false, true) => Some(NaturalOrder { descending: false, ties_kept }),
        (true, false) => Some(NaturalOrder { descending: true, ties_kept }),
        _ => None,
    }
}

impl Case {
    fn run(&self, e: &TypedExpr) -> Option<Step> {
        Some(match e {
            TypedExpr::IntLit(v, ..) => Step::Value(Some(*v)),
            TypedExpr::NullLit(_) => Step::Value(None),
            TypedExpr::Coerce { expr, from, to, .. } if from.is_integer() && to.is_integer() => self.run(expr)?,
            // `-1` is typed as `0 - 1`.
            TypedExpr::BinaryOp { left, op: op @ (BinOp::Add | BinOp::Sub), right, .. } => {
                let (Step::Value(Some(l)), Step::Value(Some(r))) = (self.run(left)?, self.run(right)?) else { return None };
                Step::Value(Some(if *op == BinOp::Add { l.checked_add(r)? } else { l.checked_sub(r)? }))
            }
            TypedExpr::If { cond, then_br, else_br, .. } => self.run(if self.holds(cond)? { then_br } else { else_br })?,
            TypedExpr::Block { stmts, expr, .. } => {
                for stmt in stmts {
                    let TypedStmt::Expr(e) = stmt else { return None };
                    if let Step::Return(v) = self.run(e)? {
                        return Some(Step::Return(v));
                    }
                }
                self.run(expr)?
            }
            TypedExpr::Return { value, .. } => match self.run(value)? {
                Step::Value(Some(v)) | Step::Return(v) => Step::Return(v),
                Step::Value(None) => return None,
            },
            _ => return None,
        })
    }

    fn holds(&self, e: &TypedExpr) -> Option<bool> {
        Some(match e {
            TypedExpr::BoolLit(v, _) => *v,
            TypedExpr::UnaryOp { op: UnaryOp::Not, operand, .. } => !self.holds(operand)?,
            TypedExpr::BinaryOp { left, op: BinOp::And, right, .. } => self.holds(left)? && self.holds(right)?,
            TypedExpr::BinaryOp { left, op: BinOp::Or, right, .. } => self.holds(left)? || self.holds(right)?,
            TypedExpr::BinaryOp { left, op, right, .. } => {
                let order = match (self.argument(left)?, self.argument(right)?) {
                    (false, true) => self.order,
                    (true, false) => self.order.reverse(),
                    _ => Ordering::Equal,
                };
                match op {
                    BinOp::Lt => order.is_lt(),
                    BinOp::LtEq => order.is_le(),
                    BinOp::Gt => order.is_gt(),
                    BinOp::GtEq => order.is_ge(),
                    BinOp::Eq => order.is_eq(),
                    BinOp::NotEq => order.is_ne(),
                    _ => return None,
                }
            }
            _ => return None,
        })
    }

    /// Whether `e` is the second argument, or `None` when it is neither.
    fn argument(&self, e: &TypedExpr) -> Option<bool> {
        match e {
            TypedExpr::LocalGet { slot, .. } if *slot == self.a => Some(false),
            TypedExpr::LocalGet { slot, .. } if *slot == self.b => Some(true),
            _ => None,
        }
    }
}
