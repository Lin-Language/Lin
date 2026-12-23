//! Parameters typed by their uses. An unannotated parameter with no type from its context gets a type
//! variable: it stays dynamic unless a use of the function solves it, and every later use must then
//! agree. The body was checked before any use, so an operator in it that was typed as dynamic cannot
//! take the solved type; that is reported here, before lowering.

use std::collections::HashMap;

use lin_common::{Diagnostic, Span};
use lin_parse::ast::{BinOp, Expr, Pattern};

use super::thread_globals::{for_each_child, strip_coerce};
use super::{collect_type_var_ids, Checker};
use crate::typed_ir::*;
use crate::types::Type;
use crate::widen::widen_numeric;

impl Checker {
    pub(crate) fn inferred_param_type(&mut self, pattern: &Pattern) -> Type {
        let Pattern::Ident(name, span) = pattern else { return self.env.fresh_type_var() };
        // A forward declaration and the body it declares share the variable.
        if let Some(id) = self.inferred_by_span.get(span) {
            return self.resolve_inferred_params(Type::TypeVar(*id));
        }
        let ty = self.env.fresh_type_var();
        if let Type::TypeVar(id) = &ty {
            self.inferred_params.insert(*id, (name.clone(), *span));
            self.inferred_by_span.insert(*span, *id);
            crate::compat::name_dynamic_type_var(*id);
        }
        ty
    }

    pub(crate) fn note_inferred_slot(&mut self, slot: usize, name_span: Option<Span>) {
        if let Some(span) = name_span.filter(|span| self.inferred_by_span.contains_key(span)) {
            self.inferred_slots.insert(slot, span);
        }
    }

    /// `ty` with the parameter types already solved by an earlier use filled in.
    pub(crate) fn resolve_inferred_params(&self, ty: Type) -> Type {
        if self.inferred_params.is_empty() || !ty.contains_type_var() {
            return ty;
        }
        let mut pending = Vec::new();
        collect_type_var_ids(&ty, &mut pending);
        let mut solved = HashMap::new();
        while let Some(id) = pending.pop() {
            if solved.contains_key(&id) || !self.inferred_params.contains_key(&id) {
                continue;
            }
            if let Some(solution) = self.solved_type_vars.get(&id) {
                collect_type_var_ids(solution, &mut pending);
                solved.insert(id, solution.clone());
            }
        }
        if solved.is_empty() { ty } else { crate::zonk::zonk_type(&ty, &solved) }
    }

    /// The type `??` sees for its left operand. A declared function's parameter without an
    /// annotation, and what is read out of one, is dynamic and so may be null; a parameter that
    /// is itself given a default stays dynamic.
    pub(crate) fn coalesced_operand_type(&mut self, operand: &TypedExpr) -> Type {
        let ty = operand.ty();
        let Type::TypeVar(_) = ty else { return ty };
        let mut root = strip_coerce(operand);
        while let TypedExpr::Index { object, .. } | TypedExpr::FieldGet { object, .. } = root {
            root = strip_coerce(object);
        }
        let TypedExpr::LocalGet { slot, .. } = root else { return ty };
        let Some(&id) = self.inferred_slots.get(slot).and_then(|span| self.inferred_by_span.get(span)) else {
            return ty;
        };
        if !self.declared_inferred_params.contains(&id) {
            return ty;
        }
        if matches!(strip_coerce(operand), TypedExpr::LocalGet { .. }) {
            self.record_solved(id, Type::TypeVar(u32::MAX));
        }
        Type::TypeVar(u32::MAX)
    }

    /// `infer_call_checked`, saying where a parameter without an annotation got its type when a
    /// use disagrees with it.
    pub(super) fn infer_call_as_typed(
        &mut self,
        func: &Expr,
        args: &[Expr],
        partial: bool,
        span: Span,
    ) -> Result<TypedExpr, Diagnostic> {
        if self.inferred_params.is_empty() {
            return self.infer_call_checked(func, args, partial, span);
        }
        let callee = self.inferred_params_of(func);
        let unsolved: Vec<(usize, u32)> =
            callee.iter().copied().filter(|(_, id)| !self.solved_type_vars.contains_key(id)).collect();
        let result = self.infer_call_checked(func, args, partial, span);
        match result {
            Ok(typed) => {
                for (i, id) in unsolved {
                    if let Some(arg) = args.get(i).filter(|_| self.solved_type_vars.contains_key(&id)) {
                        self.inferred_first_use.insert(id, arg.span());
                    }
                }
                Ok(typed)
            }
            Err(error) => Err(self.explain_inferred_mismatch(&callee, args, error)),
        }
    }

