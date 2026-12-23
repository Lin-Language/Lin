//! A function never becomes an `AnyVal` (spec §"AnyVal"): read back from one, it would be called with
//! unchecked arguments and could cross threads with the variables it captures. A generic body that
//! converts a `T` to `AnyVal` is fine for data, so the refusal is at the call that makes `T` a function,
//! decided once every body in the module has been checked.

use lin_common::{Diagnostic, Span};

use super::Checker;
use crate::compat::{contains_function, is_widened, mark_widened, note_widened, rigid_params_in};
use crate::types::Type;

/// An argument a generic parameter was bound to, at a call.
pub(crate) struct BoundArgument {
    param: u32,
    ty: Type,
    /// The enclosing functions' own type parameters in `ty`.
    rigid: Vec<u32>,
    span: Span,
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
        for (param, (arg, span)) in params.iter().zip(args) {
            self.bind(param, arg, *span, 0);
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
