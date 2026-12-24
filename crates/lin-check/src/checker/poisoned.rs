//! A declaration that fails still binds its names, so their uses report nothing further. A name
//! with an annotation takes the annotated type. One without is "poisoned": it is `AnyVal`, and an
//! error at code that uses it is a consequence of the first and is dropped.

use lin_common::{Diagnostic, Severity, Span};
use lin_parse::ast::{Expr, Pattern, Stmt, TypeExpr};

use super::Checker;
use crate::resolve::resolve_type_spanned;
use crate::types::Type;

impl Checker {
    /// Bind what `stmt`, which failed to check, would have declared.
    pub(crate) fn bind_failed_declaration(&mut self, stmt: &Stmt) {
        self.open_unknown_types_of_function(stmt);
        let (names, type_ann, mutable) = match stmt {
            Stmt::Val { pattern, type_ann, .. } => {
                let mut names = Vec::new();
                pattern_names(pattern, &mut names);
                // A destructuring's annotation is the type of the whole value, not of any one name.
                let type_ann = type_ann.as_ref().filter(|_| matches!(pattern, Pattern::Ident(..)));
                (names, type_ann, false)
            }
            Stmt::Var { name, name_span, type_ann, .. } => {
                (vec![(name.clone(), *name_span)], type_ann.as_ref(), true)
            }
            Stmt::TypeDecl { name, params, .. } => {
                let id = Type::decl_id(name, &self.module_tag);
                self.env.define_type_with_id(name.clone(), id, params.clone(), Type::TypeVar(u32::MAX));
                self.failed_types.insert(name.clone());
                return;
            }
            _ => return,
        };
        let annotated = type_ann
            .filter(|t| !self.mentions_failed_type(t))
            .and_then(|t| resolve_type_spanned(t, &self.env).ok());
        for (name, span) in names {
            // A function is already bound by its forward declaration.
            if self.env.lookup(&name).is_some() {
                continue;
            }
            let ty = annotated.clone().unwrap_or(Type::TypeVar(u32::MAX));
            let slot = self.env.define_at(name, ty, mutable, Some(span));
            if annotated.is_none() {
                self.poisoned_slots.insert(slot);
            }
        }
    }

    /// A function whose signature names an unknown type is already bound, with whatever its
    /// forward declaration made of that type. It takes `AnyVal` there instead.
    fn open_unknown_types_of_function(&mut self, stmt: &Stmt) {
        let Stmt::Val { pattern: Pattern::Ident(name, _), value, .. } = stmt else { return };
        let Expr::Function { type_params, params, return_type, .. } = value else { return };
        let unknown = |t: &Option<TypeExpr>| t.as_ref().is_some_and(|t| resolve_type_spanned(t, &self.env).is_err());
        if !type_params.is_empty() || !(unknown(return_type) || params.iter().any(|p| unknown(&p.type_ann))) {
            return;
        }
        let Some(info) = self.env.lookup(name) else { return };
        let (slot, mut ty) = (info.slot, info.ty.clone());
        if let Type::Function { params: param_types, ret, .. } = &mut ty {
            for (param_type, param) in param_types.iter_mut().zip(params) {
                if unknown(&param.type_ann) {
                    *param_type = Type::TypeVar(u32::MAX);
                }
            }
            if unknown(return_type) {
                **ret = Type::TypeVar(u32::MAX);
            }
        }
        self.env.update_type(name, ty);
        self.poisoned_slots.insert(slot);
    }

    /// Poison what `stmt`, which checked, declares from a poisoned value or a failed type.
    pub(crate) fn inherit_poison(&mut self, stmt: &Stmt, used_poison: bool) {
        let (pattern_names_of, type_ann) = match stmt {
            Stmt::Val { pattern, type_ann, .. } => {
                let mut names = Vec::new();
                pattern_names(pattern, &mut names);
                (names, type_ann)
            }
            Stmt::Var { name, name_span, type_ann, .. } => (vec![(name.clone(), *name_span)], type_ann),
            _ => return,
        };
        let poisoned = match type_ann {
            Some(t) => self.mentions_failed_type(t),
            None => used_poison,
        };
        if poisoned {
            let slots: Vec<usize> =
                pattern_names_of.iter().filter_map(|(n, _)| self.env.lookup(n).map(|info| info.slot)).collect();
            self.poisoned_slots.extend(slots);
        }
    }

    pub(crate) fn note_poisoned_param(&mut self, slot: usize, type_ann: Option<&TypeExpr>) {
        if type_ann.is_some_and(|t| self.mentions_failed_type(t)) {
            self.poisoned_slots.insert(slot);
        }
    }

    pub(crate) fn note_use(&mut self, slot: usize, span: Span) {
        if self.poisoned_slots.contains(&slot) {
            self.poisoned_uses.push(span);
        }
    }

    /// Drop the errors that follow from an earlier one. One error always remains.
    pub(crate) fn drop_follow_on_errors(&mut self) {
        if self.poisoned_uses.is_empty() {
            return;
        }
        let uses = &self.poisoned_uses;
        let follows = |d: &Diagnostic| {
            d.severity == Severity::Error
                && uses.iter().any(|u| {
                    u.file_id == d.span.file_id && d.span.start <= u.start && u.end <= d.span.end
                })
        };
        if self.diagnostics.iter().any(|d| d.severity == Severity::Error && !follows(d)) {
            self.diagnostics.retain(|d| !follows(d));
        }
    }

    fn mentions_failed_type(&self, ty: &TypeExpr) -> bool {
        !self.failed_types.is_empty() && mentions(ty, &|name| self.failed_types.contains(name))
    }
}

pub(super) fn mentions(ty: &TypeExpr, is: &dyn Fn(&str) -> bool) -> bool {
    let any = |types: &[TypeExpr]| types.iter().any(|t| mentions(t, is));
    match ty {
        TypeExpr::Named(name, _) => is(name),
        TypeExpr::Generic(name, args, _) => is(name) || any(args),
        TypeExpr::Array(t, _) | TypeExpr::KeyOf(t, _) => mentions(t, is),
        TypeExpr::FixedArray(ts, _)
        | TypeExpr::Union(ts, _)
        | TypeExpr::Intersection(ts, _)
        | TypeExpr::TaggedUnion(ts, _) => any(ts),
        TypeExpr::Function(params, ret, _) => any(params) || mentions(ret, is),
        TypeExpr::Object(fields, _) => fields.iter().any(|(_, t)| mentions(t, is)),
        TypeExpr::IndexSig(k, v, _) | TypeExpr::Index(k, v, _) => mentions(k, is) || mentions(v, is),
        TypeExpr::StringLit(..) | TypeExpr::IntLit(..) => false,
    }
}

fn pattern_names(pattern: &Pattern, out: &mut Vec<(String, Span)>) {
    match pattern {
        Pattern::Ident(name, span) => out.push((name.clone(), *span)),
        Pattern::Object(fields, rest, span) => {
            for field in fields {
                pattern_names(&field.pattern, out);
            }
            out.extend(rest.iter().map(|name| (name.clone(), *span)));
        }
        Pattern::Array(elements, rest, span) => {
            for element in elements {
                pattern_names(element, out);
            }
            out.extend(rest.iter().map(|name| (name.clone(), *span)));
        }
        _ => {}
    }
}
