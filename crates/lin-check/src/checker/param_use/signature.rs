//! How a callee treats an argument, read from its signature.

use super::super::expr::type_mentions_generic_tv;
use crate::types::Type;
use lin_parse::ast::TypeExpr;
use std::collections::HashSet;

/// What a callee does with the argument at one position.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Accepts {
    No,
    Yes,
    /// The result is, or holds, the argument's elements.
    YesAndReturnsIt,
    YesAndReturnsAnElement,
}

/// The type parameters a parameter annotation holds as data (not inside a function type).
pub(super) fn ast_data_names(t: &TypeExpr, type_params: &[String], out: &mut HashSet<String>) {
    match t {
        TypeExpr::Named(n, _) if type_params.contains(n) => {
            out.insert(n.clone());
        }
        TypeExpr::Generic(_, args, _) => args.iter().for_each(|a| ast_data_names(a, type_params, out)),
        TypeExpr::Array(i, _) => ast_data_names(i, type_params, out),
        TypeExpr::FixedArray(v, _) | TypeExpr::Union(v, _) | TypeExpr::Intersection(v, _) | TypeExpr::TaggedUnion(v, _) => {
            v.iter().for_each(|a| ast_data_names(a, type_params, out))
        }
        TypeExpr::Object(f, _) => f.iter().for_each(|(_, a)| ast_data_names(a, type_params, out)),
        TypeExpr::IndexSig(k, v, _) => {
            ast_data_names(k, type_params, out);
            ast_data_names(v, type_params, out);
        }
        _ => {}
    }
}

/// The quantified type parameters a parameter type holds as data (not inside a function type).
pub(super) fn data_tvs(t: &Type, out: &mut HashSet<u32>) {
    match t {
        Type::TypeVar(id) if *id != u32::MAX => {
            out.insert(*id);
        }
        Type::Array(i) | Type::Iterator(i) | Type::Shared(i) | Type::Stream(i) | Type::Promise(i) => data_tvs(i, out),
        Type::Map { key, value, .. } => {
            data_tvs(key, out);
            data_tvs(value, out);
        }
        Type::FixedArray(v) | Type::Union(v) | Type::Opaque(_, v) => v.iter().for_each(|a| data_tvs(a, out)),
        Type::Object { fields, .. } => fields.values().for_each(|a| data_tvs(a, out)),
        _ => {}
    }
}

pub(super) fn mentions_any_tv(t: &Type, ids: &HashSet<u32>) -> bool {
    match t {
        Type::TypeVar(id) => ids.contains(id),
        Type::Array(i) | Type::Iterator(i) | Type::Shared(i) | Type::Stream(i) | Type::Promise(i) => mentions_any_tv(i, ids),
        Type::Map { key, value, .. } => mentions_any_tv(key, ids) || mentions_any_tv(value, ids),
        Type::FixedArray(v) | Type::Union(v) | Type::Opaque(_, v) => v.iter().any(|a| mentions_any_tv(a, ids)),
        Type::Object { fields, .. } => fields.values().any(|a| mentions_any_tv(a, ids)),
        Type::Function { params, ret, .. } => params.iter().any(|a| mentions_any_tv(a, ids)) || mentions_any_tv(ret, ids),
        _ => false,
    }
}

/// How a function of type `sig` treats the argument at `pos`, given which arguments are the
/// parameter's own values. `library` marks a standard-library function, whose concrete parameters
/// are judged by `container_safety` from its listed effects.
pub(super) fn signature_accepts(sig: &Type, pos: usize, own: &[bool], library: bool) -> Accepts {
    let Type::Function { params, ret, .. } = sig else { return Accepts::No };
    let Some(p) = params.get(pos) else { return Accepts::No };
    let mut mine = HashSet::new();
    data_tvs(p, &mut mine);
    if mine.is_empty() {
        return if library { Accepts::Yes } else { Accepts::No };
    }
    let hidden = crate::compat::hidden_leaf_id(p).is_some();
    if !hidden {
        for (k, other) in params.iter().enumerate() {
            if k == pos || own.get(k).copied().unwrap_or(k >= own.len()) {
                continue;
            }
            let mut theirs = HashSet::new();
            data_tvs(other, &mut theirs);
            if !theirs.is_disjoint(&mine) {
                return Accepts::No;
            }
        }
    }
    match &**ret {
        Type::TypeVar(id) if mine.contains(id) && !matches!(p, Type::TypeVar(_)) => Accepts::YesAndReturnsAnElement,
        Type::Union(ms) if !matches!(p, Type::TypeVar(_)) && ms.iter().all(|m| matches!(m, Type::Null) || matches!(m, Type::TypeVar(id) if mine.contains(id))) => {
            Accepts::YesAndReturnsAnElement
        }
        r if mentions_any_tv(r, &mine) => Accepts::YesAndReturnsIt,
        // A callback handed the elements can hand them back (`xs.map(x => x)`).
        r if type_mentions_generic_tv(r) && params.iter().any(|q| matches!(q, Type::Function { .. }) && mentions_any_tv(q, &mine)) => Accepts::YesAndReturnsIt,
        // An unannotated result is an inference variable until the body is checked.
        Type::TypeVar(id) if *id != u32::MAX && !hidden => Accepts::Yes,
        Type::TypeVar(id) if *id != u32::MAX => Accepts::YesAndReturnsIt,
        _ => Accepts::Yes,
    }
}
