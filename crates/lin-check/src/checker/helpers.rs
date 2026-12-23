use lin_common::{Diagnostic, NumSuffix, Span};
use lin_parse::ast::Expr;

use crate::typed_ir::*;
use crate::types::Type;
use crate::widen::widen_numeric;

/// The concrete numeric `Type` named by an explicit literal suffix (spec §2.6).
pub(crate) fn suffix_to_type(suffix: NumSuffix) -> Type {
    match suffix {
        NumSuffix::I8 => Type::Int8,
        NumSuffix::I16 => Type::Int16,
        NumSuffix::I32 => Type::Int32,
        NumSuffix::I64 => Type::Int64,
        NumSuffix::U8 => Type::UInt8,
        NumSuffix::U16 => Type::UInt16,
        NumSuffix::U32 => Type::UInt32,
        NumSuffix::U64 => Type::UInt64,
        NumSuffix::F32 => Type::Float32,
        NumSuffix::F64 => Type::Float64,
    }
}

/// The default type for a suffixless integer literal with no surrounding context (spec §21):
/// `Int32` when the value fits, otherwise the smallest type that PRESERVES it — `Int64` (a
/// decimal above `i64::MAX` is a suffixed `UInt64` literal). This avoids
/// the silent truncation a flat `Int32` default would cause for large literals; downstream
/// context (call args / operators) may still re-type the literal to a different width.
pub(crate) fn default_int_literal_type(v: i64) -> Type {
    if v >= i32::MIN as i64 && v <= i32::MAX as i64 {
        Type::Int32
    } else {
        // A decimal above `i64::MAX` carries a `UInt64` suffix from the lexer, so a suffixless negative
        // literal is a genuine negative that fits `Int64`.
        Type::Int64
    }
}

/// A suffixless numeric literal checked against an expected UNION takes the union's numeric member
/// type, so the runtime tag of the boxed value matches the static member (`val a: Int64 | String = 3`
/// makes `a is Int64` true and an exhaustive `match` exhaustive; `Float32 | Null = 2.5` types the
/// literal `Float32`). An `Int32` / `Float64` member keeps the default literal type (returns `None`);
/// an int literal with no integer member but a float member becomes that float. `None` = no change.
pub(crate) fn union_numeric_literal(expr: &lin_parse::ast::Expr, expected: &Type) -> Option<TypedExpr> {
    use lin_parse::ast::Expr;
    let Type::Union(members) = expected else { return None };
    let has = |t: &Type| members.iter().any(|m| m == t);
    match expr {
        Expr::IntLit(v, None, span) if !has(&Type::Int32) => {
            let fitting_int = members
                .iter()
                .filter(|m| m.is_integer() && check_int_literal_fits(*v, m, *span).is_ok())
                .min_by_key(|m| (m.bit_width().unwrap_or(64), !m.is_signed()));
            if let Some(t) = fitting_int {
                return Some(TypedExpr::IntLit(*v, t.clone(), *span));
            }
            if members.iter().any(|m| m.is_integer()) {
                return None;
            }
            let t = if has(&Type::Float64) {
                Type::Float64
            } else if has(&Type::Float32) {
                Type::Float32
            } else {
                return None;
            };
            // A value below `i32::MIN` can only be the folded bit pattern of a decimal above `i64::MAX`
            // (or `i64::MIN`'s magnitude): read it unsigned, never as a negative float.
            let f = if *v < i32::MIN as i64 { (*v as u64) as f64 } else { *v as f64 };
            Some(TypedExpr::FloatLit(f, t, *span))
        }
        Expr::FloatLit(v, None, span) if !has(&Type::Float64) && has(&Type::Float32) => {
            Some(TypedExpr::FloatLit(*v, Type::Float32, *span))
        }
        _ => None,
    }
}

/// Check that the suffixless integer literal `v` fits `ty`'s range. A suffixless negative `v` is a
/// genuine negative literal (a decimal above `i64::MAX` is lexed with a `u64` suffix). Returns a
/// range-error diagnostic at `span` when it doesn't fit.
pub(crate) fn check_int_literal_fits(v: i64, ty: &Type, span: Span) -> Result<(), Diagnostic> {
    if let Some((lo, hi)) = integer_range(ty) {
        let signed = v as i128;
        if signed < lo || signed > hi {
            let msg = if v < 0 && !ty.is_signed() {
                format!("negative literal {} cannot be a {}: it is an unsigned type", v, ty)
            } else {
                format!("literal {} is out of range for type {}", v, ty)
            };
            return Err(Diagnostic::error(span, msg));
        }
    }
    Ok(())
}

/// [`check_int_literal_fits`] for a literal that pins its own type with a suffix (`300u16`, or a decimal above
/// `i64::MAX`, which the lexer pins to `u64`): `v` is then the i64 bit pattern, read as a `u64` for an unsigned
/// type.
pub(crate) fn check_suffixed_int_literal_fits(v: i64, ty: &Type, span: Span) -> Result<(), Diagnostic> {
    if let Some((lo, hi)) = integer_range(ty) {
        let signed = v as i128;
        let fits = (signed >= lo && signed <= hi)
            || (!ty.is_signed() && {
                let unsigned = (v as u64) as i128;
                unsigned >= lo && unsigned <= hi
            });
        if !fits {
            let shown = if !ty.is_signed() && v < 0 { format!("{}", v as u64) } else { format!("{}", v) };
            return Err(Diagnostic::error(span, format!("literal {} is out of range for type {}", shown, ty)));
        }
    }
    Ok(())
}

/// A pattern `Error` arm cancels a structural Error SUBTYPE in the actual union, not only the exact
/// `Error` shape: a record whose `"type"` field is the literal `"error"` and whose `"message"` is a
/// `String` or a string literal (`{ "type": "error", "message": String, "code": Int32 }`,
/// `{ "type": "error", "message": "boom" }`) is always matched by the
/// runtime `is Error` discriminant (`{ "type": "error", "message": _ }`), so `T | Error | Null`
/// against `Int32 | ME` binds `T = Int32` (`unwrapOr`, ADR-030).
fn cancels_as_error(pattern: &Type, actual: &Type) -> bool {
    if pattern != &crate::resolve::error_type() {
        return false;
    }
    let Type::Object { fields, .. } = actual else { return false };
    matches!(fields.get("type"), Some(Type::StrLit(s)) if s == "error")
        && matches!(fields.get("message"), Some(Type::Str | Type::StrLit(_)))
}

