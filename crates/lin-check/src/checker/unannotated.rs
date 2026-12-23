//! Parameters typed by their uses. An unannotated parameter with no type from its context gets a type
//! variable: it stays dynamic unless a use of the function solves it, and every later use must then
//! agree. The body was checked before any use, so an operator in it that was typed as dynamic cannot
//! take the solved type; that is reported here, before lowering.

use std::collections::HashMap;

use lin_common::{Diagnostic, Span};
use lin_parse::ast::{BinOp, Pattern};

use super::thread_globals::{for_each_child, strip_coerce};
use super::Checker;
use crate::typed_ir::*;
use crate::types::Type;
use crate::widen::widen_numeric;

impl Checker {
    pub(crate) fn inferred_param_type(&mut self, pattern: &Pattern) -> Type {
        let Pattern::Ident(name, span) = pattern else { return self.env.fresh_type_var() };
        // A forward declaration and the body it declares share the variable.
        if let Some((id, _)) = self.inferred_params.iter().find(|(_, (_, s))| s == span) {
            return self.resolve_inferred_params(Type::TypeVar(*id));
        }
        let ty = self.env.fresh_type_var();
        if let Type::TypeVar(id) = &ty {
            self.inferred_params.insert(*id, (name.clone(), *span));
        }
        ty
    }

    /// `ty` with the parameter types already solved by an earlier use filled in.
    pub(crate) fn resolve_inferred_params(&self, ty: Type) -> Type {
        if self.inferred_params.is_empty() || !ty.contains_type_var() {
            return ty;
        }
        let solved: HashMap<u32, Type> = self
            .solved_type_vars
            .iter()
            .filter(|(id, _)| self.inferred_params.contains_key(id))
            .map(|(id, ty)| (*id, ty.clone()))
            .collect();
        if solved.is_empty() { ty } else { crate::zonk::zonk_type(&ty, &solved) }
    }
}

pub(crate) fn stale_operators(statements: &[TypedStmt], inferred: &HashMap<u32, (String, Span)>) -> Vec<Diagnostic> {
    let mut walk = Walk { inferred, params: HashMap::new(), errors: Vec::new() };
    if !inferred.is_empty() {
        for stmt in statements {
            walk.stmt(stmt);
        }
    }
    walk.errors
}

/// Whether an operand makes arithmetic dynamic (ADR-009).
fn is_dynamic(ty: &Type) -> bool {
    matches!(ty, Type::TypeVar(_)) || matches!(ty, Type::Union(members) if members.iter().any(Type::is_any_val))
}

/// Whether a bitwise result disagrees with its static operands, having been typed while they were not.
fn is_stale_bitwise(op: BinOp, left: &Type, right: &Type, result: &Type) -> bool {
    if !left.is_integer() || !right.is_integer() {
        return !is_dynamic(left) && !is_dynamic(right);
    }
    match op {
        BinOp::Shl | BinOp::Shr => result != left,
        _ => widen_numeric(left, right).is_some_and(|wide| *result != wide),
    }
}

struct Walk<'a> {
    inferred: &'a HashMap<u32, (String, Span)>,
    /// Slot of each enclosing function's parameter.
    params: HashMap<usize, (String, Type)>,
    errors: Vec<Diagnostic>,
}

impl Walk<'_> {
    fn stmt(&mut self, stmt: &TypedStmt) {
        match stmt {
            TypedStmt::Val { value, .. }
            | TypedStmt::Var { value, .. }
            | TypedStmt::Destructure { value, .. }
            | TypedStmt::ArrayDestructure { value, .. }
            | TypedStmt::Expr(value) => self.expr(value),
            TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => {}
        }
    }

    fn expr(&mut self, expr: &TypedExpr) {
        match expr {
            TypedExpr::Function { params, .. } => {
                for p in params {
                    self.params.insert(p.slot, (p.name.clone(), p.ty.clone()));
                }
            }
            TypedExpr::BinaryOp { left, op, right, result_type: Type::TypeVar(u32::MAX), span }
                if matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod)
                    && !is_dynamic(&left.ty())
                    && !is_dynamic(&right.ty()) =>
            {
                self.report(left, right, *span);
            }
            TypedExpr::BinaryOp { left, op, right, result_type, span }
                if matches!(op, BinOp::BAnd | BinOp::BOr | BinOp::BXor | BinOp::Shl | BinOp::Shr)
                    && is_stale_bitwise(*op, &left.ty(), &right.ty(), result_type) =>
            {
                self.report(left, right, *span);
            }
            TypedExpr::Block { stmts, expr, .. } => {
                for s in stmts {
                    self.stmt(s);
                }
                self.expr(expr);
                return;
            }
            _ => {}
        }
        for_each_child(expr, &mut |child| self.expr(child));
    }

    fn report(&mut self, left: &TypedExpr, right: &TypedExpr, span: Span) {
        let param = [left, right].into_iter().find_map(|operand| match strip_coerce(operand) {
            TypedExpr::LocalGet { slot, .. } => self.params.get(slot),
            _ => None,
        });
        let span_of = |name: &str| self.inferred.values().find(|(n, _)| n == name).map(|(_, s)| *s);
        let diagnostic = match param.and_then(|(name, ty)| span_of(name).map(|s| (name, ty, s))) {
            Some((name, ty, param_span)) => Diagnostic::error(
                param_span,
                format!("cannot infer the type of parameter `{name}` before it is used in arithmetic"),
            )
            .with_help(if ty.is_numeric() {
                format!("annotate it, for example `{name}: {ty}`")
            } else {
                "annotate it with its type".to_string()
            }),
            None => Diagnostic::error(span, "cannot infer the operand types of this arithmetic".to_string())
                .with_help("annotate the parameters of the enclosing function".to_string()),
        };
        if !self.errors.iter().any(|e| e.span == diagnostic.span) {
            self.errors.push(diagnostic);
        }
    }
}
