//! A record held as a map (one that reaches itself through a union) is passed about as a pointer. Where
//! it goes into a record type with other field types it is copied, as a packed record is, so that a
//! write through the new name cannot put another kind of value under the old one.

use std::collections::HashMap;

use indexmap::IndexMap;
use lin_check::types::Type;

use crate::anon_safety::{flat_members, same_shape, same_shape_erased, unfolded};

/// What the copy does with one field. A field it does not name is shared.
#[derive(Debug, Clone, PartialEq)]
pub enum CopyField {
    /// Nothing of the value is shared.
    Deep,
    /// A record, copied by the node at this index.
    Record(usize),
    /// A sum node, copied into the layout of the sum `to`.
    Sum { to: Type },
    /// A packed record, rebuilt in the layout of another record type.
    Packed { from: Type, to: Type },
}

/// The fields a copied record does not share, by node; the first node is the value copied.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CopyGraph(pub Vec<Vec<(String, CopyField)>>);

/// How to copy a `from` going into a `to`, or `None` when it stays the same record.
pub fn map_record_copy(from: &Type, to: &Type) -> Option<CopyGraph> {
    // A sum-typed value is a node, not a map.
    // What an untyped or unresolved value holds is not known here.
    // Where every `to` is a `from`, nothing written through the new name can be wrong for the old.
    if from == to || from.contains_type_var() || Type::sum_type_or_null(from) || Type::sum_type_or_null(&unfolded(from)) || within(to, from) {
        return None;
    }
    if let (Type::Array(from), Type::Array(to)) = (from, to) {
        return map_record_copy(from, to);
    }
    if let (Type::FixedArray(from), Type::FixedArray(to)) = (from, to) {
        // The list copy makes every record it holds by one node.
        let mut copies = from.iter().zip(to).filter_map(|(f, t)| map_record_copy(f, t));
        let first = copies.next()?;
        return copies.all(|c| c == first).then_some(first);
    }
    let mut graph = CopyGraph::default();
    node(from, to, false, &mut graph, &mut HashMap::new())?;
    Some(merged(graph))
}

/// Whether both are sum nodes and `to` lays its nodes out differently, so a `from` enters it as a
/// node of its own.
pub fn sum_relayout(from: &Type, to: &Type) -> bool {
    let (from, to) = (Type::sum_canon(from), Type::sum_canon(to));
    Type::sum_type_or_null(&from) && Type::sum_type_or_null(&to) && !Type::same_sum_tags(&from, &to)
}

/// Whether a sum node going into `to`, a union not held as a node, has to be made a record of its
/// own: a record `to` can be takes writes in a field that the node's record of the same keys cannot.
pub fn sum_widens(from: &Type, to: &Type) -> bool {
    let from = Type::sum_canon(from);
    if !Type::sum_type_or_null(&from) || Type::sum_type_or_null(&Type::sum_canon(to)) {
        return false;
    }
    let records = |t: &Type| match unfolded(t) {
        Type::Union(members) => flat_members(&members)
            .iter()
            .filter_map(|m| match unfolded(m) {
                Type::Object { fields, .. } => Some(fields),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let targets = records(to);
    records(&from).iter().any(|s| {
        targets.iter().any(|t| {
            s.len() == t.len()
                && t.keys().all(|k| s.contains_key(k))
                && literal_fields_agree(s, t)
                && t.iter().any(|(k, field)| !within(field, &s[k]))
        })
    })
}

/// Whether a tuple of `from` has to be made again to be a `to`: it holds records that `to` lays out
/// differently, which would otherwise be copied afresh by every read.
pub fn tuple_relayout(from: &Type, to: &Type) -> bool {
    let (Type::FixedArray(from), Type::FixedArray(to)) = (from, to) else { return false };
    from.len() == to.len() && from.iter().zip(to).any(|(from, to)| tuple_element_relayout(from, to))
}

pub fn tuple_element_relayout(from: &Type, to: &Type) -> bool {
    fn present(t: &Type) -> &Type {
        match t {
            Type::Union(arms) if arms.len() == 2 && arms.contains(&Type::Null) => {
                arms.iter().find(|a| **a != Type::Null).unwrap_or(t)
            }
            _ => t,
        }
    }
    let (from, to) = (present(from), present(to));
    match (Type::sealed_fields(from), Type::sealed_fields(to)) {
        // A literal type is held as its base type, so fields differing only by one are read in place.
        (Some(held), Some(read)) => {
            let in_place = held.len() == read.len()
                && held.iter().all(|(k, t)| read.get(k).is_some_and(|u| crate::lower::stored(t).layout_eq(&crate::lower::stored(u))));
            !in_place && crate::anon_safety::conversion_copies(from, to)
        }
        _ => tuple_relayout(from, to),
    }
}

/// The element sum of `to`, when a list of `from`'s elements has to be made again to be a `to`.
pub fn sum_list_relayout<'a>(from: &Type, to: &'a Type) -> Option<&'a Type> {
    match (from, to) {
        (Type::Array(from), Type::Array(to)) if sum_relayout(from, to) && !within(to, from) => Some(to),
        _ => None,
    }
}

/// Whether `from` is a union of the records of `to` and of others, as `a ?? b` of two sums is, so
/// that a node taken out of it into `to` may be of the other layout.
pub fn merges_sums(from: &Type, to: &Type) -> bool {
    let records = |t: &Type| match unfolded(t) {
        Type::Union(members) => {
            let members = flat_members(&members);
            let others = members.iter().filter(|m| !matches!(m, Type::Null)).map(unfolded);
            others.map(|m| matches!(m, Type::Object { .. }).then_some(1)).sum::<Option<usize>>()
        }
        _ => None,
    };
    Type::sum_type_or_null(to)
        && !Type::sum_type_or_null(from)
        && !from.contains_type_var()
        && records(from).zip(records(to)).is_some_and(|(from, to)| from > to)
}

/// What a function value taken at another function type copies on the way through a call.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionCopy {
    /// Per argument of the type it is taken at, the copy the function is handed.
    pub params: Vec<Option<ValueCopy>>,
    /// The copy the caller is handed.
    pub ret: Option<ValueCopy>,
}