/// Collect TypeVar substitutions from matching `actual` against `pattern`.
/// E.g., matching `Iterator<Int32>` against `Iterator<TypeVar(9010)>` yields `9010 -> Int32`.
/// TypeVar(u32::MAX) is the special `AnyVal` wildcard — never substituted.
pub(crate) fn collect_type_subs(pattern: &Type, actual: &Type, subs: &mut std::collections::HashMap<u32, Type>) {
    match (pattern, actual) {
        (Type::TypeVar(id), _) if *id == u32::MAX => {}  // AnyVal wildcard: skip
        // OCCURS CHECK: refuse a binding whose solution mentions the very variable being bound
        // (directly, or transitively through bindings already in `subs`). Such an entry makes the
        // substitution map cyclic, and the zonking pass — which expands a solved TypeVar by
        // recursing into its solution — then never terminates and blows the stack. The `Union`
        // pattern arm below is the usual source: unifying a pattern `T | Int32` against an actual
        // `T | String` would otherwise record `T := T | String`. Dropping the binding leaves `T`
        // unsolved, which is exactly the pre-existing behaviour for an un-unifiable pattern.
        (Type::TypeVar(id), t) => {
            if !occurs_in(*id, t, subs) {
                // A second binding for the same variable that WIDENS the first (`Int32` then
                // `Int32 | Null`) keeps the wider type; otherwise last-wins. The rule is shared with lin-ir's
                // `collect_subs` (compat::rebind_type_var) so the two passes cannot drift.
                let next = crate::compat::rebind_type_var(subs.get(id), t);
                subs.insert(*id, next);
            }
        }
        (Type::Array(pt), Type::Array(at)) => collect_type_subs(pt, at, subs),
        (Type::Array(pt), Type::FixedArray(ats)) => {
            for at in ats { collect_type_subs(pt, at, subs); }
        }
        // Positional tuple unification: a `[String, T]` param against a `[String, Int32]` actual
        // binds `T = Int32` element-by-element. Needed for `fromEntries(pairs: [String, T][])` and
        // the keyed-pair builders, whose type parameter is nested inside a fixed-array (tuple) shape.
        // (The actual is a FixedArray only when the arg was routed through expected-type-directed
        // checking against the tuple param — see the tuple-literal path in `call.rs`.)
        (Type::FixedArray(pts), Type::FixedArray(ats)) => {
            for (pt, at) in pts.iter().zip(ats.iter()) { collect_type_subs(pt, at, subs); }
        }
        // A generic `T[]` param unified against an `AnyVal` value (the MAX wildcard): bind the
        // element TypeVar(s) to the AnyVal wildcard so the function monomorphizes to a tagged
        // `$AnyVal` instance (representation-consistent) rather than leaving `T` unbound. Same
        // for FixedArray / Iterator element holes (Gap 1).
        (Type::Array(pt), Type::TypeVar(id)) if *id == u32::MAX => {
            collect_type_subs(pt, &Type::TypeVar(u32::MAX), subs)
        }
        // An UNSOLVED inference variable (id below the generic range, e.g. the result of indexing an
        // `AnyVal` container) holds a boxed dynamic value at runtime exactly like `AnyVal`: bind the
        // element hole to the wildcard too, so a sibling record argument does not pin `T` to a packed
        // record layout and force a copying `AnyVal -> Rec[]` view of the array.
        (Type::Array(pt), Type::TypeVar(id)) if *id < 9000 && matches!(**pt, Type::TypeVar(p) if p >= 9000 && p != u32::MAX) => {
            collect_type_subs(pt, &Type::TypeVar(u32::MAX), subs)
        }
        (Type::Iterator(pt), Type::TypeVar(id)) if *id == u32::MAX => {
            collect_type_subs(pt, &Type::TypeVar(u32::MAX), subs)
        }
        (Type::Iterator(pt), Type::Iterator(at)) => collect_type_subs(pt, at, subs),
        // An `Iterable`-shaped generic param `T[]` is routinely applied to a runtime ITERATOR
        // (e.g. `range(0,n): Iterator<Int32>` then `.map(T[], …)`). Cross-unify the element through
        // the Array↔Iterator boundary so `T` binds to the element type (Int32), and the callback
        // lambda is type-checked at the CONCRETE element type rather than defaulting to AnyVal. Without
        // this the lambda param is AnyVal → a per-element box/unbox even on the inlined flat path
        // (mirrors `lin-ir`'s monomorphize `collect_subs`).
        (Type::Array(pt), Type::Iterator(at)) => collect_type_subs(pt, at, subs),
        (Type::Iterator(pt), Type::Array(at)) => collect_type_subs(pt, at, subs),
        // A combinator's `T[] | Iterator | Stream` parameter takes a dynamic stream: bind `T` to the
        // wildcard so the callback's parameter is checked as `AnyVal`.
        (Type::Array(pt), Type::Stream(at)) if at.is_any_val() => collect_type_subs(pt, at, subs),
        (Type::Iterator(pt), Type::FixedArray(ats)) => {
            for at in ats { collect_type_subs(pt, at, subs); }
        }
        (Type::Shared(pt), Type::Shared(at)) => collect_type_subs(pt, at, subs),
        (Type::Stream(pt), Type::Stream(at)) => collect_type_subs(pt, at, subs),
        (Type::Promise(pt), Type::Promise(at)) => collect_type_subs(pt, at, subs),
        (Type::Opaque(pn, pa), Type::Opaque(an, aa)) if pn == an => {
            for (p, a) in pa.iter().zip(aa.iter()) { collect_type_subs(p, a, subs); }
        }
        // Index-signature map unification (`{ String: T }` vs `{ String: UInt32 }`): bind the
        // value type parameter element-wise. Needed for expected-result-type-driven inference of a
        // return-only generic whose `T` lives in a map value — `fromEntries<T>(…): { String: T }`
        // unified against the expected `{ String: UInt32 }` binds `T = UInt32` (ADR-017).
        (Type::Map { key: pk, value: pv, .. }, Type::Map { key: ak, value: av, .. }) => {
            collect_type_subs(pk, ak, subs);
            // Self-recursive map alias: bind to the unrolled map, same as lin-ir's `collect_subs`.
            match actual.unrolled_self_map_value() {
                Some(unrolled) => collect_type_subs(pv, &unrolled, subs),
                None => collect_type_subs(pv, av, subs),
            }
        }
        // A generic-keyed map param `{ K: V }` (key a QUANTIFIED type parameter, ≥9001) applied to a
        // fixed record or an `AnyVal` value — the `std/object` `keys`/`values`/`entries` wrappers
        // over a record (admitted only for those wrappers: `callee_reads_object_as_map` in
        // call.rs rejects a record into any other generic map param). A record's / dynamic object's
        // keys are strings, so `K = String`; its values reach the generic body BOXED (a record's
        // field types are heterogeneous in general), so `V` binds to the `AnyVal` wildcard — the
        // sound, representation-consistent element type (ADR-026). Without this both stay unbound
        // and leak to the call site as `?T`.
        (Type::Map { key: pk, value: pv, .. }, Type::Object { .. })
            if is_quantified_tv(pk) && is_quantified_tv(pv) =>
        {
            collect_type_subs(pk, &Type::Str, subs);
            collect_type_subs(pv, &Type::TypeVar(u32::MAX), subs);
        }
        (Type::Map { key: pk, value: pv, .. }, Type::TypeVar(id))
            if *id == u32::MAX && is_quantified_tv(pk) && is_quantified_tv(pv) =>
        {
            collect_type_subs(pk, &Type::Str, subs);
            collect_type_subs(pv, &Type::TypeVar(u32::MAX), subs);
        }
        // A record-shaped pattern against a record actual: unify field-by-field on matching keys.
        // Lets a type parameter nested in a declared record field bind from the expected record
        // (e.g. `mapOk(…): { value: U }` against an expected `{ value: Int32 }`).
        (Type::Object { fields: pf, .. }, Type::Object { fields: af, .. }) => {
            for (k, pt) in pf {
                if let Some(at) = af.get(k) {
                    collect_type_subs(pt, at, subs);
                }
            }
        }
        (Type::Union(pts), actual) => {
            // `T | Null` against an `X | Null` actual: the shared `Null` arm cancels, so the bare
            // variable binds `X`, not the whole `X | Null` (#195). Generalised (ADR-017): every
            // CONCRETE pattern member (one mentioning no type variable) that is also an actual
            // member cancels — `T | Error` vs `Int32 | Error` binds `T = Int32`, `T | String` vs
            // `Int32 | String` binds `T = Int32`. Mirrors lin-ir's `collect_subs` leftover rule.
            let stripped: Option<Type> = match actual {
                Type::Union(ats) => {
                    let cancels = |a: &Type| {
                        pts.iter().any(|p| !p.contains_type_var() && (p == a || cancels_as_error(p, a)))
                    };
                    let rest: Vec<Type> = ats.iter().filter(|a| !cancels(a)).cloned().collect();
                    if rest.is_empty() || rest.len() == ats.len() { None } else { Some(Type::flatten_union(rest)) }
                }
                _ => None,
            };
            let actual = stripped.as_ref().unwrap_or(actual);
            for pt in pts {
                match (pt, actual) {
                    // A structured (non-bare-variable) pattern arm against a union actual
                    // (`{ "v": T } | Null` vs `{ "v": Int8[] } | Null`) unifies with each actual
                    // arm; arms of another shape contribute nothing. A bare `T` arm still binds
                    // the whole actual.
                    (Type::TypeVar(_), _) => collect_type_subs(pt, actual, subs),
                    // Only the `X | Null` actual (an optional): unify with the single non-Null arm.
                    (Type::Object { .. } | Type::Array(_), Type::Union(ats))
                        if ats.len() == 2 && ats.iter().any(|a| matches!(a, Type::Null)) =>
                    {
                        if let Some(at) = ats.iter().find(|a| !matches!(a, Type::Null)) {
                            collect_type_subs(pt, at, subs);
                        }
                    }
                    // A record arm of a generic tagged union (`{ "type": "failure", "error": E }`) against a union
                    // actual of several records (`Result<Int32, String>`): it unifies with each actual arm whose
                    // literal fields (the discriminant) agree, so `E` binds from the failure arm and `T` from the
                    // success arm instead of the whole pattern arm matching nothing.
                    (Type::Object { fields: pf, .. }, Type::Union(ats)) => {
                        for at in ats {
                            if let Type::Object { fields: af, .. } = at {
                                let literal_fields_agree = pf.iter().all(|(k, pt)| match (pt, af.get(k)) {
                                    (Type::StrLit(_) | Type::IntLit(_), Some(a)) => pt == a,
                                    (Type::StrLit(_) | Type::IntLit(_), None) => false,
                                    _ => true,
                                });
                                if literal_fields_agree {
                                    collect_type_subs(pt, at, subs);
                                }
                            }
                        }
                    }
                    _ => collect_type_subs(pt, actual, subs),
                }
            }
        }
        (Type::Function { params: pp, ret: pr, .. }, Type::Function { params: ap, ret: ar, .. }) => {
            for (p, a) in pp.iter().zip(ap.iter()) { collect_type_subs(p, a, subs); }
            collect_type_subs(pr, ar, subs);
        }
        _ => {}
    }
}

