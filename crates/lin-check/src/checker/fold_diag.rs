//! The error for a call whose callback does not return the type of the running value it is handed,
//! as in `xs.reduce(start, (acc, x) => ...)`: any parameter `(.., T, ..) => T` of a generic function.

use lin_common::{Diagnostic, Span};
use lin_parse::ast::{Expr, Param, Pattern};

use super::helpers::apply_type_subs;
use super::source_help::literal_text;
use super::Checker;
use crate::types::{LambdaSet, Type};

/// Where the running value's type comes from.
enum Start<'a> {
    Annotation(&'a Param),
    Argument(&'a Expr),
    Result,
}

impl Checker {
    /// `error`, or what it comes down to where that is a callback returning another type than the
    /// running value's. Changes only what is reported.
    pub(crate) fn explain_fold_mismatch(
        &mut self,
        func: &Expr,
        args: &[Expr],
        expected: Option<&Type>,
        error: Diagnostic,
    ) -> Diagnostic {
        let key = (error.span.start, error.span.end, error.message.clone());
        // An enclosing call sees the same error again: answering from here keeps nesting linear.
        if let Some(explained) = self.fold_explanations.get(&key) {
            return explained.clone();
        }
        let Expr::Ident(name, _) = func else { return error };
        if self.env.is_overloaded(name) {
            return error;
        }
        let Some(Type::Function { params, ret, .. }) = self.env.effective_type(name) else { return error };
        let mut explained = None;
        let mut fold_shaped = false;
        for (k, (param, arg)) in params.iter().zip(args).enumerate() {
            let Type::Function { params: handed, ret: returned, .. } = param else { continue };
            let Type::TypeVar(id) = **returned else { continue };
            if id == u32::MAX || !handed.contains(returned) || !matches!(arg, Expr::Function { .. }) {
                continue;
            }
            fold_shaped = true;
            explained = self.fold_mismatch_at(k, id, args, &params, &ret, expected, &error);
            if explained.is_some() {
                break;
            }
        }
        if !fold_shaped {
            return error;
        }
        let explained = explained.unwrap_or(error);
        self.fold_explanations.insert(key, explained.clone());
        self.fold_explanations
            .insert((explained.span.start, explained.span.end, explained.message.clone()), explained.clone());
        explained
    }

    #[allow(clippy::too_many_arguments)]
    fn fold_mismatch_at(
        &mut self,
        k: usize,
        id: u32,
        args: &[Expr],
        params: &[Type],
        declared_ret: &Type,
        expected: Option<&Type>,
        error: &Diagnostic,
    ) -> Option<Diagnostic> {
        let (Type::Function { params: handed, .. }, Expr::Function { params: written, body, .. }) =
            (&params[k], &args[k])
        else {
            return None;
        };
        let var = Type::TypeVar(id);
        let seed = params.iter().zip(args).find(|(p, a)| **p == var && !matches!(a, Expr::Function { .. }));
        let seed = seed.map(|(_, a)| a);
        let within = |outer: Span| {
            error.span.file_id == outer.file_id && (outer.start..=outer.end).contains(&error.span.start)
        };
        if !within(args[k].full_span()) && !seed.is_some_and(|s| within(s.full_span())) {
            return None;
        }

        let annotated = handed.iter().zip(written).find_map(|(h, w)| {
            let annotation = w.type_ann.as_ref().filter(|_| *h == var)?;
            Some((crate::resolve::resolve_type(annotation, &self.env).ok()?, w))
        });
        let snap = self.checker_state_snapshot();
        let mut subs = std::collections::HashMap::new();
        for (param, arg) in params.iter().zip(args) {
            if !matches!(arg, Expr::Function { .. }) {
                if let Ok(typed) = self.infer_expr(arg) {
                    self.collect_and_save_subs_no_clobber(param, &typed.ty(), &mut subs);
                }
            }
        }
        // A union result is the callback's to meet member by member, which its own error says best.
        let declared = expected.filter(|t| {
            *declared_ret == var && !t.contains_type_var() && !matches!(self.expand_named_aliases(t), Type::Union(_))
        });
        let found = match annotated {
            Some((ty, at)) => Some((ty, Start::Annotation(at))),
            None => match (seed, declared) {
                (Some(seed), _) if !super::call::is_unfixed_literal(seed) => {
                    self.infer_expr(seed).ok().map(|t| (t.ty(), Start::Argument(seed)))
                }
                (_, Some(declared)) => Some((declared.clone(), Start::Result)),
                (Some(seed), None) if !(*declared_ret == var && expected.is_some()) => {
                    self.infer_expr(seed).ok().map(|t| (t.ty(), Start::Argument(seed)))
                }
                _ => None,
            },
        };
        let returned = found.as_ref().and_then(|(start, _)| {
            subs.insert(id, start.clone());
            // The callback typed against the running value it is handed, its result left open.
            let open = Type::Function {
                params: handed.iter().map(|p| apply_type_subs(p, &subs)).collect(),
                ret: Box::new(var.clone()),
                required: handed.len(),
                lset: LambdaSet::Top,
                opaque: false,
            };
            if !super::call::expected_fn_params_fully_pinned(&open) {
                return None;
            }
            let mut open_params = params.to_vec();
            open_params[k] = open;
            match self.type_callback_arg(k, args, &open_params, &Default::default()).ok()?.ty() {
                Type::Function { ret, .. } => Some(*ret),
                _ => None,
            }
        });
        self.restore_checker_state(snap);
        let (start, origin) = found?;
        let returned = returned?;
        if returned.contains_type_var() || self.arg_compatible(&returned, &start) {
            return None;
        }

        let holds_both = self.type_holding_both(&start, &returned);
        let numeric = holds_both.is_numeric();
        let show = |checker: &Self, t: &Type| crate::compat::alias_display_type(t, &checker.env).to_string();
        let (start, returned, holds_both) = (show(self, &start), show(self, &returned), show(self, &holds_both));
        let result = result_expr(body).full_span();
        let (message, at, note, help) = match origin {
            Start::Annotation(param) => (
                format!("the running value is annotated {start} but the callback returns {returned}"),
                match &param.pattern {
                    Pattern::Ident(_, span) => *span,
                    _ => args[k].span(),
                },
                format!("the running value is {start} here"),
                format!("annotate it `{holds_both}`, or drop the annotation"),
            ),
            Start::Result => (
                format!("the running value must be {start}, as the result of this call, but the callback returns {returned}"),
                args[k].span(),
                format!("this callback hands back the running value"),
                format!("if the result is declared {start}, declare it `{holds_both}`"),
            ),
            Start::Argument(seed) => {
                let help = match seed {
                    Expr::Ident(name, _) => {
                        let example = if numeric { "0" } else { "..." };
                        format!(
                            "give `{name}` the wider type where it is declared (a callback parameter takes it from the enclosing call's start value), e.g. `val start: {holds_both} = {example}`"
                        )
                    }
                    other => format!(
                        "give the start value the wider type, e.g. `val start: {holds_both} = {}`",
                        literal_text(other).unwrap_or_else(|| "...".to_string())
                    ),
                };
                (
                    format!("the running value starts as {start} but the callback returns {returned}"),
                    seed.full_span(),
                    format!("the running value starts as {start} here"),
                    help,
                )
            }
        };
        Some(Diagnostic::error(result, message).with_note(at, note).with_help(help))
    }

    /// The type to declare the running value as, so that it holds the start and the results.
    fn type_holding_both(&self, start: &Type, returned: &Type) -> Type {
        let same_shape = matches!(
            (start, returned),
            (Type::Array(_) | Type::FixedArray(_), Type::Array(_) | Type::FixedArray(_))
                | (Type::Object { .. }, Type::Object { .. })
                | (Type::Map { .. }, Type::Map { .. })
        );
        if let (Type::Object { fields: first, .. }, Type::Object { fields: then, .. }) = (start, returned) {
            if first.len() == then.len() && first.keys().all(|k| then.contains_key(k)) {
                let mut held = returned.clone();
                if let Type::Object { fields, .. } = &mut held {
                    for (key, ty) in fields.iter_mut() {
                        *ty = self.type_holding_both(&first[key], ty);
                    }
                }
                return held;
            }
        }
        if same_shape || self.arg_compatible(start, returned) {
            return returned.clone();
        }
        let members = |t: &Type| match t {
            Type::Union(members) => members.clone(),
            other => vec![other.clone()],
        };
        let mut all = members(start);
        for t in members(returned) {
            if !all.contains(&t) {
                all.push(t);
            }
        }
        // `T | Null`, the way it is written.
        all.sort_by_key(|t| matches!(t, Type::Null));
        Type::Union(all)
    }
}

/// The expression whose value a callback body hands back.
fn result_expr(body: &Expr) -> &Expr {
    match body {
        Expr::Block(_, tail, ..) => result_expr(tail),
        Expr::Return(Some(value), _) => result_expr(value),
        other => other,
    }
}
