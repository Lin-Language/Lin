//! A function never becomes an `AnyVal` (spec §"AnyVal"): read back from one, it would be called with
//! unchecked arguments and could cross threads with the variables it captures. A generic body that
//! converts a `T` to `AnyVal` is fine for data, so the refusal is at the call that makes `T` a function,
//! decided once every body in the module has been checked.

use lin_common::{Diagnostic, Span};
use lin_parse::ast::Expr;

use super::Checker;
use crate::compat::{contains_function, is_widened, mark_widened, note_widened, rigid_params_in};
use crate::types::Type;

/// An argument a generic parameter was bound to, at a call.
#[derive(Clone)]
pub(crate) struct BoundArgument {
    param: u32,
    ty: Type,
    /// The enclosing functions' own type parameters in `ty`.
    rigid: Vec<u32>,
    span: Span,
}

/// Whether `ty` is a generic function's own type, not yet instantiated. The enclosing functions' type
/// parameters are fixed here, so a function of those is not one.
fn is_generic_value(ty: &Type) -> bool {
    matches!(ty, Type::Function { .. })
        && super::helpers::mentions_quantified_tv(ty)
        && rigid_params_in_signature(ty).is_empty()
}

fn rigid_params_in_signature(ty: &Type) -> Vec<u32> {
    match ty {
        Type::Function { params, ret, .. } => params.iter().chain(std::iter::once(ret.as_ref())).flat_map(rigid_params_in).collect(),
        _ => Vec::new(),
    }
}

const HELP: &str = "a function cannot be passed as (or inside) an `AnyVal`; keep its function type";

impl Checker {
    /// A value of type `ty` is stored where an `AnyVal` is held.
    pub(crate) fn widen_into_any(&mut self, ty: &Type, span: Span) {
        if self.lenient_json {
            return;
        }
        if contains_function(ty, Some(&self.env), 0) {
            self.diagnostics.push(
                Diagnostic::error(span, format!("Expected type AnyVal, got {ty}")).with_help(HELP.to_string()),
            );
        }
        note_widened(ty);
    }

    /// Remember what the type parameters in `params` are bound to by arguments of the types `args`.
    pub(crate) fn note_bound_arguments(&mut self, params: &[Type], args: &[(Type, Span)]) {
        if self.lenient_json {
            return;
        }
        let from = self.bound_arguments.len();
        for (param, (arg, span)) in params.iter().zip(args) {
            if !is_generic_value(arg) {
                self.bind(param, arg, *span, 0);
            }
        }
        // A generic function passed as a value is instantiated by what the other arguments fixed.
        let fixed: std::collections::HashMap<u32, Type> =
            self.bound_arguments[from..].iter().map(|b| (b.param, b.ty.clone())).collect();
        for (param, (arg, span)) in params.iter().zip(args) {
            if is_generic_value(arg) {
                let expected = super::helpers::apply_type_subs(param, &fixed);
                self.note_generic_value(arg, &expected, *span);
            }
        }
    }

    /// Every generic function `expr` can yield is used at the type `expected`.
    pub(crate) fn note_generic_tails(&mut self, expr: &Expr, expected: &Type) {
        match expr {
            Expr::Ident(name, span) => {
                if let Some(declared) = self.env.effective_type(name) {
                    self.note_generic_value(&declared, expected, *span);
                }
            }
            Expr::If { then_branch, else_branch, .. } => {
                self.note_generic_tails(then_branch, expected);
                self.note_generic_tails(else_branch, expected);
            }
            Expr::Match { arms, .. } => arms.iter().for_each(|a| self.note_generic_tails(&a.body, expected)),
            Expr::Block(_, tail, ..) => self.note_generic_tails(tail, expected),
            _ => {}
        }
    }

    /// The generic function type `value` is used where `expected` is: a call that binds its parameters.
    pub(crate) fn note_generic_value(&mut self, value: &Type, expected: &Type, span: Span) {
        if self.lenient_json || !is_generic_value(value) {
            return;
        }
        let Type::Function { params, ret, .. } = value else { return };
        match expected {
            Type::Union(arms) => arms.iter().for_each(|a| self.note_generic_value(value, a, span)),
            Type::Function { params: want, ret: wanted, opaque: false, .. } => {
                for (p, w) in params.iter().zip(want) {
                    self.bind(p, w, span, 0);
                }
                self.bind(ret, wanted, span, 0);
            }
            _ => {}
        }
    }

    fn bind(&mut self, param: &Type, arg: &Type, span: Span, depth: usize) {
        if depth > 8 {
            return;
        }
        let d = depth + 1;
        match (param, arg) {
            (Type::TypeVar(id), _) if *id != u32::MAX => {
                // A lambda's own type may still be a variable here; it is resolved at the end.
                let rigid = rigid_params_in(arg);
                self.bound_arguments.push(BoundArgument { param: *id, ty: arg.clone(), rigid, span });
            }
            (Type::Array(p), Type::Array(a)) | (Type::Iterator(p), Type::Iterator(a)) => self.bind(p, a, span, d),
            (Type::Array(p), Type::FixedArray(es)) => es.iter().for_each(|a| self.bind(p, a, span, d)),
            (Type::Map { value: p, .. }, Type::Map { value: a, .. }) => self.bind(p, a, span, d),
            (Type::Object { fields: p, .. }, Type::Object { fields: a, .. }) => {
                for (k, p) in p.iter() {
                    if let Some(a) = a.get(k) {
                        self.bind(p, a, span, d);
                    }
                }
            }
            (Type::Function { params: pp, ret: pr, .. }, Type::Function { params: ap, ret: ar, .. }) => {
                for (p, a) in pp.iter().zip(ap) {
                    self.bind(p, a, span, d);
                }
                self.bind(pr, ar, span, d);
            }
            (Type::Union(ps), _) => ps.iter().for_each(|p| self.bind(p, arg, span, d)),
            _ => {}
        }
    }

    /// Refuse every call that binds a widened type parameter to a function.
    pub(crate) fn check_widened_arguments(&mut self) {
        let bound = std::mem::take(&mut self.bound_arguments);
        // A parameter passed on to a widening one widens too.
        while bound.iter().filter(|b| is_widened(b.param)).fold(false, |changed, b| {
            b.rigid.iter().fold(changed, |changed, id| mark_widened(*id) || changed)
        }) {}
        let subs = self.solved_type_vars.clone();
        let mut reported = std::collections::HashSet::new();
        for b in bound.iter().filter(|b| is_widened(b.param)) {
            let ty = super::helpers::apply_type_subs(&b.ty, &subs);
            if contains_function(&ty, Some(&self.env), 0) && reported.insert((b.span.start, b.span.end)) {
                self.diagnostics.push(
                    Diagnostic::error(
                        b.span,
                        format!("`{ty}` cannot be passed here: the generic function converts it to `AnyVal`"),
                    )
                    .with_help(HELP.to_string()),
                );
            }
        }
    }
}