/// A bare `AnyVal` argument against a generic tuple `[String, T]` param (ADR-017; a function param
/// `(T) => U` is not handled: since #474 a function cannot be widened to `AnyVal`, so a bare `AnyVal`
/// never holds a callable and that shape is unreachable from user code): bind every type parameter inside the pattern that is NOT already bound to the
/// `AnyVal` wildcard. This is deliberately a separate, LAST pass that never overrides an existing
/// binding: a concrete sibling argument (`twiceT(5, anyvalTuple)`) pins `T` first, whatever the argument
/// order, so the checker and the monomorphizer (which runs the same pass, `weak_anyval_bind`) always
/// agree on `T` and the call keeps rejecting an argument that conflicts with it.
pub fn weak_anyval_bind(pattern: &Type, actual: &Type, subs: &mut std::collections::HashMap<u32, Type>) {
    if !matches!(actual, Type::TypeVar(id) if *id == u32::MAX) {
        return;
    }
    let any = Type::TypeVar(u32::MAX);
    let mut fresh = std::collections::HashMap::new();
    match pattern {
        Type::FixedArray(ps) => {
            for p in ps { collect_type_subs(p, &any, &mut fresh); }
        }
        _ => return,
    }
    for (id, ty) in fresh {
        subs.entry(id).or_insert(ty);
    }
}