/// How one value passed through a function is copied.
#[derive(Debug, Clone, PartialEq)]
pub enum ValueCopy {
    Records(CopyGraph),
    /// A sum node, made again in the layout of this sum.
    Sum(Type),
}

/// The copies a `from` function value makes when it is called as a `to`, or `None` where it is the
/// same value. A function's arguments are not traced, so each one typed differently is copied.
pub fn function_copy(from: &Type, to: &Type) -> Option<FunctionCopy> {
    let (
        Type::Function { params: have, ret: made, opaque: false, .. },
        Type::Function { params: given, ret: wanted, opaque: false, .. },
    ) = (from, to)
    else {
        return None;
    };
    let record = |from: &Type, to: &Type| match from {
        Type::Array(_) | Type::FixedArray(_) => None,
        _ if sum_relayout(from, to) => Some(ValueCopy::Sum(to.clone())),
        _ => map_record_copy(from, to).map(ValueCopy::Records),
    };
    let params: Vec<Option<ValueCopy>> = given.iter().enumerate().map(|(i, g)| have.get(i).and_then(|h| record(g, h))).collect();
    let ret = record(made, wanted);
    (ret.is_some() || params.iter().any(Option::is_some)).then_some(FunctionCopy { params, ret })
}

/// `graph` with the nodes that copy alike made one. A record reached by two spellings of its type has
/// a node for each, and the copy tells the records it has already made by their node.
fn merged(graph: CopyGraph) -> CopyGraph {
    let mut class = vec![0usize; graph.0.len()];
    let representatives = loop {
        let mut representatives: Vec<Vec<(String, CopyField)>> = Vec::new();
        let next: Vec<usize> = graph
            .0
            .iter()
            .map(|fields| {
                let mut seen: Vec<(String, CopyField)> = fields.clone();
                for (_, field) in &mut seen {
                    if let CopyField::Record(child) = field {
                        *child = class[*child];
                    }
                }
                seen.sort_by(|a, b| a.0.cmp(&b.0));
                representatives.iter().position(|r| *r == seen).unwrap_or_else(|| {
                    representatives.push(seen);
                    representatives.len() - 1
                })
            })
            .collect();
        if next == class {
            break representatives;
        }
        class = next;
    };
    CopyGraph(representatives)
}

/// The fields of each record held as a map that a value of type `ty` can be. A sum's variants are
/// nodes, which the conversion into the sum builds, so they are none of these.
fn map_records(ty: &Type) -> Vec<IndexMap<String, Type>> {
    Type::by_map_layout_rules(|| records_held_as_maps(ty))
}

