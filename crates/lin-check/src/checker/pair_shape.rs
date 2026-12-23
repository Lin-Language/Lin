//! A hint for an argument that must hold pairs where its own inference would make lists:
//! `take(xs.map(x => [f(x), x]))` with `take: <K, V>([K, V][]) => ..`, or `ap(x, y => [y, y])` with
//! `ap: <A, B>(A, (A) => [A, B]) => ..`.
//!
//! The hint is the parameter's type with every unknown renamed to a fresh variable. It travels from a
//! call's declared result to its arguments, and reaches a callback's result, where a list literal is
//! then checked as a tuple. It is only tried once the argument without it does not fit, so it never
//! changes how a program that already checks is typed.

use std::collections::HashMap;

use lin_common::Span;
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
                    (arg, _) if yields_calls(arg) && mentions(param) => {
                        Some(apply_type_subs(param, shaped))
                    }
                    _ => None,
                }
            })
            .collect()
    }

    /// Infer `arg`, a call or a branch or block that yields one, handed to a parameter of type
    /// `param`.
    pub(super) fn infer_call_argument(&mut self, arg: &Expr, param: &Type, hint: Option<Type>) -> Result<TypedExpr, Diagnostic> {
        self.infer_shaped(arg, param, hint, true, |ty| ty.clone(), |checker| checker.infer_expr(arg))
    }

    /// Type the callback `arg`, whose parameter declares the result `wanted`, by `run`.
    pub(super) fn type_shaped_callback(
        &mut self,
        arg: &Expr,
        wanted: &Type,
        run: impl FnMut(&mut Self) -> Result<TypedExpr, Diagnostic>,
    ) -> Result<TypedExpr, Diagnostic> {
        let result = |ty: &Type| match ty {
            Type::Function { ret, .. } => (**ret).clone(),
            other => other.clone(),
        };
        self.infer_shaped(arg, wanted, None, false, result, run)
    }

    /// Run `run`, and where what it yields has a list in a place that `wanted` has a tuple (or, for
    /// `retry_on_error`, does not check), run it again with that as a hint.
    fn infer_shaped(
        &mut self,
        arg: &Expr,
        wanted: &Type,
        hint: Option<Type>,
        retry_on_error: bool,
        result: impl Fn(&Type) -> Type,
        mut run: impl FnMut(&mut Self) -> Result<TypedExpr, Diagnostic>,
    ) -> Result<TypedExpr, Diagnostic> {
        let key = (arg.span().start, arg.span().end);
        // What an earlier attempt found, so that nested arguments are not tried both ways at every
        // level.
        let known = self.shaped_args.get(&key).copied();
        let hint = hint.or_else(|| (known == Some(true)).then(|| self.shape_of(wanted)));
        if let Some(hint) = hint {
            return self.run_hinted(arg, hint, &mut run);
        }
        if known == Some(false) || !holds_tuple(wanted) || self.callback_shapes.contains_key(&key) {
            return run(self);
        }
        let before = self.checker_state_snapshot();
        let first = run(self);
        let fits = |typed: &TypedExpr| !lists_for_tuples(wanted, &result(&typed.ty()));
        match &first {
            Ok(typed) if fits(typed) => return first,
            Err(_) if !retry_on_error => return first,
            _ => {}
        }
        self.restore_checker_state(before.clone());
        let hint = self.shape_of(wanted);
        self.shaped_args.insert(key, true);
        match self.run_hinted(arg, hint, &mut run) {
            Ok(shaped) if fits(&shaped) => Ok(shaped),
            _ => {
                self.restore_checker_state(before);
                self.shaped_args.insert(key, false);
                run(self)
            }
        }
    }

    /// Run `run` with `hint` for what `arg` yields. No hint outlives its argument.
    fn run_hinted(
        &mut self,
        arg: &Expr,
        hint: Type,
        run: &mut impl FnMut(&mut Self) -> Result<TypedExpr, Diagnostic>,
    ) -> Result<TypedExpr, Diagnostic> {
        let calls = self.call_shapes.clone();
        let callbacks = self.callback_shapes.clone();
        if let Expr::Function { span, .. } = arg {
            self.callback_shapes.insert((span.start, span.end), hint);
        } else {
            for_each_yielded_call(arg, &mut |span| {
                self.call_shapes.insert((span.start, span.end), hint.clone());
            });
        }
        let typed = run(self);
        self.call_shapes = calls;
        self.callback_shapes = callbacks;
        typed
    }

    /// What to write on the `val` named `name` for it to hold the tuples `param` wants.
    pub(super) fn val_tuple_help(&mut self, arg: &Expr, param: &Type, actual: &Type) -> Option<String> {
        let Expr::Ident(name, _) = arg else { return None };
        if !lists_for_tuples(param, actual) {
            return None;
        }
        let slot = self.env.lookup(name)?.slot;
        let value = self.list_vals.get(&slot)?.clone();
        let before = self.checker_state_snapshot();
        let shape = self.shape_of(param);
        let typed = self.run_hinted(&value, shape, &mut |checker| checker.infer_expr(&value));
        self.restore_checker_state(before);
        let written = typed
            .ok()
            .map(|typed| typed.ty())
            .filter(|ty| !lists_for_tuples(param, ty) && !ty.contains_type_var())
            .map(|ty| ty.to_string());
        Some(match written {
            Some(ty) => format!("a `val` keeps the type it was declared with: write `val {name}: {ty} = ...`"),
            None => format!(
                "a `val` keeps the type it was declared with, and a list written in it is a list, not a tuple: \
                 annotate `{name}` with a tuple type such as `[String, Int32][]`"
            ),
        })
    }
}

/// Whether `expr` is a call, or a branch or block whose value can be one.
pub(super) fn yields_calls(expr: &Expr) -> bool {
    let mut any = false;
    for_each_yielded_call(expr, &mut |_| any = true);
    any
}

fn for_each_yielded_call(expr: &Expr, f: &mut impl FnMut(Span)) {
    match expr {
        Expr::Call { span, .. } | Expr::DotCall { span, .. } => f(*span),
        Expr::If { then_branch, else_branch, .. } => {
            for_each_yielded_call(then_branch, f);
            for_each_yielded_call(else_branch, f);
        }
        Expr::Match { arms, .. } => arms.iter().for_each(|arm| for_each_yielded_call(&arm.body, f)),
        Expr::Block(_, tail, ..) => for_each_yielded_call(tail, f),
        _ => {}
    }
}

fn members(ty: &Type) -> &[Type] {
    match ty {
        Type::Union(variants) => variants,
        _ => std::slice::from_ref(ty),
    }
}

pub(super) fn holds_tuple(ty: &Type) -> bool {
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
        // A union that also has a member taking the list as it is does not call for a tuple.
        (Type::Union(variants), _) => {
            !variants.iter().any(|p| matches!(p, Type::TypeVar(_)))
                && members(actual).iter().any(|a| {
                    let mut alike = variants.iter().filter(|p| {
                        std::mem::discriminant(*p) == std::mem::discriminant(a)
                            || matches!((p, a), (Type::FixedArray(_), Type::Array(_)))
                    });
                    alike.next().is_some_and(|p| lists_for_tuples(p, a) && alike.all(|p| lists_for_tuples(p, a)))
                })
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