/// A dynamic `AnyVal` container argument for a `T[]` param binds `T = AnyVal` (the tagged runtime
/// path), but when another argument fills a bare `T` param with an anonymous, unsealed record
/// (`push(adj[i], { "to": j, "w": w })` with `adj` an `AnyVal`), `T` binds to that record instead.
/// A boxed record array has the same representation as the tagged array the `AnyVal` holds, so the
/// container crosses with only the checked `AnyVal -> Rec[]` unbox (ADR-009), no copy, and the call
/// specialises at the record (`push$Obj_...`) instead of boxing every element (`lin_push_dyn`).
/// Sealed / named records and scalars keep `AnyVal`: their arrays are laid out differently, so the
/// crossing would copy the container and lose writes. Runs after `weak_anyval_bind`, in the checker
/// and the monomorphizer alike, so both agree on `T`.
pub fn dynamic_container_record_item_bind(params: &[Type], args: &[Type], subs: &mut std::collections::HashMap<u32, Type>) {
    for (p, a) in params.iter().zip(args.iter()) {
        let Type::Array(elem) = p else { continue };
        let Type::TypeVar(id) = **elem else { continue };
        if !is_quantified_tv(elem) || !a.is_any_val() || !subs.get(&id).is_some_and(|b| b.is_any_val()) {
            continue;
        }
        let item = params.iter().zip(args.iter()).find_map(|(p2, a2)| match (p2, a2) {
            (Type::TypeVar(i2), Type::Object { sealed: false, name: None, fields }) if *i2 == id && !fields.is_empty() => Some(a2),
            _ => None,
        });
        if let Some(item) = item {
            subs.insert(id, item.clone());
        }
    }
}

/// True when `ty` mentions a quantified generic type parameter anywhere in a function's signature.
pub(crate) fn mentions_quantified_tv(ty: &Type) -> bool {
    match ty {
        t if is_quantified_tv(t) => true,
        Type::Function { params, ret, .. } => params.iter().any(mentions_quantified_tv) || mentions_quantified_tv(ret),
        Type::Array(e) | Type::Iterator(e) | Type::Stream(e) | Type::Promise(e) | Type::Shared(e) => mentions_quantified_tv(e),
        Type::Union(ms) | Type::FixedArray(ms) => ms.iter().any(mentions_quantified_tv),
        Type::Map { key, value, .. } => mentions_quantified_tv(key) || mentions_quantified_tv(value),
        Type::Object { fields, .. } => fields.values().any(mentions_quantified_tv),
        _ => false,
    }
}

/// True for a QUANTIFIED generic type parameter (`TypeVar` in the ≥9001 range, excluding the
/// `AnyVal` wildcard) — the only TypeVars a function's own `<K, V>` params resolve into.
pub(crate) fn is_quantified_tv(ty: &Type) -> bool {
    matches!(ty, Type::TypeVar(id) if (9001..u32::MAX).contains(id))
}

/// True for a `{ K: V }` map type whose key is a quantified generic type parameter.
pub(crate) fn is_generic_keyed_map(ty: &Type) -> bool {
    matches!(ty, Type::Map { key, .. } if is_quantified_tv(key))
}

/// True when TypeVar `id` occurs anywhere inside `ty`, following the bindings already recorded in
/// `subs` (so an indirect cycle `a := b`, `b := a` is caught as well as the direct `a := a`).
/// `seen` breaks the walk on substitution chains that are ALREADY cyclic, so this helper can never
/// itself be the thing that recurses forever.
pub(crate) fn occurs_in(id: u32, ty: &Type, subs: &std::collections::HashMap<u32, Type>) -> bool {
    fn go(
        id: u32,
        ty: &Type,
        subs: &std::collections::HashMap<u32, Type>,
        seen: &mut std::collections::HashSet<u32>,
    ) -> bool {
        match ty {
            Type::TypeVar(v) => {
                if *v == id {
                    return true;
                }
                // Follow the chain: if `v` is already solved, `id` occurring in its solution still
                // makes the map cyclic once `id := ty` is added.
                if !seen.insert(*v) {
                    return false;
                }
                subs.get(v).is_some_and(|t| go(id, t, subs, seen))
            }
            Type::Array(t)
            | Type::Iterator(t)
            | Type::Shared(t)
            | Type::Stream(t)
            | Type::Promise(t) => go(id, t, subs, seen),
            Type::FixedArray(ts) | Type::Union(ts) | Type::Opaque(_, ts) => ts.iter().any(|t| go(id, t, subs, seen)),
            Type::Map { key, value, .. } => {
                go(id, key, subs, seen) || go(id, value, subs, seen)
            }
            Type::Object { fields, .. } => fields.values().any(|t| go(id, t, subs, seen)),
            Type::Function { params, ret, .. } => {
                params.iter().any(|t| go(id, t, subs, seen)) || go(id, ret, subs, seen)
            }
            _ => false,
        }
    }
    let mut seen = std::collections::HashSet::new();
    go(id, ty, subs, &mut seen)
}

/// Apply collected substitutions to a type.
pub(crate) fn apply_type_subs(ty: &Type, subs: &std::collections::HashMap<u32, Type>) -> Type {
    match ty {
        Type::TypeVar(id) => subs
            .get(id)
            .cloned()
            .or_else(|| crate::widen::resolve_derived_tv(*id, |t| subs.get(&t).cloned()))
            .unwrap_or_else(|| ty.clone()),
        Type::Array(t) => Type::Array(Box::new(apply_type_subs(t, subs))),
        Type::Iterator(t) => Type::Iterator(Box::new(apply_type_subs(t, subs))),
        Type::Shared(t) => Type::Shared(Box::new(apply_type_subs(t, subs))),
        Type::Stream(t) => Type::Stream(Box::new(apply_type_subs(t, subs))),
        Type::Promise(t) => Type::Promise(Box::new(apply_type_subs(t, subs))),
        Type::Opaque(n, args) => Type::Opaque(n.clone(), args.iter().map(|a| apply_type_subs(a, subs)).collect()),
        Type::Map { key, value, .. } => Type::Map { key: Box::new(apply_type_subs(key, subs)), value: Box::new(apply_type_subs(value, subs)), name: None },
        // Substituting a union's members can DUPLICATE or collapse it: `<T, D>(…): T | D` with
        // `T = D` (e.g. `at(ints, i, 0)` over `Int32[]`, both members `Int32`) naively becomes the
        // degenerate `Int32 | Int32`. `flatten_union` dedups members and collapses a singleton to
        // the bare type, so the call-site result is the clean `Int32` a definitely-present read
        // should have (usable directly in arithmetic) — matching the monomorphizer's `subst_type`.
        Type::Union(ts) => {
            Type::flatten_union(ts.iter().map(|t| apply_type_subs(t, subs)).collect())
        }
        Type::Function { params, ret, required, lset, opaque } => Type::Function {
            params: params.iter().map(|p| apply_type_subs(p, subs)).collect(),
            ret: Box::new(apply_type_subs(ret, subs)),
            required: *required,
            lset: lset.clone(),
            opaque: *opaque,
        },
        // Record/object fields can hold type parameters (`type Box<T> = { value: T }`,
        // `type Result<T,E> = { value: T } | { error: E }`). Without recursing here, a
        // generic call whose RESULT type-parameter only appears inside an object field
        // (the `value: U` of `mapOk(...): Result<U,E>`) leaves that field's TypeVar
        // unsubstituted even when `subs` binds it — so the call result stays
        // `{ value: ?U } | …` and an index of it degrades to `?U | Null`. Substitute
        // through the fields, preserving the sealed marker and alias name.
        Type::Object { fields, sealed, name } => {
            let substituted: indexmap::IndexMap<String, Type> =
                fields.iter().map(|(k, v)| (k.clone(), apply_type_subs(v, subs))).collect();
            // A literal left unsealed because a field was a hidden record parameter is the packed
            // record once the parameter has its instance (mirrors `monomorphize::subst_type`).
            if !*sealed && name.is_none() && fields.values().any(|f| crate::compat::record_bound_of(f).is_some()) {
                Type::object_sealing(substituted)
            } else {
                Type::Object { fields: substituted, sealed: *sealed, name: name.clone() }
            }
        }
        Type::FixedArray(elems) => {
            Type::FixedArray(elems.iter().map(|t| apply_type_subs(t, subs)).collect())
        }
        _ => ty.clone(),
    }
}