fn records_held_as_maps(ty: &Type) -> Vec<IndexMap<String, Type>> {
    if packed_by_name(ty) {
        return Vec::new();
    }
    let ty = unfolded(ty);
    if is_sum(&ty) {
        return Vec::new();
    }
    match &ty {
        Type::Union(members) => {
            let records = members.iter().filter(|m| !packed_by_name(m) && !is_sum(&unfolded(m)));
            records.flat_map(|m| match unfolded(m) {
                Type::Union(inner) => flat_members(&inner).iter().filter(|m| !packed_by_name(m)).flat_map(|m| map_records_of(&unfolded(m))).collect(),
                other => map_records_of(&other),
            })
            .collect()
        }
        _ => map_records_of(&ty),
    }
}

/// A record type the registry holds a layout for is a packed struct, whatever its body says.
fn packed_by_name(ty: &Type) -> bool {
    matches!(ty, Type::Named(name) if Type::named_record_fields(name).is_some())
}

fn is_sum(ty: &Type) -> bool {
    Type::sum_type_or_null(ty)
}

fn map_records_of(ty: &Type) -> Vec<IndexMap<String, Type>> {
    match ty {
        Type::Object { fields, .. } if !fields.is_empty() && Type::sealed_fields(ty).is_none() => vec![fields.clone().into()],
        _ => Vec::new(),
    }
}

/// The packed record a value of type `ty` can be, when that is the only record it can be.
fn packed_member(ty: &Type) -> Option<Type> {
    let ty = unfolded(ty);
    let members = match &ty {
        Type::Union(members) => flat_members(members),
        other => vec![other.clone()],
    };
    let mut records = members.iter().map(unfolded).filter(|m| matches!(m, Type::Object { .. }));
    let member = records.next().filter(|m| Type::sealed_fields(m).is_some());
    member.filter(|_| records.next().is_none())
}

/// Whether two types hold the same values. Between two declared names (`declared`) the literal types
/// tell them apart; elsewhere one side may have had its literal types erased.
fn same(a: &Type, b: &Type, declared: bool) -> bool {
    if declared || both_named(a, b) { same_shape(a, b) } else { same_shape_erased(a, b) }
}

fn both_named(a: &Type, b: &Type) -> bool {
    matches!(a, Type::Named(_)) && matches!(b, Type::Named(_))
}

/// Whether every value of `part` is a value of `whole`.
fn within(part: &Type, whole: &Type) -> bool {
    fn go(part: &Type, whole: &Type, seen: &mut Vec<(Type, Type)>) -> bool {
        if part == whole || seen.iter().any(|(p, w)| p == part && w == whole) {
            return true;
        }
        seen.push((part.clone(), whole.clone()));
        let held = match (unfolded(part), unfolded(whole)) {
            (Type::Union(parts), _) => parts.iter().all(|p| go(p, whole, seen)),
            (part, Type::Union(members)) => {
                let mut holds = |m: &Type, seen: &mut Vec<(Type, Type)>| {
                    // A pair that fails under one member is not to be taken as agreed under the next.
                    let mark = seen.len();
                    let held = go(&part, m, seen);
                    if !held {
                        seen.truncate(mark);
                    }
                    held
                };
                // A record may be any member of its own keys and tags, which one value of a union
                // of records typed differently is: all of those have to take what is written.
                let members: Vec<Type> = members
                    .iter()
                    .flat_map(|m| match unfolded(m) {
                        Type::Union(inner) => flat_members(&inner).iter().map(unfolded).collect(),
                        other => vec![other],
                    })
                    .collect();
                let twins: Vec<&Type> = match &part {
                    Type::Object { fields, .. } => members
                        .iter()
                        .filter(|m| matches!(m, Type::Object { fields: f, .. } if f.len() == fields.len() && f.keys().all(|k| fields.contains_key(k)) && literal_fields_agree(f, fields)))
                        .collect(),
                    _ => Vec::new(),
                };
                if twins.is_empty() {
                    members.iter().any(|m| holds(m, seen))
                } else {
                    twins.iter().all(|m| holds(m, seen))
                }
            }
            // A number literal's type is erased on one side of some conversions.
            (Type::IntLit(_), whole) if whole.is_numeric() => true,
            (part, Type::IntLit(_)) if part.is_numeric() => true,
            (Type::StrLit(_), Type::Str) => true,
            (Type::Object { fields: p, .. }, Type::Object { fields: w, .. }) => {
                p.len() == w.len() && p.iter().all(|(k, p)| w.get(k).is_some_and(|w| go(p, w, seen)))
            }
            (Type::Array(p), Type::Array(w)) => go(&p, &w, seen),
            (Type::Map { value: p, .. }, Type::Map { value: w, .. }) => go(&p, &w, seen),
            // A literal, whose keys are the map's.
            (Type::Object { fields, .. }, Type::Map { value: w, .. }) => fields.values().all(|p| go(p, &w, seen)),
            (Type::FixedArray(p), Type::FixedArray(w)) => p.len() == w.len() && p.iter().zip(&w).all(|(p, w)| go(p, w, seen)),
            (part, whole) => part == whole,
        };
        if !held {
            seen.pop();
        }
        held
    }
    go(part, whole, &mut Vec::new())
}

