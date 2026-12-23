//! What an `is` test can prove at run time. The test reads tags and data, so it can tell that
//! a value is a function but not its signature, and nothing about what an iterator or handle yields.
//! Such a part of the tested type must already follow from the type of the value being tested.

use lin_common::Span;

use super::Checker;
use crate::types::Type;
use lin_common::Diagnostic;

struct Proof<'a> {
    checker: &'a Checker,
    seen: Vec<(String, String)>,
}

/// Where the walk is in the tested type.
#[derive(Clone, Copy)]
struct At {
    /// Inside a record, list or map, where no tag test of the whole value applies.
    nested: bool,
    /// The scrutinee type is one member of a union, so the test chooses between declared types.
    member: bool,
}

/// Whether the runtime tag cannot tell `a` from `b`.
fn same_handle_kind(a: &Type, b: &Type) -> bool {
    match (a, b) {
        (Type::Opaque(x, _), Type::Opaque(y, _)) => x == y,
        _ => std::mem::discriminant(a) == std::mem::discriminant(b),
    }
}

impl Proof<'_> {
    fn resolve(&self, ty: &Type) -> Type {
        let mut ty = ty.clone();
        for _ in 0..16 {
            match &ty {
                Type::Named(n) => match self.checker.env.lookup_type(n) {
                    Some(decl) => ty = decl.body.clone(),
                    None => break,
                },
                _ => break,
            }
        }
        ty
    }

    fn fits(&self, source: &Type, target: &Type) -> bool {
        crate::compat::is_compatible_env(source, target, Some(&self.checker.env), false, &mut 0)
    }

    /// Whether `ty` holds anything the run-time test cannot read.
    fn has_opaque_part(&self, ty: &Type, seen: &mut Vec<String>) -> bool {
        match ty {
            Type::Function { opaque, .. } => !opaque,
            Type::Iterator(e) | Type::Stream(e) | Type::Promise(e) | Type::Shared(e) => !e.is_any_val(),
            Type::Opaque(_, args) => args.iter().any(|a| !a.is_any_val()),
            Type::Array(e) => self.has_opaque_part(e, seen),
            Type::FixedArray(es) | Type::Union(es) => es.iter().any(|e| self.has_opaque_part(e, seen)),
            Type::Object { fields, .. } => fields.values().any(|f| self.has_opaque_part(f, seen)),
            Type::Map { value, .. } => self.has_opaque_part(value, seen),
            Type::Named(n) => {
                if seen.contains(n) {
                    return false;
                }
                seen.push(n.clone());
                match self.checker.env.lookup_type(n) {
                    Some(decl) => self.has_opaque_part(&decl.body, seen),
                    None => false,
                }
            }
            _ => false,
        }
    }

    /// The first part of `ty` the run-time test cannot read, as written.
    fn opaque_part(&self, ty: &Type, seen: &mut Vec<String>) -> Option<Type> {
        match ty {
            Type::Function { .. } | Type::Iterator(_) | Type::Stream(_) | Type::Promise(_) | Type::Shared(_) | Type::Opaque(..) => {
                self.has_opaque_part(ty, &mut Vec::new()).then(|| ty.clone())
            }
            Type::Array(e) => self.opaque_part(e, seen),
            Type::FixedArray(es) | Type::Union(es) => es.iter().find_map(|e| self.opaque_part(e, seen)),
            Type::Object { fields, .. } => fields.values().find_map(|f| self.opaque_part(f, seen)),
            Type::Map { value, .. } => self.opaque_part(value, seen),
            Type::Named(n) => {
                if seen.contains(n) {
                    return None;
                }
                seen.push(n.clone());
                let body = self.checker.env.lookup_type(n)?.body.clone();
                self.opaque_part(&body, seen)
            }
            _ => None,
        }
    }

    /// The part of `target` that a test of a `source` value would accept without having checked it.
    fn unproven(&mut self, source: &Type, target: &Type, at: At) -> Option<Type> {
        if source == target || !self.has_opaque_part(target, &mut Vec::new()) {
            return None;
        }
        let key = (source.to_string(), target.to_string());
        if self.seen.contains(&key) {
            return None;
        }
        self.seen.push(key);
        let result = self.unproven_step(source, target, at);
        self.seen.pop();
        result
    }

    fn unproven_step(&mut self, source: &Type, target: &Type, at: At) -> Option<Type> {
        let s = self.resolve(source);
        let t = self.resolve(target);
        if let Type::Union(members) = &s {
            let at = At { member: true, ..at };
            return members.iter().find_map(|m| self.unproven(m, target, at));
        }
        if matches!(s, Type::TypeVar(_)) {
            return self.opaque_part(&t, &mut Vec::new());
        }
        if s == Type::Never {
            return None;
        }
        if let Type::Union(members) = &t {
            if members.iter().any(|m| self.resolve(m) == s) {
                return None;
            }
            return members.iter().find_map(|m| self.unproven(&s, m, at));
        }
        let inside = At { nested: true, ..at };
        match (&s, &t) {
            (Type::Function { .. }, Type::Function { .. }) => {
                (!self.fits(&s, &t)).then(|| t.clone())
            }
            (_, Type::Function { .. }) => None,
            (_, Type::Iterator(_) | Type::Stream(_) | Type::Promise(_) | Type::Shared(_) | Type::Opaque(..)) => {
                if self.fits(&s, &t) {
                    None
                } else if !at.nested && !same_handle_kind(&s, &t) {
                    None
                } else {
                    Some(t.clone())
                }
            }
            (Type::Object { fields: sf, .. }, Type::Object { fields: tf, .. }) => {
                if tf.iter().any(|(k, want)| sf.get(k).is_some_and(|have| self.excludes(have, want))) {
                    return None;
                }
                for (k, want) in tf.iter() {
                    let found = match sf.get(k) {
                        Some(have) => self.unproven(have, want, inside),
                        // A record may carry more fields than its type names.
                        None if !at.member && self.has_opaque_part(want, &mut Vec::new()) => Some(want.clone()),
                        None => None,
                    };
                    if found.is_some() {
                        return found;
                    }
                }
                None
            }
            (Type::Map { value, .. }, Type::Object { fields: tf, .. }) => {
                tf.values().find_map(|want| self.unproven(value, want, inside))
            }
            (Type::Object { fields: sf, .. }, Type::Map { value, .. }) => {
                if !at.member {
                    return Some(t.clone());
                }
                sf.values().find_map(|have| self.unproven(have, value, inside))
            }
            (Type::Map { value: have, .. }, Type::Map { value: want, .. }) => self.unproven(have, want, inside),
            (Type::Array(have), Type::Array(want)) => self.unproven(have, want, inside),
            (Type::FixedArray(have), Type::Array(want)) => have.iter().find_map(|h| self.unproven(h, want, inside)),
            (Type::Array(have), Type::FixedArray(want)) => want.iter().find_map(|w| self.unproven(have, w, inside)),
            (Type::FixedArray(have), Type::FixedArray(want)) if have.len() == want.len() => {
                have.iter().zip(want).find_map(|(h, w)| self.unproven(h, w, inside))
            }
            _ => None,
        }
    }

    /// Whether no value of type `have` can pass a test for `want`, judged by kind and literal value.
    fn excludes(&self, have: &Type, want: &Type) -> bool {
        let kind = |t: &Type| match t {
            Type::Null => Some(0),
            Type::Bool => Some(1),
            Type::Str | Type::StrLit(_) => Some(2),
            Type::IntLit(_) => Some(3),
            t if t.is_flat_scalar() => Some(3),
            Type::Array(_) | Type::FixedArray(_) => Some(4),
            Type::Object { .. } | Type::Map { .. } => Some(5),
            Type::Function { .. } => Some(6),
            _ => None,
        };
        match (self.resolve(have), self.resolve(want)) {
            (Type::Union(hs), want) => hs.iter().all(|h| self.excludes(h, &want)),
            (have, Type::Union(ws)) => ws.iter().all(|w| self.excludes(&have, w)),
            (Type::StrLit(a), Type::StrLit(b)) => a != b,
            (Type::IntLit(a), Type::IntLit(b)) => a != b,
            (have, want) => matches!((kind(&have), kind(&want)), (Some(a), Some(b)) if a != b),
        }
    }
}

impl Checker {
    /// Refuses an `is` test of a `scrutinee` value against `target` when passing it would
    /// claim a function signature (or a handle's element type) that nothing has checked.
    pub(crate) fn require_provable_test(&self, scrutinee: &Type, target: &Type, name: &str, span: Span) -> Result<(), Diagnostic> {
        let mut proof = Proof { checker: self, seen: Vec::new() };
        let Some(part) = proof.unproven(scrutinee, target, At { nested: false, member: false }) else {
            return Ok(());
        };
        let what = match part {
            Type::Function { .. } => format!("the signature of a function (`{part}`)"),
            _ => format!("what a `{part}` holds"),
        };
        let scrutinee = match scrutinee {
            Type::TypeVar(id) if *id != u32::MAX => {
                crate::compat::rigid_type_param_name(*id).unwrap_or_else(|| "AnyVal".to_string())
            }
            other => other.to_string(),
        };
        Err(Diagnostic::error(
            span,
            format!("`{name}` cannot be tested on a value of type `{scrutinee}`: a run-time test cannot check {what}"),
        )
        .with_help(
            "keep the value's declared type instead of testing for it, or give each member of the union a different literal field (such as \"type\") and test for that".to_string(),
        ))
    }
}