/// Inclusive [min, max] range of values representable by an integer numeric type.
/// Returns None for non-integer types.
pub fn integer_range(ty: &Type) -> Option<(i128, i128)> {
    match ty {
        Type::Int8 => Some((i8::MIN as i128, i8::MAX as i128)),
        Type::Int16 => Some((i16::MIN as i128, i16::MAX as i128)),
        Type::Int32 => Some((i32::MIN as i128, i32::MAX as i128)),
        Type::Int64 => Some((i64::MIN as i128, i64::MAX as i128)),
        Type::UInt8 => Some((u8::MIN as i128, u8::MAX as i128)),
        Type::UInt16 => Some((u16::MIN as i128, u16::MAX as i128)),
        Type::UInt32 => Some((u32::MIN as i128, u32::MAX as i128)),
        Type::UInt64 => Some((u64::MIN as i128, u64::MAX as i128)),
        _ => None,
    }
}

/// Returns true if `ty` is definitely non-transferable across thread boundaries.
/// Non-transferable: Function, Iterator, Stream, cursor-sharing Opaque handles, Never.
/// TypeVar (unknown), Promise/Worker/ThreadPool (TypeVar-resolved), are not flagged —
/// we only reject types we can statically prove are non-transferable (spec §24.3).
/// `Stream` owns an OS resource, so it can never be COPIED across a thread boundary; it crosses
/// only by MOVE (CAP_MOVE, Stage 7), which the transfer-copy path must never attempt (brief §9).
/// `Opaque("TarEntry")` shares a live cursor into the parent stream — it is neither
/// deep-copyable nor movable across a thread boundary.
/// A value `frozen` cannot seal: a stateful cursor (iterator, stream, archive entry), possibly inside an array or union.
pub(crate) fn is_unfreezable_handle(ty: &Type) -> bool {
    match ty {
        Type::Iterator(_) | Type::Stream(_) => true,
        Type::Opaque(n, _) if n == "TarEntry" => true,
        Type::Array(inner) => is_unfreezable_handle(inner),
        Type::Union(ts) => ts.iter().any(is_unfreezable_handle),
        _ => false,
    }
}

pub(crate) fn is_definitely_non_transferable(ty: &Type) -> bool {
    match ty {
        Type::Function { .. } | Type::Iterator(_) | Type::Stream(_) | Type::Never => true,
        Type::Opaque(n, _) if n == "TarEntry" => true,
        Type::Array(inner) => is_definitely_non_transferable(inner),
        Type::Union(ts) => ts.iter().any(is_definitely_non_transferable),
        _ => false,
    }
}

/// Detects an evidence-free empty collection literal — an `[]` or `{}` (object literal with no
/// fields and no spreads) — used in a position where there is NO contextual type to fix its
/// element/value type. Such a literal otherwise infers a degenerate type (`Array(Never)` /
/// empty record `{}`) that silently misbehaves and cannot be checked against pushes, so we
/// require an explicit annotation instead (ADR-012). Returns the kind of empty literal so the
/// caller can phrase a tailored error, or `None` if the expression is not an evidence-free empty.
///
/// Scope is deliberately syntactic and narrow: only a *bare* empty literal triggers it. A literal
/// with contents (`[1]`, `{ "a": 1 }`) carries its own element evidence; an empty literal in a
/// context that supplies an expected type never reaches this check (those go through
/// `check_expr`, not `infer_expr`).
pub(crate) fn empty_literal_kind(expr: &Expr) -> Option<EmptyLiteralKind> {
    match expr {
        Expr::Array(elements, _, _) if elements.is_empty() => Some(EmptyLiteralKind::Array),
        Expr::Object(fields, _, _) if fields.is_empty() => Some(EmptyLiteralKind::Object),
        _ => None,
    }
}

pub(crate) enum EmptyLiteralKind {
    Array,
    Object,
}

impl EmptyLiteralKind {
    /// The diagnostic message for an evidence-free empty literal of this kind.
    pub(crate) fn message(&self) -> &'static str {
        match self {
            EmptyLiteralKind::Array => {
                "cannot infer the element type of an empty array literal; add a type annotation, \
                 e.g. `val xs: Int32[] = []`"
            }
            EmptyLiteralKind::Object => {
                "cannot infer the value type of an empty map/object literal; add a type \
                 annotation, e.g. `val m: { String: Int32 } = {}`"
            }
        }
    }
}

/// Returns true if `ty` is a legal FFI parameter type per spec §26.3.
/// Legal: Int8–Int64, UInt8–UInt64, Float32, Float64, Boolean, Null, String.
pub(crate) fn is_legal_ffi_value_type(ty: &Type) -> bool {
    matches!(ty,
        Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64
        | Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::UInt64
        | Type::Float32 | Type::Float64
        | Type::Bool | Type::Null | Type::Str
    )
}

/// Returns true if `ty` is a legal FFI binding type per spec §26.3.
/// The binding must be a function type whose params are legal value types and whose return is
/// one too, except `String` (argument only: the runtime has no ownership contract for a returned one).
pub(crate) fn is_legal_ffi_type(ty: &Type) -> bool {
    match ty {
        Type::Function { params, ret, .. } => {
            params.iter().all(is_legal_ffi_value_type)
                && is_legal_ffi_value_type(ret)
                && !matches!(**ret, Type::Str)
        }
        _ => false,
    }
}

