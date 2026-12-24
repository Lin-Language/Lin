//! Literals a lambda returns when the expected result is a union such as `T | { "kind": "a" }`.
//! Inferred on its own such a literal widens (`"a"` to `String`) and binds `T`; one that no other
//! member accepts is checked against the member it is written for instead.
//!
//! Which member that is, if any, is read from the literal as written, so that literals nested
//! through callbacks are not inferred again at every level, and a failed check is remembered
//! while the outermost one is open.

use std::collections::HashSet;
use std::rc::Rc;

use lin_common::{Diagnostic, Span};
use lin_parse::ast::{ArrayElement, Expr, ObjectField};

use super::Checker;
use crate::typed_ir::TypedExpr;
use crate::types::Type;

#[derive(Clone)]
pub(crate) struct LiteralTails {
    /// The literals in result position: the body, its branch tails and its `return` values.
    spans: Rc<HashSet<Span>>,
    /// The members of the expected union that are `AnyVal` or have no type variable.
    members: Rc<Vec<Type>>,
}

/// How a literal as written sits with a type.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Written {
    /// It cannot be of the type.
    No,
    /// It is of the type only where its literals keep their literal types.
    Literal,
    /// Nothing it writes needs a literal type.
    Widened,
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
        let mut members = self.flat_union_members(expected);
        if members.len() < 2 {
            return None;
        }
        members.retain(|m| m.is_any_val() || !m.contains_type_var());
        let is_literal = |m: &Type| matches!(m, Type::StrLit(_) | Type::IntLit(_));
        let has_literal = members.iter().any(|m| {
            is_literal(m)
                || self.holds_literal_field(m, 0)
                || matches!(self.resolve_named_body(m), Some(Type::Map { value, .. })
                    if self.flat_union_members(&value).iter().any(is_literal) || self.holds_literal_field(&value, 1))
        });
        if !has_literal {
            return None;
        }
        let mut spans = HashSet::new();
        tails(body, &mut spans);
        (!spans.is_empty()).then(|| LiteralTails { spans: Rc::new(spans), members: Rc::new(members) })
    }

    fn written_as(&self, expr: &Expr, ty: &Type) -> Written {
        if ty.is_any_val() {
            return Written::Widened;
        }
        match self.resolve_named_body(ty).unwrap_or_else(|| ty.clone()) {
            Type::Union(members) => {
                let each = members.iter().map(|m| self.written_as(expr, m));
                each.max().unwrap_or(Written::No)
            }
            ty => match expr {
                Expr::StringLit(value, _) => match ty {
                    Type::StrLit(tag) if tag == *value => Written::Literal,
                    Type::Str => Written::Widened,
                    _ => Written::No,
                },
                Expr::IntLit(value, ..) => match ty {
                    Type::IntLit(tag) if tag == *value => Written::Literal,
                    Type::StrLit(_) | Type::IntLit(_) | Type::Str | Type::Object { .. } => Written::No,
                    _ => Written::Widened,
                },
                Expr::Object(written, ..) => match ty {
                    Type::Object { fields, .. } => self.object_written_as(written, &fields),
                    Type::Map { value, .. } => all_written(written.iter().map(|field| match field {
                        ObjectField::Pair(_, written) => self.written_as(written, &value),
                        _ => Written::Widened,
                    })),
                    _ => Written::No,
                },
                Expr::Array(items, ..) => match ty {
                    Type::Array(element) => all_written(items.iter().map(|i| self.element_written_as(i, &element))),
                    Type::FixedArray(elements) if elements.len() == items.len() => {
                        all_written(items.iter().zip(&elements).map(|(i, e)| self.element_written_as(i, e)))
                    }
                    _ => Written::No,
                },
                // Its type is not written, so it decides nothing.
                _ => Written::Widened,
            },
        }
    }

    fn element_written_as(&self, element: &ArrayElement, ty: &Type) -> Written {
        match element {
            ArrayElement::Expr(expr) => self.written_as(expr, ty),
            ArrayElement::Spread(_) => Written::Widened,
        }
    }

    fn object_written_as(&self, written: &[ObjectField], fields: &indexmap::IndexMap<String, Type>) -> Written {
        let mut keys = HashSet::new();
        let mut spread = false;
        let each = all_written(written.iter().map(|field| match field {
            ObjectField::Pair(Expr::StringLit(key, _), value) => {
                keys.insert(key.as_str());
                fields.get(key).map_or(Written::Widened, |ty| self.written_as(value, ty))
            }
            _ => {
                spread = true;
                Written::Widened
            }
        }));
        let missing = !spread
            && fields.iter().any(|(k, ty)| !keys.contains(k.as_str()) && !self.types_compatible(&Type::Null, ty));
        if missing {
            Written::No
        } else {
            each
        }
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
        let mut wanted = Vec::new();
        for member in hint.members.iter() {
            match self.written_as(expr, member) {
                Written::Widened => return self.infer_expr(expr),
                Written::Literal => wanted.push(member.clone()),
                Written::No => {}
            }
        }
        // Several members may fit: checking against their union chooses as an annotation does.
        let member = match wanted.len() {
            0 => return self.infer_expr(expr),
            1 => wanted.remove(0),
            _ => Type::Union(wanted),
        };
        let at = expr.span();
        let key = (at.file_id, at.start, at.end, member.to_string());
        self.literal_trial_depth += 1;
        let mut checked = None;
        if !self.literal_trials.contains_key(&key) {
            let before = self.checker_state_snapshot();
            match self.check_expr(expr, &member) {
                Ok(typed) => checked = Some(typed),
                Err(error) => {
                    self.restore_checker_state(before);
                    self.literal_trials.insert(key, Err(error));
                }
            }
        }
        let result = match checked {
            Some(typed) => Ok(typed),
            None => self.infer_expr(expr),
        };
        self.literal_trial_depth -= 1;
        if self.literal_trial_depth == 0 {
            self.literal_trials.clear();
        }
        result
    }
}

/// The whole of a literal from its parts.
fn all_written(parts: impl Iterator<Item = Written>) -> Written {
    let mut whole = Written::Widened;
    for part in parts {
        whole = match (whole, part) {
            (Written::No, _) | (_, Written::No) => Written::No,
            (a, b) => a.min(b),
        };
    }
    whole
}
