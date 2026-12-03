//! Drift check for `lin_check::classify` (simplification stage 1).
//!
//! Before stage 1 the question "what kind of runtime value is this type?" was answered by about a
//! dozen hand-written predicates in `lin-ir` and `lin-codegen`. They now all call
//! `lin_check::classify::classify`. This module keeps a FROZEN copy of the pre-stage-1 bodies and
//! compares them with the live (classify-based) predicates over every type that reaches the lowered
//! IR of a real program (temp types, parameter types, return types). The registries behind
//! `sealed_fields` / `sum_type_eligible` are thread-local and only populated while a program is
//! being checked, so the comparison must run in-process right after lowering: `lin-compile` calls
//! [`check_module`] when `LIN_CLASSIFY_DRIFT=1`.
//!
//! The frozen copies are test scaffolding. Delete this module (and the env hook) once the
//! corpus gates have served their purpose, i.e. when stage 5 removes the predicates altogether.

use crate::ir::{LinModule, is_concrete_rc_ty};
use lin_check::types::Type;
use std::collections::BTreeSet;

// ---- frozen pre-stage-1 definitions (verbatim bodies) ------------------------------------------

fn legacy_is_nullable_sealed_record(ty: &Type) -> bool {
    Type::nullable_sealed_record(ty).is_some()
}
fn legacy_is_nullable_sum(ty: &Type) -> bool {
    Type::nullable_sum(ty).is_some()
}

/// `lower::coerce::is_union_ty` and `ownership_verify::is_union_owning_ty`.
fn legacy_is_union_ty(ty: &Type) -> bool {
    if legacy_is_nullable_sealed_record(ty) || legacy_is_nullable_sum(ty) {
        return false;
    }
    matches!(ty, Type::Union(_) | Type::TypeVar(_) | Type::Named(_) | Type::Shared(_) | Type::Stream(_) | Type::Promise(_) | Type::Opaque(_))
}

/// `Codegen::is_union_type`.
fn legacy_is_union_type_codegen(ty: &Type) -> bool {
    if Type::nullable_sum(ty).is_some() {
        return false;
    }
    matches!(ty, Type::Union(_) | Type::TypeVar(_) | Type::Named(_) | Type::Shared(_) | Type::Stream(_) | Type::Promise(_) | Type::Opaque(_))
}

/// `rc_elide::is_union_clonebox_ty`.
fn legacy_is_union_clonebox_ty(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Union(_) | Type::TypeVar(_) | Type::Named(_)
            | Type::Shared(_) | Type::Stream(_) | Type::Promise(_)
            | Type::Opaque(_)
    )
}

/// `ir::is_concrete_rc_ty`.
fn legacy_is_concrete_rc_ty(ty: &Type) -> bool {
    if legacy_is_nullable_sealed_record(ty) || legacy_is_nullable_sum(ty) {
        return true;
    }
    legacy_is_rc_type(ty)
}

/// `lower::rc::is_rc_type`.
fn legacy_is_rc_type(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Str
            | Type::StrLit(_)
            | Type::Array(_)
            | Type::FixedArray(_)
            | Type::Object { .. }
            | Type::Map { .. }
            | Type::Iterator(_)
            | Type::Function { .. }
    )
}

/// `Codegen::ty_is_concrete_rc`.
fn legacy_ty_is_concrete_rc_codegen(ty: &Type) -> bool {
    if Type::nullable_sum(ty).is_some() {
        return true;
    }
    legacy_is_rc_type(ty)
}

/// `lower::rc::needs_owning`.
fn legacy_needs_owning(ty: &Type) -> bool {
    legacy_is_rc_type(ty) || legacy_is_union_ty(ty) || legacy_is_nullable_sealed_record(ty) || legacy_is_nullable_sum(ty)
}

/// `repr::is_named_nullable_union`.
fn legacy_is_named_nullable_union(ty: &Type) -> bool {
    let Type::Union(members) = ty else { return false };
    if Type::sum_type_eligible(ty) {
        return false;
    }
    let mut has_named = false;
    for m in members {
        match m {
            Type::Null => {}
            Type::Named(n) => {
                if Type::is_sum_alias_name(n) {
                    return false;
                }
                has_named = true;
            }
            _ => return false,
        }
    }
    has_named
}

/// `lower::rc::is_packed_child_ty`.
fn legacy_is_packed_child_ty(ty: &Type) -> bool {
    Type::sum_type_eligible(ty)
        || legacy_is_nullable_sum(ty)
        || legacy_is_nullable_sealed_record(ty)
        || legacy_is_named_nullable_union(ty)
        || Type::sealed_fields(ty).is_some()
}

/// `lower::coerce::is_heap_ty`.
fn legacy_is_heap_ty(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Str | Type::StrLit(_) | Type::Array(_) | Type::FixedArray(_) | Type::Object { .. } | Type::Iterator(_)
    )
}

/// `ownership_verify::needs_owning_conv`.
fn legacy_needs_owning_conv(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Str
            | Type::StrLit(_)
            | Type::Array(_)
            | Type::FixedArray(_)
            | Type::Object { .. }
            | Type::Map { .. }
            | Type::Iterator(_)
            | Type::Function { .. }
            | Type::Union(_)
    ) || matches!(ty, Type::TypeVar(_))
}