/// Returns true if a *captured* value of this type is unsafe to transfer to a worker thread.
///
/// Narrower than `is_definitely_non_transferable`: `Function` values are intentionally excluded
/// here (they are safe to copy across threads — closures over immutable vals are purely
/// referentially transparent). `Stream` is excluded because it crosses thread boundaries legally
/// via CAP_MOVE. Only opaque cursor-sharing handles (`Opaque("TarEntry")`, `Iterator`) are
/// rejected at the capture site.
fn is_non_transferable_capture_ty(ty: &Type) -> bool {
    match ty {
        Type::Iterator(_) => true,
        Type::Opaque(n, _) if n == "TarEntry" => true,
        Type::Array(inner) => is_non_transferable_capture_ty(inner),
        Type::Union(ts) => ts.iter().any(is_non_transferable_capture_ty),
        _ => false,
    }
}

/// Returns the name and type of the first captured binding in a directly-nested
/// `TypedExpr::Function` whose type is non-transferable (i.e. `Opaque("TarEntry")` or
/// `Iterator`), or `None` if there are none. Used by the async-thunk capture gate.
///
/// Note: `Stream` and `Function` captures are intentionally NOT rejected here — streams cross
/// thread boundaries by MOVE (CAP_MOVE); functions are pure value types safe to copy across
/// threads. This helper only fires for the opaque cursor-sharing types (TarEntry primarily).
///
/// Does NOT recurse into inner functions (same scope restriction as `first_mutable_capture`).
pub(crate) fn first_non_transferable_capture(
    expr: &TypedExpr,
) -> Option<(String, Type)> {
    match expr {
        TypedExpr::Function { captures, .. } => {
            captures.iter().find_map(|c| {
                if is_non_transferable_capture_ty(&c.ty) {
                    Some((c.name.clone(), c.ty.clone()))
                } else {
                    None
                }
            })
        }
        TypedExpr::MakeArray { elements, .. } => {
            elements.iter().find_map(first_non_transferable_capture)
        }
        _ => None,
    }
}

/// Returns the name of the first mutable capture (or global var reference) found in a
/// directly-nested `TypedExpr::Function`, or `None` if there are none.
/// A global reference inside an inner lambda counts; a mutable capture of the thunk's own locals does not.
pub(crate) fn first_mutable_capture(
    expr: &TypedExpr,
    mutable_globals: &std::collections::HashMap<usize, String>,
) -> Option<String> {
    match expr {
        TypedExpr::Function { captures, body, .. } => {
            // Check explicit captures (non-global vars captured from outer scope).
            if let Some(c) = captures.iter().find(|c| c.is_mutable) {
                return Some(c.name.clone());
            }
            // Check if the body references any mutable global slot.
            first_mutable_global_in_body(body, mutable_globals)
        }
        TypedExpr::MakeArray { elements, .. } => {
            elements.iter().find_map(|e| first_mutable_capture(e, mutable_globals))
        }
        _ => None,
    }
}

/// Walk a `TypedExpr` body looking for a `LocalGet` that references a mutable global slot.
/// Recurses into nested functions: a lambda inside a thunk (a `for` or `map` callback) runs on the
/// thunk's thread.
pub(crate) fn first_mutable_global_in_body(
    expr: &TypedExpr,
    mutable_globals: &std::collections::HashMap<usize, String>,
) -> Option<String> {
    match expr {
        TypedExpr::LocalGet { slot, .. } => mutable_globals.get(slot).cloned(),
        TypedExpr::LocalSet { slot, value, .. } => {
            mutable_globals.get(slot).cloned()
                .or_else(|| first_mutable_global_in_body(value, mutable_globals))
        }
        TypedExpr::Function { body, .. } => first_mutable_global_in_body(body, mutable_globals),
        TypedExpr::Return { value, .. } => first_mutable_global_in_body(value, mutable_globals),
        TypedExpr::BinaryOp { left, right, .. } => {
            first_mutable_global_in_body(left, mutable_globals)
                .or_else(|| first_mutable_global_in_body(right, mutable_globals))
        }
        TypedExpr::UnaryOp { operand, .. } => {
            first_mutable_global_in_body(operand, mutable_globals)
        }
        TypedExpr::Call { func, args, .. } => {
            first_mutable_global_in_body(func, mutable_globals)
                .or_else(|| args.iter().find_map(|a| first_mutable_global_in_body(a, mutable_globals)))
        }
        TypedExpr::If { cond, then_br, else_br, .. } => {
            first_mutable_global_in_body(cond, mutable_globals)
                .or_else(|| first_mutable_global_in_body(then_br, mutable_globals))
                .or_else(|| first_mutable_global_in_body(else_br, mutable_globals))
        }
        TypedExpr::Block { stmts, expr, .. } => {
            stmts.iter().find_map(|s| match s {
                TypedStmt::Val { value, .. } | TypedStmt::Var { value, .. } => {
                    first_mutable_global_in_body(value, mutable_globals)
                }
                TypedStmt::Expr(e) => first_mutable_global_in_body(e, mutable_globals),
                _ => None,
            }).or_else(|| first_mutable_global_in_body(expr, mutable_globals))
        }
        TypedExpr::MakeObject { fields, spreads, computed_fields, .. } => {
            fields.iter().find_map(|(_, v)| first_mutable_global_in_body(v, mutable_globals))
                .or_else(|| spreads.iter().find_map(|s| first_mutable_global_in_body(s, mutable_globals)))
                .or_else(|| computed_fields.iter().find_map(|(k, v)| {
                    first_mutable_global_in_body(k, mutable_globals)
                        .or_else(|| first_mutable_global_in_body(v, mutable_globals))
                }))
        }
        TypedExpr::MakeArray { elements, .. } => {
            elements.iter().find_map(|e| first_mutable_global_in_body(e, mutable_globals))
        }
        TypedExpr::Index { object, key, .. } => {
            first_mutable_global_in_body(object, mutable_globals)
                .or_else(|| first_mutable_global_in_body(key, mutable_globals))
        }
        TypedExpr::FieldGet { object, .. } => first_mutable_global_in_body(object, mutable_globals),
        TypedExpr::Match { scrutinee, arms, .. } => {
            first_mutable_global_in_body(scrutinee, mutable_globals)
                .or_else(|| arms.iter().find_map(|a| {
                    a.guard.as_ref().and_then(|g| first_mutable_global_in_body(g, mutable_globals))
                        .or_else(|| first_mutable_global_in_body(&a.body, mutable_globals))
                }))
        }
        TypedExpr::StringInterp { parts, .. } => {
            parts.iter().find_map(|p| match p {
                TypedStringPart::Expr(e) => first_mutable_global_in_body(e, mutable_globals),
                _ => None,
            })
        }
        _ => None,
    }
}