    /// The `(position, variable)` of each inferred parameter of the function `expr` names.
    fn inferred_params_of(&self, expr: &Expr) -> Vec<(usize, u32)> {
        let Expr::Ident(name, _) = expr else { return Vec::new() };
        let Some(Type::Function { params, .. }) = self.env.lookup(name).map(|info| &info.ty) else {
            return Vec::new();
        };
        params
            .iter()
            .enumerate()
            .filter_map(|(i, p)| match p {
                Type::TypeVar(id) if self.inferred_params.contains_key(id) => Some((i, *id)),
                _ => None,
            })
            .collect()
    }

    fn explain_inferred_mismatch(&mut self, callee: &[(usize, u32)], args: &[Expr], error: Diagnostic) -> Diagnostic {
        for &(i, id) in callee {
            let (Some(arg), Some(solved)) = (args.get(i), self.solved_type_vars.get(&id).cloned()) else { continue };
            if error.span.start < arg.span().start || error.span.end > arg.span().end {
                continue;
            }
            let snapshot = self.checker_state_snapshot();
            let found = self.infer_expr(arg).map(|typed| typed.ty());
            self.restore_checker_state(snapshot);
            let Ok(found) = found else { continue };
            if self.types_compatible(&found, &solved) {
                continue;
            }
            let name = &self.inferred_params[&id].0;
            let (from, first_use) = match self.inferred_first_use.get(&id) {
                Some(first_use) => ("its first use", Some(*first_use)),
                None => ("how the function uses it", None),
            };
            let diagnostic = Diagnostic::error(
                arg.span(),
                format!("`{name}` has no annotation, so it took its type, {solved}, from {from}; this argument is {found}"),
            )
            .with_help(format!(
                "annotate `{name}`, or make the function generic, `<T>({name}: T) => …`, if it should take both"
            ));
            return match first_use {
                Some(first_use) => diagnostic.with_note(first_use, "first used here"),
                None => diagnostic,
            };
        }
        // A function passed as a value disagrees with its own earlier use.
        args.iter().fold(error, |error, arg| {
            let Expr::Ident(function, _) = arg else { return error };
            self.inferred_params_of(arg).into_iter().fold(error, |error, (_, id)| {
                match (self.solved_type_vars.get(&id), self.inferred_first_use.get(&id)) {
                    (Some(solved), Some(first_use)) => {
                        let name = &self.inferred_params[&id].0;
                        error.with_note(
                            *first_use,
                            format!("`{function}`'s parameter `{name}` took the type {solved} from this use"),
                        )
                    }
                    _ => error,
                }
            })
        })
    }
}

/// Whether `ty` is that of an empty array, which leaves what it holds open.
pub(crate) fn says_nothing(ty: &Type) -> bool {
    match ty {
        Type::Never => true,
        Type::Array(element) | Type::Iterator(element) => says_nothing(element),
        Type::FixedArray(elements) => elements.iter().all(says_nothing),
        _ => false,
    }
}

pub(crate) fn stale_operators(
    statements: &[TypedStmt],
    slots: &HashMap<usize, Span>,
    params: &HashMap<u32, (String, Span)>,
    by_span: &HashMap<Span, u32>,
) -> Vec<Diagnostic> {
    let mut walk = Walk { slots, inferred: params, by_span, types: HashMap::new(), errors: Vec::new() };
    if !params.is_empty() {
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
    slots: &'a HashMap<usize, Span>,
    inferred: &'a HashMap<u32, (String, Span)>,
    by_span: &'a HashMap<Span, u32>,
    /// The solved type of each enclosing function's parameter, by slot.
    types: HashMap<usize, Type>,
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
                    self.types.insert(p.slot, p.ty.clone());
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
        let param = [left, right].into_iter().find_map(|operand| {
            let TypedExpr::LocalGet { slot, .. } = strip_coerce(operand) else { return None };
            let param_span = *self.slots.get(slot)?;
            let (name, _) = &self.inferred[self.by_span.get(&param_span)?];
            Some((name, self.types.get(slot)?, param_span))
        });
        let diagnostic = match param {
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