/// Whether a value of type `from` is one of the members of `to`, or `to` itself.
fn stays(from: &Type, to: &Type, declared: bool) -> bool {
    let declared = declared || both_named(from, to);
    // A literal nobody declared is the value of its base type.
    let literal = match from {
        Type::IntLit(_) => to.is_numeric(),
        Type::StrLit(_) => matches!(to, Type::Str),
        _ => false,
    };
    if literal || same(from, to, declared) {
        return true;
    }
    match unfolded(from) {
        Type::Union(members) => flat_members(&members).iter().all(|m| stays(m, to, declared)),
        from => matches!(unfolded(to), Type::Union(members) if flat_members(&members).iter().any(|m| same(&from, m, declared))),
    }
}

fn node(from: &Type, to: &Type, declared: bool, graph: &mut CopyGraph, seen: &mut HashMap<(String, String), usize>) -> Option<usize> {
    let declared = declared || both_named(from, to);
    if stays(from, to, declared) || within(to, from) {
        return None;
    }
    let key = (from.to_string(), to.to_string());
    if let Some(&at) = seen.get(&key) {
        return Some(at);
    }
    let sources = map_records(from);
    let targets = map_records(to);
    // A target member with the same keys as the source is the one the source can be read as.
    let pairs: Vec<(&IndexMap<String, Type>, &IndexMap<String, Type>)> = sources
        .iter()
        .flat_map(|s| targets.iter().filter(move |t| t.keys().all(|k| s.contains_key(k))).map(move |t| (s, t)))
        .filter(|(s, t)| t.iter().any(|(k, ty)| !shared_field(&s[k], ty, declared)) && literal_fields_agree(s, t))
        .collect();
    if pairs.is_empty() {
        return None;
    }
    let at = graph.0.len();
    graph.0.push(Vec::new());
    seen.insert(key, at);
    let mut fields: Vec<(String, CopyField)> = Vec::new();
    for (source, target) in pairs {
        for (name, to_field) in target {
            let from_field = &source[name];
            if shared_field(from_field, to_field, declared) || fields.iter().any(|(n, _)| n == name) {
                continue;
            }
            // The copied record holds its own scalar, so a write of another kind stays with it.
            if stays(from_field, to_field, declared) && immutable(from_field) {
                continue;
            }
            if Type::sum_type_or_null(from_field) && Type::sum_type_or_null(to_field) {
                fields.push((name.clone(), CopyField::Sum { to: to_field.clone() }));
                continue;
            }
            let action = match node(from_field, to_field, declared, graph, seen) {
                Some(child) => CopyField::Record(child),
                None => match (packed_member(from_field), packed_member(to_field)) {
                    (Some(from), Some(to)) if !same(&from, &to, declared) => CopyField::Packed { from, to },
                    _ => CopyField::Deep,
                },
            };
            fields.push((name.clone(), action));
        }
    }
    graph.0[at] = fields;
    Some(at)
}

/// Whether a record field of type `from` can be read and written as a `to` with the old record still
/// holding it: it needs no other form, and whatever is written as a `to` is a `from`.
fn shared_field(from: &Type, to: &Type, declared: bool) -> bool {
    // One shape spelled two ways is one type, which `within` does not always see.
    same(from, to, declared || both_named(from, to)) || stays(from, to, declared) && within(to, from)
}

/// Whether nothing can be written into a value of type `ty`.
fn immutable(ty: &Type) -> bool {
    match ty {
        Type::Union(members) => flat_members(members).iter().all(immutable),
        ty => ty.is_numeric() || matches!(ty, Type::Bool | Type::Str | Type::Null | Type::StrLit(_) | Type::IntLit(_)),
    }
}

/// Whether no literal-typed field tells the two records apart.
fn literal_fields_agree(source: &IndexMap<String, Type>, target: &IndexMap<String, Type>) -> bool {
    target.iter().all(|(k, t)| match (&source[k], t) {
        (Type::StrLit(a), Type::StrLit(b)) => a == b,
        (Type::IntLit(a), Type::IntLit(b)) => a == b,
        _ => true,
    })
}