/// True iff `ty` is a sealed object record whose fields are ALL unboxed scalars (Int*/UInt*/Float*/Bool).
/// Used to gate the forward-declare return-type patch: all-scalar sealed records must NOT get the
/// patch because the `Named(...)` placeholder in the forward-declared env slot is what causes
/// `unify_types` to produce a Union intermediate, which in turn enables the Stage-4 escape-analysis
/// chain (a boxing Coerce is emitted for the sealed→Union branch, preventing the param from flowing
/// directly into the Phi and being marked escaping). If we patch eagerly, the Union disappears,
/// the param flows into the Phi, joins the carry class with the TailCall construction, and stack
/// allocation is suppressed. Records with pointer/sum fields (e.g. Cursor) are NOT all-scalar so
/// they still get the patch, preserving the sealed-field-read optimization on the hot parse path.
pub(crate) fn is_all_scalar_sealed_record(ty: &Type) -> bool {
    match ty {
        Type::Object { fields, sealed: true, .. } if !fields.is_empty() => fields.values().all(|f| {
            matches!(
                f,
                Type::Bool
                    | Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64
                    | Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::UInt64
                    | Type::Float32 | Type::Float64
            )
        }),
        _ => false,
    }
}

/// True when `ty` holds an array whose element type is the unresolved bottom type (`Never[]`, as
/// an un-annotated `[]` infers), at any depth.
pub(crate) fn type_has_never_array(ty: &Type) -> bool {
    match ty {
        Type::Array(e) => matches!(**e, Type::Never) || type_has_never_array(e),
        Type::FixedArray(es) | Type::Union(es) => es.iter().any(type_has_never_array),
        Type::Object { fields, .. } => fields.values().any(type_has_never_array),
        Type::Map { value, .. } => type_has_never_array(value),
        _ => false,
    }
}

/// The span of a non-literal expression (a call result, a variable or field read) that is typed
/// with a `Never[]` and sits where a literal could not be retyped: it is built in the boxed layout
/// and cannot be materialised at a concrete element type. Looks through `if`/`match`/block tails.
pub(crate) fn never_array_leaf(expr: &TypedExpr) -> Option<Span> {
    match expr {
        TypedExpr::If { then_br, else_br, .. } => never_array_leaf(then_br).or_else(|| never_array_leaf(else_br)),
        TypedExpr::Block { expr, .. } => never_array_leaf(expr),
        TypedExpr::Match { arms, .. } => arms.iter().find_map(|a| never_array_leaf(&a.body)),
        TypedExpr::MakeArray { .. } | TypedExpr::MakeObject { .. } | TypedExpr::Function { .. } => None,
        other => type_has_never_array(&other.ty()).then(|| other.span()),
    }
}

pub(crate) fn unify_types(types: &[Type]) -> Type {
    if types.iter().any(|t| *t == Type::Never) && types.iter().any(|t| *t != Type::Never) {
        let live: Vec<Type> = types.iter().filter(|t| **t != Type::Never).cloned().collect();
        return unify_types(&live);
    }
    if types.is_empty() {
        return Type::Never;
    }
    if types.len() == 1 {
        return types[0].clone();
    }

    let first = &types[0];
    if types.iter().all(|t| t == first) {
        return first.clone();
    }

    // If all are numeric, widen
    if types.iter().all(|t| t.is_numeric()) {
        let mut result = types[0].clone();
        for t in &types[1..] {
            if let Some(widened) = widen_numeric(&result, t) {
                result = widened;
            }
        }
        return result;
    }

    Type::flatten_union(types.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn bind(pattern: &Type, actual: &Type) -> Option<Type> {
        let mut subs = HashMap::new();
        collect_type_subs(pattern, actual, &mut subs);
        subs.get(&9001).cloned()
    }

    /// ADR-017: concrete pattern members shared with the actual union cancel before `T` binds.
    #[test]
    fn union_pattern_cancels_shared_concrete_members() {
        let t = Type::TypeVar(9001);
        let u = |ms: Vec<Type>| Type::Union(ms);
        assert_eq!(bind(&u(vec![t.clone(), Type::Null]), &u(vec![Type::Int32, Type::Null])), Some(Type::Int32));
        assert_eq!(bind(&u(vec![t.clone(), Type::Str]), &u(vec![Type::Int32, Type::Str])), Some(Type::Int32));
        let err = crate::resolve::error_type();
        assert_eq!(bind(&u(vec![t.clone(), err.clone()]), &u(vec![Type::Bool, err])), Some(Type::Bool));
        // Several members left over: `T` takes all of them.
        assert_eq!(
            bind(&u(vec![t.clone(), Type::Null]), &u(vec![Type::Int32, Type::Str, Type::Null])),
            Some(u(vec![Type::Int32, Type::Str]))
        );
        // Nested in an array (`compact`'s `(T | Null)[]`).
        assert_eq!(
            bind(
                &Type::Array(Box::new(u(vec![t.clone(), Type::Null]))),
                &Type::Array(Box::new(u(vec![Type::Int32, Type::Null])))
            ),
            Some(Type::Int32)
        );
        // Nothing shared: `T` binds the whole actual.
        assert_eq!(bind(&u(vec![t, Type::Null]), &u(vec![Type::Int32, Type::Str])), Some(u(vec![Type::Int32, Type::Str])));
    }
}

impl crate::Checker {
    /// A generic call that binds one type parameter from both a hidden record parameter and a fresh
    /// record (`a.push({ "b": 1 })` where `a` holds the parameter): the fresh record cannot take the
    /// parameter's place, since the caller's record may have more fields than the declared ones.
    pub(crate) fn hidden_param_join_conflict(
        params: &[Type],
        typed_args: &[crate::typed_ir::TypedExpr],
        args: &[lin_parse::ast::Expr],
    ) -> Option<Diagnostic> {
        fn slot<'a>(param: &Type, arg: &'a Type) -> Option<(u32, &'a Type)> {
            match (param, arg) {
                (Type::TypeVar(t), a) => Some((*t, a)),
                (Type::Array(p), Type::Array(a)) => slot(p, a),
                _ => None,
            }
        }
        let hidden = |t: &Type| crate::compat::record_bound_of(t).is_some();
        for (i, (pi, ai)) in params.iter().zip(typed_args.iter()).enumerate() {
            let aty = ai.ty();
            if !matches!(pi, Type::Array(_)) {
                continue;
            }
            let Some((t, ei)) = slot(pi, &aty) else { continue };
            if !hidden(ei) || crate::compat::record_bound(t).is_some() {
                continue;
            }
            for (j, (pj, aj)) in params.iter().zip(typed_args.iter()).enumerate() {
                if i == j {
                    continue;
                }
                let aty_j = aj.ty();
                if !matches!(pj, Type::TypeVar(_)) {
                    continue;
                }
                let Some((tj, ej)) = slot(pj, &aty_j) else { continue };
                if tj == t && matches!(ej, Type::Object { .. }) {
                    let declared = crate::compat::record_bound_of(ei).unwrap_or_else(|| ei.clone());
                    return Some(
                        Diagnostic::error(
                            args[j].span(),
                            format!("cannot store a new record where {} holds the caller's record", declared_holder(&args[i])),
                        )
                        .with_help(format!(
                            "the caller's record may have more fields than {declared}; keep the parameter's record apart from the new one, or copy the fields you need into a new record first"
                        )),
                    );
                }
            }
        }
        None
    }

    /// A bare generic function used as a value where nothing fixes the function type it is used at (an
    /// element of an array literal or a branch of an `if` that is itself inferred, with no annotation or
    /// parameter type around it). `lin build` would have no concrete type to instantiate it at, so report
    /// it here, where `lin check` can too.
    pub(crate) fn reject_unpinned_generic_value(&self, e: &lin_parse::ast::Expr, position: &str) -> Result<(), Diagnostic> {
        let lin_parse::ast::Expr::Ident(name, span) = e else { return Ok(()) };
        if self.function_typed_context {
            return Ok(());
        }
        let imported_generic = self.import_origins.contains_key(name)
            && matches!(self.env.lookup(name).map(|i| &i.ty), Some(t @ Type::Function { .. }) if mentions_quantified_tv(t));
        if !self.generic_fn_params.contains_key(name) && !imported_generic {
            return Ok(());
        }
        if let Some(Type::Function { params, .. }) = self.env.lookup(name).map(|i| &i.ty) {
            let all_rec = params.iter().all(|p| !super::expr::type_mentions_generic_tv(p) || matches!(p, Type::TypeVar(id) if crate::compat::record_bound(*id).is_some()));
            if all_rec { return Ok(()); }
        }
        match self.env.lookup(name).map(|i| &i.ty) {
            Some(Type::Function { .. }) => Err(Diagnostic::error(
                *span,
                format!("generic function '{name}' is used as {position} here, where its type parameters are not determined"),
            )
            .with_help(format!(
                "annotate the target with the function type you want (e.g. `val xs: ((Int32) => Boolean)[] = [{name}]`, or `((AnyVal) => Boolean)[]` to accept any value), or call `{name}` directly"
            ))),
            _ => Ok(()),
        }
    }
}