// ---- comparison --------------------------------------------------------------------------------

/// All the (name, legacy answer, live answer) triples for one type.
pub fn compare_type(ty: &Type) -> Vec<(&'static str, bool, bool)> {
    use lin_check::classify::classify;
    let c = classify(ty);
    vec![
        ("is_union_ty / is_union_owning_ty", legacy_is_union_ty(ty), crate::lower::is_union_ty(ty)),
        ("Codegen::is_union_type", legacy_is_union_type_codegen(ty), c.is_boxed_union_codegen()),
        ("is_union_clonebox_ty", legacy_is_union_clonebox_ty(ty), c.is_union_shaped()),
        ("ir::is_concrete_rc_ty", legacy_is_concrete_rc_ty(ty), is_concrete_rc_ty(ty)),
        ("lower::is_rc_type", legacy_is_rc_type(ty), c.is_plain_rc()),
        ("Codegen::ty_is_concrete_rc", legacy_ty_is_concrete_rc_codegen(ty), c.is_concrete_rc_codegen()),
        ("needs_owning", legacy_needs_owning(ty), c.needs_owning()),
        ("is_packed_child_ty", legacy_is_packed_child_ty(ty), c.is_packed_child()),
        ("is_named_nullable_union", legacy_is_named_nullable_union(ty), lin_check::classify::is_named_nullable_union(ty)),
        ("is_heap_ty", legacy_is_heap_ty(ty), c.is_shell_boxed_heap()),
        ("needs_owning_conv", legacy_needs_owning_conv(ty), c.needs_owning_conv()),
    ]
}

/// Compare every type that appears in `module`. Returns one line per disagreement (deduplicated by
/// rendered type), empty when classify reproduces every legacy predicate. Also returns the number of
/// distinct types examined through the second tuple field.
pub fn check_module(module: &LinModule) -> (Vec<String>, usize) {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut out = Vec::new();
    let mut visit = |ty: &Type| {
        let key = format!("{ty:?}");
        if !seen.insert(key) {
            return;
        }
        for (name, legacy, live) in compare_type(ty) {
            if legacy != live {
                out.push(format!("{name}: legacy={legacy} classify={live} for type {ty}"));
            }
        }
    };
    for f in &module.functions {
        for (_, t) in &f.params {
            visit(t);
        }
        visit(&f.ret_ty);
        for t in f.temp_types.values() {
            visit(t);
        }
    }
    let n = seen.len();
    (out, n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;

    fn obj(fields: &[(&str, Type)], sealed: bool) -> Type {
        let m: IndexMap<String, Type> = fields.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        if sealed { Type::sealed_object(m) } else { Type::object(m) }
    }

    /// A synthetic corpus covering every `Type` constructor and the special union forms.
    fn corpus() -> Vec<Type> {
        let p = obj(&[("x", Type::Int32), ("name", Type::Str)], true);
        let open = obj(&[("x", Type::Int32)], false);
        let mut v = vec![
            Type::Null, Type::Bool, Type::Int8, Type::Int16, Type::Int32, Type::Int64, Type::UInt8,
            Type::UInt16, Type::UInt32, Type::UInt64, Type::Float32, Type::Float64, Type::Str,
            Type::StrLit("a".into()), Type::IntLit(3), Type::Never, Type::TypeVar(1), Type::TypeVar(u32::MAX),
            Type::Named("T".into()), Type::Opaque("TarEntry".into()),
            Type::Array(Box::new(Type::Int32)), Type::Array(Box::new(p.clone())), Type::FixedArray(vec![Type::Int32, Type::Str]),
            Type::Iterator(Box::new(Type::Int32)), Type::Shared(Box::new(Type::Int32)),
            Type::Stream(Box::new(Type::Str)), Type::Promise(Box::new(Type::Int32)),
            p.clone(), open.clone(),
            Type::Union(vec![Type::Int32, Type::Null]), Type::Union(vec![Type::Str, Type::Int32]),
            Type::Union(vec![Type::IntLit(1), Type::IntLit(2)]),
            Type::Union(vec![p.clone(), Type::Null]), Type::Union(vec![open.clone(), Type::Null]),
            Type::Union(vec![Type::Named("T".into()), Type::Null]),
            Type::Union(vec![p.clone(), Type::Str]),
        ];
        // an eligible sum and its nullable form
        let num = obj(&[("k", Type::StrLit("num".into())), ("v", Type::Int32)], true);
        let neg = obj(&[("k", Type::StrLit("neg".into())), ("v", Type::Int32)], true);
        let sum = Type::Union(vec![num.clone(), neg.clone()]);
        v.push(sum.clone());
        v.push(Type::Union(vec![num, neg, Type::Null]));
        v
    }

    #[test]
    fn classify_matches_legacy_predicates_on_synthetic_corpus() {
        let mut bad = Vec::new();
        for ty in corpus() {
            for (name, legacy, live) in compare_type(&ty) {
                if legacy != live {
                    bad.push(format!("{name}: legacy={legacy} classify={live} for {ty}"));
                }
            }
        }
        assert!(bad.is_empty(), "drift:\n{}", bad.join("\n"));
    }
}
