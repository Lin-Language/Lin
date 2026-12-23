//! A hint for a call whose result must hold pairs where its own inference would make lists:
//! `take(xs.map(x => [f(x), x]))` with `take: <K, V>([K, V][]) => ..`.
//!
//! The hint is the parameter's type with every unknown renamed to a fresh variable. It travels from a
//! call's declared result to its arguments, and reaches a callback's result, where a list literal is
//! then checked as a tuple. It is only tried once the call without it does not fit, so it never
//! changes how a program that already checks is typed.

use std::collections::HashMap;

use lin_parse::ast::Expr;

use super::helpers::apply_type_subs;
use super::*;

impl Checker {
    /// `param` with its type parameters renamed, so that they cannot be taken for the callee's own.
    pub(super) fn shape_of(&mut self, param: &Type) -> Type {
        let mut ids = Vec::new();
        collect_type_var_ids(param, &mut ids);
        let renames: HashMap<u32, Type> = ids
            .into_iter()
            .filter(|id| *id != u32::MAX && !crate::compat::is_rigid_type_param(*id))
            .map(|id| (id, self.env.fresh_type_var()))
            .collect();
        self.shape_vars.extend(renames.values().filter_map(|ty| match ty {
            Type::TypeVar(id) => Some(*id),
            _ => None,
        }));
        apply_type_subs(param, &renames)
    }

    pub(super) fn mentions_shape_var(&self, ty: &Type) -> bool {
        let mut ids = Vec::new();
        collect_type_var_ids(ty, &mut ids);
        ids.iter().any(|id| self.shape_vars.contains(id))
    }

    /// The type parameters of a callee with result `declared` that `shape` says are built of tuples.
    pub(super) fn shaped_type_params(declared: &Type, shape: &Type) -> HashMap<u32, Type> {
        let mut subs = HashMap::new();
        // A dispatching combinator declares a union of containers: match like with like.
        for declared in members(declared) {
            for shape in members(shape) {
                if std::mem::discriminant(declared) == std::mem::discriminant(shape) {
                    super::helpers::collect_type_subs(declared, shape, &mut subs);
                }
            }
        }
        subs.retain(|id, ty| *id != u32::MAX && holds_tuple(ty));
        subs
    }

    /// Hand each argument its part of `shaped`: a callback's result is remembered by its position, a
    /// call's is returned for when that argument is inferred.
    pub(super) fn shape_arguments(&mut self, args: &[Expr], params: &[Type], shaped: &HashMap<u32, Type>) -> Vec<Option<Type>> {
        let mentions = |ty: &Type| {
            let mut ids = Vec::new();
            collect_type_var_ids(ty, &mut ids);
            ids.iter().any(|id| shaped.contains_key(id))
        };
        args.iter()
            .enumerate()
            .map(|(i, arg)| {
                let param = params.get(i)?;
                match (arg, param) {
                    (Expr::Function { span, .. }, Type::Function { ret, .. }) if mentions(ret) => {
                        self.callback_shapes.insert((span.start, span.end), apply_type_subs(ret, shaped));
                        None
                    }
                    (Expr::Call { .. } | Expr::DotCall { .. }, _) if mentions(param) => {
                        Some(apply_type_subs(param, shaped))
                    }
                    _ => None,
                }
            })
            .collect()
    }

    /// Infer the call `arg`, handed to a parameter of type `param`. Where it does not check, or its
    /// result has a list in a place that `param` has a tuple, infer it again with that as a hint.
    pub(super) fn infer_call_argument(&mut self, arg: &Expr, param: &Type, hint: Option<Type>) -> Result<TypedExpr, Diagnostic> {
        // A callback's hint does not outlive the argument it was found for.
        let shapes = self.callback_shapes.clone();
        let typed = self.infer_shaped_argument(arg, param, hint, &shapes);
        self.callback_shapes = shapes;
        typed
    }

    fn infer_shaped_argument(
        &mut self,
        arg: &Expr,
        param: &Type,
        hint: Option<Type>,
        shapes: &HashMap<(u32, u32), Type>,
    ) -> Result<TypedExpr, Diagnostic> {
        let key = (arg.span().start, arg.span().end);
        // What an earlier attempt found, so that nested calls are not tried both ways at every level.
        let known = self.shaped_calls.get(&key).copied();
        let hint = hint.or_else(|| (known == Some(true)).then(|| self.shape_of(param)));
        if let Some(hint) = hint {
            return self.infer_with_shape(arg, hint);
        }
        if known == Some(false) || !holds_tuple(param) {
            return self.infer_expr(arg);
        }
        let before = self.checker_state_snapshot();
        let first = self.infer_expr(arg);
        if first.as_ref().is_ok_and(|typed| !lists_for_tuples(param, &typed.ty())) {
            return first;
        }
        self.restore_checker_state(before.clone());
        let hint = self.shape_of(param);
        self.shaped_calls.insert(key, true);
        match self.infer_with_shape(arg, hint) {
            Ok(shaped) if !lists_for_tuples(param, &shaped.ty()) => Ok(shaped),
            _ => {
                self.restore_checker_state(before);
                self.callback_shapes = shapes.clone();
                self.shaped_calls.insert(key, false);
                self.infer_expr(arg)
            }
        }
    }

    fn infer_with_shape(&mut self, arg: &Expr, hint: Type) -> Result<TypedExpr, Diagnostic> {
        self.shape_hint = Some(hint);
        let typed = self.infer_expr(arg);
        self.shape_hint = None;
        typed
    }
}

fn members(ty: &Type) -> &[Type] {
    match ty {
        Type::Union(variants) => variants,
        _ => std::slice::from_ref(ty),
    }
}

fn holds_tuple(ty: &Type) -> bool {
    match ty {
        Type::Union(variants) => variants.iter().any(holds_tuple),
        Type::FixedArray(_) => true,
        Type::Array(e) => holds_tuple(e),
        Type::Map { value, .. } => holds_tuple(value),
        Type::Object { fields, .. } => fields.values().any(holds_tuple),
        _ => false,
    }
}

/// Whether `actual` has a list in a place where `param` has a tuple.
fn lists_for_tuples(param: &Type, actual: &Type) -> bool {
    match (param, actual) {
        (Type::Union(variants), _) => {
            variants.iter().any(|p| members(actual).iter().any(|a| lists_for_tuples(p, a)))
        }
        (Type::FixedArray(_), Type::Array(e)) => !e.is_any_val(),
        (Type::FixedArray(ps), Type::FixedArray(es)) => ps.iter().zip(es).any(|(p, a)| lists_for_tuples(p, a)),
        (Type::Array(p), Type::Array(a)) => lists_for_tuples(p, a),
        (Type::Map { value: p, .. }, Type::Map { value: a, .. }) => lists_for_tuples(p, a),
        (Type::Object { fields: ps, .. }, Type::Object { fields: es, .. }) => {
            ps.iter().any(|(k, p)| es.get(k).is_some_and(|a| lists_for_tuples(p, a)))
        }
        _ => false,
    }
}