/// Source offsets of every assignment (`name = ..`) in `expr`, by variable name, including inside
/// nested functions.
pub(crate) fn collect_assignments(expr: &Expr, out: &mut std::collections::HashMap<String, Vec<u32>>) {
    use lin_parse::ast::{ArrayElement, ObjectField, Stmt, StringPart};
    match expr {
        Expr::Assign { target, value, span } => {
            out.entry(target.clone()).or_default().push(span.start);
            collect_assignments(value, out);
        }
        Expr::IntLit(..) | Expr::FloatLit(..) | Expr::StringLit(..) | Expr::BoolLit(..) | Expr::NullLit(..)
        | Expr::Ident(..) | Expr::TypeRef(..) => {}
        Expr::StringInterp(parts, _) => {
            for p in parts {
                if let StringPart::Expr(e) = p {
                    collect_assignments(e, out);
                }
            }
        }
        Expr::BinaryOp { left, right, .. } | Expr::Coalesce { left, right, .. } => {
            collect_assignments(left, out);
            collect_assignments(right, out);
        }
        Expr::UnaryOp { operand, .. } => collect_assignments(operand, out),
        Expr::Call { func, args, .. } => {
            collect_assignments(func, out);
            args.iter().for_each(|a| collect_assignments(a, out));
        }
        Expr::DotCall { receiver, args, .. } => {
            collect_assignments(receiver, out);
            args.iter().flatten().for_each(|a| collect_assignments(a, out));
        }
        Expr::Index { object, key, .. } => {
            collect_assignments(object, out);
            collect_assignments(key, out);
        }
        Expr::If { condition, then_branch, else_branch, .. } => {
            collect_assignments(condition, out);
            collect_assignments(then_branch, out);
            collect_assignments(else_branch, out);
        }
        Expr::Match { scrutinee, arms, .. } => {
            collect_assignments(scrutinee, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_assignments(g, out);
                }
                collect_assignments(&arm.body, out);
            }
        }
        Expr::Block(stmts, tail, ..) => {
            for s in stmts {
                match s {
                    Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => {
                        collect_assignments(value, out)
                    }
                    Stmt::Expr(e) => collect_assignments(e, out),
                    Stmt::TypeDecl { .. } | Stmt::Import { .. } | Stmt::ForeignImport { .. } => {}
                }
            }
            collect_assignments(tail, out);
        }
        Expr::Function { body, .. } => collect_assignments(body, out),
        Expr::Object(fields, ..) => {
            for f in fields {
                match f {
                    ObjectField::Pair(k, v) => {
                        collect_assignments(k, out);
                        collect_assignments(v, out);
                    }
                    ObjectField::Spread(e) => collect_assignments(e, out),
                }
            }
        }
        Expr::Array(elems, ..) => {
            for e in elems {
                match e {
                    ArrayElement::Expr(e) | ArrayElement::Spread(e) => collect_assignments(e, out),
                }
            }
        }
        Expr::IndexAssign { object, key, value, .. } => {
            collect_assignments(object, out);
            collect_assignments(key, out);
            collect_assignments(value, out);
        }
        Expr::Is { expr, .. } | Expr::Has { expr, .. } => collect_assignments(expr, out),
        Expr::TupleArgs(es, _) => es.iter().for_each(|e| collect_assignments(e, out)),
        Expr::Return(value, _) => {
            if let Some(v) = value {
                collect_assignments(v, out);
            }
        }
    }
}

/// `collect_assignments` over a module's top-level statements.
pub(crate) fn collect_module_assignments(stmts: &[lin_parse::ast::Stmt], out: &mut std::collections::HashMap<String, Vec<u32>>) {
    use lin_parse::ast::Stmt;
    for s in stmts {
        match s {
            Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => collect_assignments(value, out),
            Stmt::Expr(e) => collect_assignments(e, out),
            _ => {}
        }
    }
}

fn declared_holder(e: &lin_parse::ast::Expr) -> String {
    match e {
        lin_parse::ast::Expr::Ident(n, _) => format!("`{n}`"),
        _ => "the receiver".to_string(),
    }
}
