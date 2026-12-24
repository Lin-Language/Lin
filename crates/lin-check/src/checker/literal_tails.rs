//! Literals a lambda returns when the expected result is a union such as `T | { "kind": "a" }`.
//! Inferred on its own such a literal widens (`"a"` to `String`) and binds `T`; one that no other
//! member accepts is checked against the member it is written for instead.

use std::collections::HashSet;
use std::rc::Rc;

use lin_common::{Diagnostic, Span};
use lin_parse::ast::Expr;

use super::Checker;
use crate::typed_ir::TypedExpr;
use crate::types::Type;

#[derive(Clone)]
pub(crate) struct LiteralTails {
    /// The literals in result position: the body, its branch tails and its `return` values.
    spans: Rc<HashSet<Span>>,
    /// The members of the expected union.
    members: Rc<Vec<Type>>,
    /// The members without a type variable that have a literal type to keep.
    literal_members: Rc<Vec<Type>>,
}

fn tails(expr: &Expr, out: &mut HashSet<Span>) {
    match expr {
        Expr::Object(..) | Expr::Array(..) | Expr::StringLit(..) | Expr::IntLit(..) => {
            out.insert(expr.span());
        }
        Expr::Block(_, tail, ..) => {
            lin_parse::return_check::for_each_child(expr, &mut |e| {
                if !std::ptr::eq(e, &**tail) {
                    returned(e, out);
                }
            });
            tails(tail, out);
        }
        Expr::If { condition, then_branch, else_branch, .. } => {
            returned(condition, out);
            tails(then_branch, out);
            tails(else_branch, out);
        }
        Expr::Match { scrutinee, arms, .. } => {
            returned(scrutinee, out);
            arms.iter().for_each(|arm| tails(&arm.body, out));
        }
        _ => returned(expr, out),
    }
}

/// The values of the `return`s inside `expr` that belong to the same function.
fn returned(expr: &Expr, out: &mut HashSet<Span>) {
    match expr {
        Expr::Return(Some(value), _) => tails(value, out),
        Expr::Function { .. } => {}
        _ => lin_parse::return_check::for_each_child(expr, &mut |e| returned(e, out)),
    }
}

impl Checker {
    pub(crate) fn literal_tails(&self, body: &Expr, expected: &Type) -> Option<LiteralTails> {
        let members = self.flat_union_members(expected);
        if members.len() < 2 {
            return None;
        }
        let literal_members: Vec<Type> = members
            .iter()
            .filter(|m| {
                !m.contains_type_var()
                    && (matches!(m, Type::StrLit(_) | Type::IntLit(_)) || self.holds_literal_field(m, 0))
            })
            .cloned()
            .collect();
        if literal_members.is_empty() {
            return None;
        }
        let mut spans = HashSet::new();
        tails(body, &mut spans);
        (!spans.is_empty()).then(|| LiteralTails {
            spans: Rc::new(spans),
            members: Rc::new(members),
            literal_members: Rc::new(literal_members),
        })
    }

    /// Infer `expr` if it is one of the current function's result literals.
    pub(crate) fn infer_literal_tail(&mut self, expr: &Expr) -> Option<Result<TypedExpr, Diagnostic>> {
        let hint = self.ret_frames.last()?.literals.clone()?;
        if !hint.spans.contains(&expr.span()) {
            return None;
        }
        self.ret_frames.last_mut()?.literals = None;
        let result = self.infer_against_members(expr, &hint);
        if let Some(frame) = self.ret_frames.last_mut() {
            frame.literals = Some(hint);
        }
        Some(result)
    }

    fn infer_against_members(&mut self, expr: &Expr, hint: &LiteralTails) -> Result<TypedExpr, Diagnostic> {
        let before = self.checker_state_snapshot();
        let own = self.infer_expr(expr)?;
        let ty = own.ty();
        let accepted = hint.members.iter().any(|m| {
            m.is_any_val() || (!m.contains_type_var() && self.types_compatible(&ty, m))
        });
        if accepted {
            return Ok(own);
        }
        self.restore_checker_state(before);
        for member in hint.literal_members.iter() {
            let before = self.checker_state_snapshot();
            if let Ok(typed) = self.check_expr(expr, member) {
                return Ok(typed);
            }
            self.restore_checker_state(before);
        }
        self.infer_expr(expr)
    }
}
