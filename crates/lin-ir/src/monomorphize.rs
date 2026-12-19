//! Phase 0 monomorphization of single-module generic functions.
//!
//! A generic function (`val identity = <T>(x: T): T => x`) is type-checked once with its type
//! parameters represented as quantified `TypeVar` ids in the ≥9001 range (see `lin-check`'s
//! `forward_declare_functions` / `bind_type_params`). Those ids are deliberately NOT solved
//! globally, so the generic function's body still mentions `TypeVar(9001)` — which `lin-codegen`
//! would compile to the boxed/opaque-pointer ABI. Each *call site*, however, already carries a
//! concrete `result_type` (the checker instantiated the scheme locally via `apply_type_subs`).
//!
//! This pass closes the gap by materializing a concrete copy of each generic function per distinct
//! instantiation, substituting the quantified `TypeVar`s with the concrete types inferred at the
//! call site, naming it `name$<mangled-args>`, and routing the call to it. Because the specialized
//! body is fully concrete (e.g. `(x: Int32): Int32`), the existing codegen emits native scalars —
//! no `lin_box_int32`/`lin_unbox_int32` around the identity call.
//!
//! Scope: top-level generic `val` functions called *directly* by name (`identity(5)`), whether
//! defined in THIS module or in an IMPORTED one. A call to a generic imported from another module
//! (`monomorphize_with_imports`) is specialized HERE: the imported body is cloned, type-substituted,
//! its free references re-homed into the importer (sibling calls → `Named` exports of the origin
//! module, intrinsics → merged intrinsic slots, thin intrinsic wrappers inlined to the intrinsic),
//! and emitted as a local specialization. Imported modules also monomorphize their OWN sibling
//! generic calls AND their own cross-module generic calls during `lower_import_module`
//! (`monomorphize_import_with_imports`, which keeps all originals for external importers). Passing a
//! generic as a first-class value, and generic methods, remain
//! deferred. When a module uses no generic function (the common case) this pass is a no-op and
//! leaves the module byte-identical (the no-op invariant — see `module_uses_generic`).

use std::collections::{HashMap, HashSet};

use lin_check::typed_ir::*;
use lin_check::types::Type;
use lin_common::{Diagnostic, Span};

/// Maximum number of distinct *native* (unboxed) specializations minted per generic function.
/// Beyond this, further distinct instantiations fall back to a single shared boxed/type-erased
/// copy (correct, just not unboxed) so pathological programs can't blow up code size. A
/// diagnostic is emitted on first overflow so the fallback is never silent. Picked generously:
/// real programs instantiate a generic at a handful of types.
///
/// Overridable via the `LIN_SPEC_BUDGET` env var (used by tests, where minting 50+ distinct
/// concrete instantiations of one generic is otherwise impractical given the small type universe).
const SPECIALIZATION_BUDGET_DEFAULT: usize = 50;

fn specialization_budget() -> usize {
    std::env::var("LIN_SPEC_BUDGET")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(SPECIALIZATION_BUDGET_DEFAULT)
}

/// Lowest id used for a quantified generic type parameter (mirrors `lin-check`'s
/// `next_generic_tv` base; 9000 itself is the intrinsic array/iterator slot).
const GENERIC_TV_BASE: u32 = 9001;

/// True if `ty` mentions any quantified generic TypeVar (≥ `GENERIC_TV_BASE`, excluding the
/// `u32::MAX` AnyVal wildcard). Such a type is unresolved-polymorphic and must be specialized.
fn mentions_generic_tv(ty: &Type) -> bool {
    match ty {
        Type::TypeVar(id) => *id >= GENERIC_TV_BASE && *id != u32::MAX,
        Type::Array(t) | Type::Iterator(t) | Type::Shared(t) | Type::Stream(t) | Type::Promise(t) => mentions_generic_tv(t),
        Type::Map { key, value, .. } => mentions_generic_tv(key) || mentions_generic_tv(value),
        Type::FixedArray(ts) | Type::Union(ts) | Type::Opaque(_, ts) => ts.iter().any(mentions_generic_tv),
        Type::Object { fields, .. } => fields.values().any(mentions_generic_tv),
        Type::Function { params, ret, .. } => {
            params.iter().any(mentions_generic_tv) || mentions_generic_tv(ret)
        }
        _ => false,
    }
}

/// True if `ty` is (or contains, transitively) a PACKED SEALED record/array — the representation
/// codegen lays out as a contiguous unboxed buffer (elem_tag 0xFE) / packed struct (not a
/// `LinObject`). The unsound generic combinators (see `combinator_unsound_over_sealed`) read such
/// elements through the boxed `Object[]`/`AnyVal` machinery, a boxed-vs-packed mismatch. When a
/// combinator substitution binds a type parameter to such a type we route the call through the
/// type-erased `boxed_fallback_call`, whose boxed ABI materializes the sealed value to its boxed view
/// at the argument boundary (`box_value` → `sealed_array_to_tagged`) and re-coerces the boxed result
/// back to the sealed type. Heap-field sealed records stay boxed (Stage 3a gate), so they flow
/// through the generic combinator's boxed body correctly and do NOT need the detour.
fn mentions_sealed(ty: &Type) -> bool {
    match ty {
        // A sealed record that packs into an array row is the PACKED representation codegen lays out
        // as a contiguous struct / packed array — the boxed-vs-packed mismatch source for the unsound
        // combinators. This IS the packing gate (`Type::packed_sealed_elem`, which `sealed_array_elem`
        // uses), so the two cannot drift: a self-recursive `Named(T) | Null` row it admits is routed
        // here too (#570 review: `reverse` over such an array read the packed buffer natively).
        Type::Object { sealed: true, .. } => Type::packed_sealed_elem(ty).is_some(),
        Type::Object { fields, sealed: false, .. } => fields.values().any(mentions_sealed),
        Type::Array(t) | Type::Iterator(t) | Type::Shared(t) | Type::Stream(t) | Type::Promise(t) => mentions_sealed(t),
        Type::Map { value: t, .. } => mentions_sealed(t),
        Type::FixedArray(ts) | Type::Union(ts) | Type::Opaque(_, ts) => ts.iter().any(mentions_sealed),
        Type::Function { params, ret, .. } => {
            params.iter().any(mentions_sealed) || mentions_sealed(ret)
        }
        _ => false,
    }
}

/// Generic stdlib combinators that cannot be native-specialized at a packed sealed element type and
/// are routed through the type-erased boxed fallback, which materializes the sealed value to its boxed
/// view at the argument boundary and re-coerces the result back.
///
/// `zip` is the only one left. Specialised over packed records, its body calls `take(a, n)` through the
/// erased generic `take`, and the tagged array that returns is then read by the specialised body as a
/// pointer-backed record array (a crash). `sort`, `reverse`, `unique`, `take`, `drop`, `filter`, `slice`
/// and `chunk` were listed for a packed inline layout that compiled code no longer builds; record arrays
/// are pointer-backed, and each of them specialises soundly (pinned in `integration_topics/arrays.rs`).
fn combinator_unsound_over_sealed(name: &str) -> bool {
    name == "zip"
}

/// Generic stdlib functions that MUTATE their receiver (arg0) IN PLACE through the runtime array it
/// points at — `push` (`lin_push` → `lin_array_push_tagged` / `lin_push_dyn`) and `set`
/// (`arr[idx] = item` → `lin_array_set`). For these the receiver value is the ACTUAL array the
/// caller observes afterwards; the mutation must hit THAT array, not a fresh copy. This matters when
/// the receiver is a container-stored array read (`obj[k]` / `m[k]`): its runtime representation is a
/// BOXED tagged array, but a packed-sealed (`push$Obj_…`) specialization would coerce/MATERIALIZE the
/// receiver to a fresh detached packed buffer (`sealed_array_project_owned` →`lin_sealed_array_alloc`),
/// so the push lands in the copy and is silently lost (the stored array stays empty). See
/// `receiver_mutator_over_boxed_indexed_array`. Projection-only combinators (`map`/`filter`/…) build
/// a NEW result and never write through arg0, so they are NOT listed.
fn is_receiver_inplace_mutator(name: &str) -> bool {
    matches!(name, "push" | "set")
}

/// A non-packed (boxed/AnyVal/union) array representation: the runtime value is a tagged `Object[]`/
/// dynamic array, NOT a contiguous packed-sealed buffer. Used to detect when an in-place-mutator
/// receiver would be MATERIALIZED (detached) by a packed-sealed specialization — `obj[k]` reads a
/// `AnyVal`/union value whose stored array must be mutated through the boxed path instead.
fn is_packed_sealed_array(ty: &Type) -> bool {
    Type::sealed_array_elem(ty).is_some()
}

/// True when this call is a RECEIVER-mutating in-place op (`push`/`set`) whose receiver (arg0) is a
/// CONTAINER INDEX READ (`obj[k]` / `m[k]`) that yields a BOXED tagged array (its type is NOT itself a
/// packed-sealed array). Coercing such a receiver into a packed-sealed param would MATERIALIZE a fresh
/// detached buffer and lose the mutation (the silent data-loss bug). When this fires, every packable-
/// sealed binding is rebound to the AnyVal wildcard so the call specializes at the boxed `$AnyVal`
/// representation (`lin_push_dyn` / `lin_array_set` mutating the REAL stored array) — the same path
/// that already makes the direct-`AnyVal`-receiver case correct.
fn receiver_mutator_over_boxed_indexed_array(name: &str, args: &[TypedExpr]) -> bool {
    if !is_receiver_inplace_mutator(name) {
        return false;
    }
    match args.first() {
        // The receiver must be a container index read. A plain local/param binding (`var arr: Pt[]`)
        // routes its own packed array correctly and MUST keep the packed fast path.
        // A recursive record's own array field (`t["kids"]`, `Array(Named("Tree"))`) is a field
        // read too, and its storage is not packed either (#714).
        Some(TypedExpr::Index { result_type, .. } | TypedExpr::FieldGet { result_type, .. }) => !is_packed_sealed_array(result_type),
        _ => false,
    }
}

/// `ty` names a recursive record through its cycle-breaking `Named` alias.
fn mentions_named(ty: &Type) -> bool {
    match ty {
        Type::Named(_) => true,
        Type::Array(t) => mentions_named(t),
        Type::Union(ts) => ts.iter().any(mentions_named),
        _ => false,
    }
}

/// A top-level generic function discovered in the module (or in an import).
struct GenericFn {
    name: String,
    /// The full `Function` TypedExpr (params/body/ret_type/captures/span).
    func: TypedExpr,
    /// For a generic imported from another module, the module path it came from. `None` for a
    /// generic defined in the module being lowered. Cross-module specializations clone the
    /// imported body into THIS module, but the body's free references (calls to the imported
    /// module's own siblings/intrinsics/imports) must be rewritten to resolve in the importer —
    /// see `rehome_imported_body`.
    origin: Option<String>,
}

/// Substitute quantified TypeVars throughout a type.
pub(crate) fn subst_type(ty: &Type, subs: &HashMap<u32, Type>) -> Type {
    match ty {
        Type::TypeVar(id) => subs
            .get(id)
            .cloned()
            .or_else(|| lin_check::widen::resolve_derived_tv(*id, |t| subs.get(&t).cloned()))
            .unwrap_or_else(|| ty.clone()),
        Type::Array(t) => Type::Array(Box::new(subst_type(t, subs))),
        Type::Iterator(t) => Type::Iterator(Box::new(subst_type(t, subs))),
        Type::Shared(t) => Type::Shared(Box::new(subst_type(t, subs))),
        Type::Stream(t) => Type::Stream(Box::new(subst_type(t, subs))),
        Type::Promise(t) => Type::Promise(Box::new(subst_type(t, subs))),
        Type::Opaque(n, ts) => Type::Opaque(n.clone(), ts.iter().map(|t| subst_type(t, subs)).collect()),
        Type::Map { key, value, .. } => Type::Map { key: Box::new(subst_type(key, subs)), value: Box::new(subst_type(value, subs)), name: None },
        Type::FixedArray(ts) => Type::FixedArray(ts.iter().map(|t| subst_type(t, subs)).collect()),
        Type::Union(ts) => {
            // Substituting a union's members can produce DUPLICATES or collapse to a single type.
            // The canonical case is `<T, D>(…): T | D` instantiated with `T = D` (e.g. `at(ints, i,
            // 0)` over `Int32[]` ⇒ both members `Int32`): naive substitution yields the DEGENERATE
            // `Union([Int32, Int32])`. A 2-member union is a BOXED (`ptr`) representation, but a
            // single concrete `Int32` is an unboxed scalar — so a degenerate union makes the spec
            // return a boxed union while its callers (and arms) read an `i32`, an ABI mismatch
            // codegen rejects. Flatten: dedup members and collapse a singleton to the bare type, so
            // `T | D` with `T = D = Int32` becomes `Int32` (exactly what a hand-written `(…): Int32`
            // would produce). Mirrors `Type::flatten_union` in lin-check.
            let mut flat: Vec<Type> = Vec::new();
            for t in ts {
                let st = subst_type(t, subs);
                match st {
                    Type::Union(inner) => {
                        for m in inner {
                            if !flat.contains(&m) {
                                flat.push(m);
                            }
                        }
                    }
                    other => {
                        if !flat.contains(&other) {
                            flat.push(other);
                        }
                    }
                }
            }
            if flat.len() == 1 {
                flat.into_iter().next().unwrap()
            } else {
                Type::Union(flat)
            }
        }
        Type::Object { fields, sealed, .. } => {
            let substituted: indexmap::IndexMap<String, Type> =
                fields.iter().map(|(k, v)| (k.clone(), subst_type(v, subs))).collect();
            // A literal type left unsealed because a field was a hidden record parameter is the packed
            // record once the parameter has its instance.
            if !*sealed && fields.values().any(|f| lin_check::compat::record_bound_of(f).is_some()) {
                Type::object_sealing(substituted)
            } else {
                Type::Object { fields: substituted, sealed: *sealed, name: None }
            }
        }
        Type::Function { params, ret, required, lset, opaque } => Type::Function {
            params: params.iter().map(|p| subst_type(p, subs)).collect(),
            ret: Box::new(subst_type(ret, subs)),
            required: *required,
            lset: lset.clone(),
            opaque: *opaque,
        },
        _ => ty.clone(),
    }
}

/// PERFORMANCE.md § Nullable records for a type argument: a binding `T = Named("Node") | Null` (a recursive record's
/// self-reference field, e.g. `<T>(r: { "next": T }): T` called with a `Node`) is unrolled one level
/// to `{ ..Node.. } | Null`, the type the checker gives the same field read in non-generic code.
/// Left as `Named | Null`, the specialized body read the field off its (boxed) record parameter as a
/// boxed union and returned that box where the caller expects the raw nullable `*sealed Node`
/// (#566). Resolved through the record-alias registry (`Type::nullable_record_fields`); an alias it
/// does not know is left as it is.
fn unroll_named_nullable_binding(ty: &Type) -> Type {
    if !lin_check::classify::is_named_nullable_union(ty) {
        return ty.clone();
    }
    // `nullable_record_fields` resolves the first `Named` member only; applying its fields to a second
    // one would read it at the wrong layout.
    if matches!(ty, Type::Union(ms) if ms.iter().filter(|m| matches!(m, Type::Named(_))).count() != 1) {
        return ty.clone();
    }
    let (Type::Union(ms), Some(fields)) = (ty, Type::nullable_record_fields(ty)) else { return ty.clone() };
    Type::Union(
        ms.iter()
            .map(|m| match m {
                Type::Named(n) => Type::Object { fields: fields.clone(), sealed: true, name: Some(n.clone()) },
                other => other.clone(),
            })
            .collect(),
    )
}

/// A binding that is the bare cycle-breaking `Named(n)` of a recursive packed record (the `T` of
/// `iterOf(t["kids"])` over a `Tree[]` field) is that record: specialise at its sealed layout,
/// which is what the value is (`conv::boundary`). Left `Named`, the spec's `T`-typed reads and
/// returns took no reference and skipped the closure-ABI box, so the elements an `iterOf` copied
/// out were freed with the source array (#737).
fn unroll_named_record_binding(ty: &Type) -> Type {
    let Type::Named(n) = ty else { return ty.clone() };
    let Some(fields) = Type::named_record_fields(n) else { return ty.clone() };
    let resolved = Type::Object { fields, sealed: true, name: Some(n.clone()) };
    if crate::lower::is_sealed_scalar_repr(&resolved) { resolved } else { ty.clone() }
}

/// Rewrite every LEFTOVER/UNSOLVED inference `TypeVar` mentioned in `ty` (an id `< GENERIC_TV_BASE`,
/// i.e. a fresh checker inference var that never got solved, e.g. `TypeVar(44)`) to the `u32::MAX`
/// AnyVal wildcard. The existing AnyVal wildcard (`u32::MAX`) is already a wildcard and is preserved.
///
/// A quantified generic param id (`>= GENERIC_TV_BASE`, `!= u32::MAX`) is deliberately LEFT
/// UNTOUCHED: a binding that still mentions one means the generic is genuinely unconstrained at
/// this call (e.g. `val mk = <T>(): T => 0; mk()`), which must keep producing the clean
/// "cannot infer a concrete type" diagnostic rather than silently erasing to AnyVal.
///
/// Why erase the leftover inference vars: keying a specialization on a bare unsolved `TypeVar(44)`
/// mints a garbage `$T44` monomorph that reads/allocates the backing array at a bogus element type
/// (Gap 2 — runtime capacity overflow / heap corruption). Erasing to the AnyVal wildcard yields a
/// tagged `$AnyVal` monomorph whose element representation is the uniform tagged value — correct and
/// safe. A concrete type (Int32, String, Object, …) is left untouched, so a real `Int32[]` argument
/// still produces the flat `$Int32` specialization.
fn erase_nonconcrete_typevars(ty: &Type) -> Type {
    match ty {
        // KEEP: leftover/unsolved inference var (below the quantified-generic range): erase to AnyVal
        // so the specialization uses the safe uniform tagged repr rather than a bogus concrete type.
        Type::TypeVar(id) if *id < GENERIC_TV_BASE => Type::TypeVar(u32::MAX),
        // KEEP: a `Never` binding is a DEGENERATE empty-collection element pin (`[]` literal flowing
        // into a generic param fixes `T = Never`), carrying no usable runtime representation — just like
        // an unbound inference var. A native specialization keyed on `Never` (e.g. `push$Never`)
        // emits a malformed call (an `i8`/`ptr` element slot that mismatches the boxed value the
        // empty array actually stores). Erase it to the `AnyVal` wildcard so the call monomorphizes at
        // the DYNAMIC `$AnyVal` representation (`lin_push_dyn` / tagged buffer) — the same path a bare
        // `AnyVal` element takes. Surfaced by generic `shared([])`: the empty payload binds the
        // `Shared<T>` element to `Never`, then a later `push` inside `withLock` specializes on it.
        Type::Never => Type::TypeVar(u32::MAX),
        // AnyVal wildcard, or a quantified generic param: leave as-is.
        Type::TypeVar(_) => ty.clone(),
        Type::Array(t) => Type::Array(Box::new(erase_nonconcrete_typevars(t))),
        Type::Iterator(t) => Type::Iterator(Box::new(erase_nonconcrete_typevars(t))),
        Type::Shared(t) => Type::Shared(Box::new(erase_nonconcrete_typevars(t))),
        Type::Stream(t) => Type::Stream(Box::new(erase_nonconcrete_typevars(t))),
        Type::Promise(t) => Type::Promise(Box::new(erase_nonconcrete_typevars(t))),
        Type::Opaque(n, ts) => Type::Opaque(n.clone(), ts.iter().map(erase_nonconcrete_typevars).collect()),
        Type::Map { key, value, .. } => Type::Map { key: Box::new(erase_nonconcrete_typevars(key)), value: Box::new(erase_nonconcrete_typevars(value)), name: None },
        Type::FixedArray(ts) => {
            Type::FixedArray(ts.iter().map(erase_nonconcrete_typevars).collect())
        }
        Type::Union(ts) => Type::Union(ts.iter().map(erase_nonconcrete_typevars).collect()),
        Type::Object { fields, sealed, .. } => Type::Object {
            fields: fields.iter().map(|(k, v)| (k.clone(), erase_nonconcrete_typevars(v))).collect(),
            sealed: *sealed,
            name: None,
        },
        Type::Function { params, ret, required, lset, opaque } => Type::Function {
            params: params.iter().map(erase_nonconcrete_typevars).collect(),
            ret: Box::new(erase_nonconcrete_typevars(ret)),
            required: *required,
            lset: lset.clone(),
            opaque: *opaque,
        },
        _ => ty.clone(),
    }
}

/// Unify a generic `pattern` type against a concrete `actual` type, accumulating
/// `TypeVar id -> concrete` bindings. Only quantified ids (≥ base) are recorded.
pub(crate) fn collect_subs(pattern: &Type, actual: &Type, subs: &mut HashMap<u32, Type>) {
    match (pattern, actual) {
        (Type::TypeVar(id), t) if *id >= GENERIC_TV_BASE && *id != u32::MAX => {
            // Within one unification the later binding wins (a `T | Null` is never narrowed back):
            // the checker's rule, shared via `compat::rebind_type_var` so the passes cannot drift.
            let next = lin_check::compat::rebind_type_var(subs.get(id), t);
            subs.insert(*id, next);
        }
        (Type::Array(p), Type::Array(a)) => collect_subs(p, a, subs),
        (Type::Array(p), Type::FixedArray(ats)) => {
            for a in ats { collect_subs(p, a, subs); }
        }
        // Positional tuple unification (`[String, T]` vs `[String, Int32]`) — the type parameter is
        // nested inside a fixed-array (tuple) shape, as in `fromEntries(pairs: [String, T][])`.
        // Mirrors the `FixedArray` arm in lin-check's `collect_type_subs`.
        (Type::FixedArray(ps), Type::FixedArray(ats)) => {
            for (p, a) in ps.iter().zip(ats.iter()) { collect_subs(p, a, subs); }
        }
        // A generic `T[]` (or `Iterator<T>`) param unified against an `AnyVal` value (the MAX
        // wildcard) — e.g. a stdlib fn calling a sibling generic on its own `AnyVal` param. Bind
        // the element TypeVar(s) to the AnyVal wildcard so the specialization is keyed at the
        // tagged `$AnyVal` representation rather than left unbound (Gap 1, mirrors lin-check's
        // `collect_type_subs`).
        (Type::Array(p), Type::TypeVar(id)) if *id == u32::MAX => {
            collect_subs(p, &Type::TypeVar(u32::MAX), subs)
        }
        (Type::Iterator(p), Type::TypeVar(id)) if *id == u32::MAX => {
            collect_subs(p, &Type::TypeVar(u32::MAX), subs)
        }
        // An `Iterable`-shaped generic param `T[]` is routinely applied to a runtime ITERATOR
        // (e.g. `range(0,n)` returns `Iterator<Int32>`, then `.map(…)` whose param is `arr: T[]`).
        // The element type is what a specialization keys on, so cross-unify the element through the
        // Array↔Iterator boundary — without this, `T` is left unbound and `map`/`filter`/`reduce`
        // over a `range(...)` would specialize at a fresh `TypeVar` (the boxed path) instead of Int32.
        (Type::Array(p), Type::Iterator(a)) => collect_subs(p, a, subs),
        (Type::Iterator(p), Type::Array(a)) => collect_subs(p, a, subs),
        (Type::Iterator(p), Type::FixedArray(ats)) => {
            for a in ats { collect_subs(p, a, subs); }
        }
        (Type::Iterator(p), Type::Iterator(a)) => collect_subs(p, a, subs),
        (Type::Shared(p), Type::Shared(a)) => collect_subs(p, a, subs),
        (Type::Stream(p), Type::Stream(a)) => collect_subs(p, a, subs),
        (Type::Promise(p), Type::Promise(a)) => collect_subs(p, a, subs),
        (Type::Opaque(pn, ps), Type::Opaque(an, as_)) if pn == an => {
            for (p, a) in ps.iter().zip(as_.iter()) { collect_subs(p, a, subs); }
        }
        // An index-signature map param `{ String: T }` unified against a concrete `{ String: A }`
        // value (or the `AnyVal` wildcard): recover the element TypeVar from the value type, exactly
        // like the `Array`/`Iterator` element cases above.
        (Type::Map { key: pk, value: pv, .. }, Type::Map { key: ak, value: av, .. }) => {
            collect_subs(pk, ak, subs);
            // A SELF-recursive map alias (`type Tree = { String: Tree }`) stores its value type as
            // the cycle-breaking opaque `Named("Tree")`. Binding the value TypeVar to that opaque
            // name leaves the specialization's `Named | Null` reads classified as a raw nullable
            // sealed pointer (the IR has no type env to tell a map alias from a record alias).
            // The map alias IS its own value type, so bind to the (named) map itself: the same
            // one-level unroll the checker does for an index read.
            if let Some(unrolled) = actual.unrolled_self_map_value() {
                collect_subs(pv, &unrolled, subs);
                return;
            }
            collect_subs(pv, av, subs);
        }
        (Type::Map { value: p, .. }, Type::TypeVar(id)) if *id == u32::MAX => {
            collect_subs(p, &Type::TypeVar(u32::MAX), subs)
        }
        (Type::Object { fields: pf, .. }, Type::Object { fields: af, .. }) => {
            for (k, pv) in pf {
                if let Some(av) = af.get(k) { collect_subs(pv, av, subs); }
            }
        }
        (Type::Function { params: pp, ret: pr, .. }, Type::Function { params: ap, ret: ar, .. }) => {
            for (p, a) in pp.iter().zip(ap.iter()) { collect_subs(p, a, subs); }
            collect_subs(pr, ar, subs);
        }
        // A generic union-typed param (e.g. `Res<T, E> = {..T} | {..E}`) unified against a
        // concrete union argument. The type checker resolves the call, but the monomorphizer must
        // also recover the type-args from the call site or it fails to specialize. Mirror the
        // object/array recursion by walking INTO the union members. Without this, a type parameter
        // that appears ONLY inside a union member is left unbound.
        //
        // Two distinct shapes share this arm:
        //   1. STRUCTURAL members (objects/arrays/…), e.g. `Res<T,E>` = two record arms keyed by a
        //      `"type"` discriminant — each pattern member must bind against the structurally
        //      CORRESPONDING actual member, not an arbitrary one (`best_union_match`).
        //   2. A bare quantified TypeVar member, e.g. `T | Null` — `T` should absorb the ENTIRE
        //      remaining actual union (`Int32 | String`), not a single member of it.
        (Type::Union(pts), Type::Union(ats)) => {
            for pt in pts {
                if matches!(pt, Type::TypeVar(id) if *id >= GENERIC_TV_BASE && *id != u32::MAX) {
                    // Case 2: bind the bare var to the union of actual members that no concrete
                    // (non-var) pattern member matches structurally — i.e. the "leftover" arms.
                    let leftover: Vec<Type> = ats
                        .iter()
                        .filter(|at| {
                            !pts.iter().any(|other| {
                                !std::ptr::eq(other, pt)
                                    && !matches!(other, Type::TypeVar(_))
                                    && (union_shape_score(other, at) > 0
                                        // An identical concrete member (`Null` in `T | Null`
                                        // vs `X | Null`, `String` in `T | String`) cancels, so
                                        // `T` binds `X` (#195, ADR-017; mirrors the checker's
                                        // `collect_type_subs`).
                                        || (!mentions_generic_tv(other) && other == *at))
                            })
                        })
                        .cloned()
                        .collect();
                    let bound = match leftover.len() {
                        0 => Type::Union(ats.clone()),
                        1 => leftover.into_iter().next().unwrap(),
                        _ => Type::Union(leftover),
                    };
                    // Only record a binding when it adds CONCRETE information. If the leftover is
                    // (or still mentions) the same generic var — e.g. the return union `S | Error`
                    // was passed unsubstituted as the call-site `result_type`, so `S` would bind to
                    // itself — leave it unbound. A self-/generic-binding makes `fully_concrete`
                    // false and spuriously trips the "cannot infer" error for a param whose value
                    // is genuinely determined elsewhere (or legitimately erased to `$AnyVal`).
                    if !mentions_generic_tv(&bound) {
                        // Same rule as the plain TypeVar arm (the checker rebinds here too); the
                        // expected-result seed goes through `seed_subs`, which never overrides.
                        if let Type::TypeVar(id) = pt {
                            let next = lin_check::compat::rebind_type_var(subs.get(id), &bound);
                            subs.insert(*id, next);
                        }
                    }
                } else if let Some(at) = best_union_match(pt, ats) {
                    // Case 1: structural pattern member → best-matching actual member.
                    collect_subs(pt, at, subs);
                }
            }
        }
        // A generic union param unified against a single concrete member (a narrowed value, or a
        // record literal that only inhabits one arm). Recurse against each pattern member; only the
        // structurally-matching one will bind anything, the rest are inert.
        (Type::Union(pts), actual) => {
            for pt in pts {
                collect_subs(pt, actual, subs);
            }
        }
        _ => {}
    }
}

/// Pick the actual union member that best matches a generic pattern member, so the type vars are
/// bound against the structurally-corresponding arm rather than an arbitrary one. Prefers an exact
/// `union_shape_score` winner (e.g. matching `StrLit` discriminants like `"type": "success"`).
fn best_union_match<'a>(pattern: &Type, actuals: &'a [Type]) -> Option<&'a Type> {
    actuals
        .iter()
        .max_by_key(|a| union_shape_score(pattern, a))
}

/// A heuristic structural-overlap score between a pattern member and a candidate actual member.
/// Higher means a better match. Counts object fields present in both, with a strong bonus when a
/// shared field's pattern type is a concrete `StrLit` that equals the actual's (the discriminant
/// case, e.g. `"type": "success"` vs `"type": "failure"`).
fn union_shape_score(pattern: &Type, actual: &Type) -> i64 {
    match (pattern, actual) {
        (Type::Object { fields: pf, .. }, Type::Object { fields: af, .. }) => {
            let mut score = 0i64;
            for (k, pv) in pf {
                if let Some(av) = af.get(k) {
                    score += 1;
                    match (pv, av) {
                        (Type::StrLit(a), Type::StrLit(b)) if a == b => score += 100,
                        (Type::StrLit(_), Type::StrLit(_)) => score -= 100,
                        _ => {}
                    }
                }
            }
            score
        }
        (Type::Array(p), Type::Array(a)) | (Type::Iterator(p), Type::Iterator(a)) => {
            union_shape_score(p, a)
        }
        _ => 0,
    }
}

/// Render a concrete type into a short, identifier-safe suffix for specialization names.
fn mangle_type(ty: &Type) -> String {
    match ty {
        Type::Null => "Null".into(),
        Type::Bool => "Bool".into(),
        Type::Int8 => "Int8".into(),
        Type::Int16 => "Int16".into(),
        Type::Int32 => "Int32".into(),
        Type::Int64 => "Int64".into(),
        Type::UInt8 => "UInt8".into(),
        Type::UInt16 => "UInt16".into(),
        Type::UInt32 => "UInt32".into(),
        Type::UInt64 => "UInt64".into(),
        Type::Float32 => "Float32".into(),
        Type::Float64 => "Float64".into(),
        Type::Str => "String".into(),
        Type::StrLit(_) => "String".into(),
        Type::Array(t) => format!("Arr_{}", mangle_type(t)),
        Type::Iterator(t) => format!("Iter_{}", mangle_type(t)),
        Type::Stream(t) => format!("Stream_{}", mangle_type(t)),
        Type::Promise(t) => format!("Promise_{}", mangle_type(t)),
        Type::Opaque(n, ts) if !ts.is_empty() => {
            // The full declaration id (`Name@<hex module tag>`), so two same-named opaque types
            // from different modules cannot mint the same specialization name. The name is
            // length-prefixed and the tag is hex (no `_`), so `Opq<len>_<name>_<tag>_<args>`
            // decodes one way only.
            let (name, tag) = n.split_once('@').unwrap_or((n.as_str(), ""));
            format!("Opq{}_{}_{}_{}", name.len(), name, tag, ts.iter().map(mangle_type).collect::<Vec<_>>().join("_"))
        }
        // Object records must mangle by SHAPE, not collapse to a single `Object`. Two distinct
        // record types instantiated at the same generic param (e.g. `push(Route[], route)` and
        // `push(Leg[], leg)`) would otherwise both produce `push$Object` — a SYMBOL COLLISION:
        // the monomorphizer mints two distinct specializations (keyed by `instantiation_key`,
        // which distinguishes them) but assigns them the SAME name, so codegen emits two function
        // bodies under one symbol and the second is unreachable. A `push(Leg)` call then runs the
        // `push(Route)` body — for a record-array field (`legs: Leg[]`) the Route body reads the
        // Leg struct's scalar `d` field as an array pointer and crashes (misaligned-pointer deref).
        // Include each field's name and recursively-mangled type so structurally-distinct records
        // get distinct names. Field order is the declaration `IndexMap` order (canonical, ADR Stage
        // 0.5), so identical shapes still collapse to one specialization.
        //
        // The `sealed` flag MUST be part of the name (F1): a sealed record is a packed struct, an
        // unsealed one is a boxed `LinObject` — physically different layouts. `instantiation_key`
        // keys on `format!("{:?}", t)`, which (via derived `Debug`) DOES include `sealed`, so a
        // generic instantiated once at a sealed record and once at a structurally-identical unsealed
        // one mints TWO specializations. If the name dropped `sealed` they would collide under one
        // symbol — the second body unreachable, the surviving body reading the other layout (a
        // misaligned-pointer crash). So the dedup key and the symbol name must agree about `sealed`:
        // distinct key ⇒ distinct name. Identical-shape-and-seal records still collapse to one.
        Type::Object { fields, sealed, .. } => {
            let mut s = String::from(if *sealed { "SObj" } else { "Obj" });
            for (k, fty) in fields.iter() {
                s.push('_');
                s.push_str(k);
                s.push('_');
                s.push_str(&mangle_type(fty));
            }
            s
        }
        Type::Union(_) => "Union".into(),
        Type::Function { .. } => "Fn".into(),
        // The `u32::MAX` AnyVal wildcard (an erased non-concrete type-arg) mangles to `AnyVal`, so a
        // type-erased specialization is named `name$AnyVal` rather than `name$T4294967295`.
        Type::TypeVar(id) if *id == u32::MAX => "AnyVal".into(),
        Type::TypeVar(id) => format!("T{}", id),
        _ => "X".into(),
    }
}

/// Build the specialization symbol name, e.g. `identity$Int32`. The key combines the type-param
/// ids deterministically (sorted) so identical instantiations collapse to one specialization.
fn specialization_name(base: &str, subs: &HashMap<u32, Type>) -> String {
    let mut ids: Vec<u32> = subs.keys().copied().collect();
    ids.sort_unstable();
    let parts: Vec<String> = ids.iter().map(|id| mangle_type(&subs[id])).collect();
    format!("{}${}", base, parts.join("_"))
}

/// Canonical hashable key for a specialization: generic slot + sorted concrete type args + optional
/// callback-devirt identity.
type SpecKey = (usize, Vec<(u32, String)>, Option<CallbackDevirt>);

// ---------------------------------------------------------------------------
// D3 anon-layout specialization (Stage 1)
// ---------------------------------------------------------------------------

/// True if `ty` is an ANONYMOUS structural parameter type — an `Object { sealed: false }` shape
/// written inline in a parameter annotation. Named records resolve to a SEALED type and are NOT
/// in scope here; they already share via §5.9.1 projection. This is the per-parameter axis of D3:
/// a direct call with a wider concrete sealed record is monomorphised per concrete layout so the
/// parameter reads/writes at the CALLER's offsets — preserving sharing, no copy.
fn is_anon_struct_param(ty: &Type) -> bool {
    matches!(ty, Type::Object { sealed: false, fields, .. } if !fields.is_empty())
}

/// A top-level function with at least one anonymous structural parameter that qualifies for
/// per-layout specialisation.
struct AnonFn {
    name: String,
    func: TypedExpr,
    /// The origin's overload symbol, when the export is one member of an overloaded name.
    symbol: Option<String>,
    /// Set when this function was imported from another module (the origin module path). Used to
    /// re-home the cloned body into the importing module's slot space, exactly like cross-module
    /// generic specializations.
    origin: Option<String>,
}

/// Canonical hashable key for an anon-layout specialisation: function slot + per-(param-index,
/// concrete-arg-type-debug-string) pairs, sorted by param index.
type AnonLayoutKey = (usize, Vec<(usize, String)>);

fn anon_layout_key(fn_slot: usize, layouts: &[(usize, &Type)]) -> AnonLayoutKey {
    let mut pairs: Vec<(usize, String)> = layouts
        .iter()
        .map(|(i, t)| (*i, format!("{:?}", t.erase_lambda_sets())))
        .collect();
    pairs.sort_by_key(|(i, _)| *i);
    (fn_slot, pairs)
}

struct AnonSpecInfo {
    fn_slot: usize,
    slot: usize,
    name: String,
    /// Per-param-index concrete type substituted for the anon param.
    layouts: Vec<(usize, Type)>,
}

/// Substitute an anonymous-structural type (`Object { sealed: false, fields: X }`) appearing in
/// `ty` with its concrete counterpart from `anon_subs`, keyed by the anon type's debug string.
/// Unlike `subst_type` which handles TypeVar ids, this handles direct object-type substitutions.
fn subst_anon_type(ty: &Type, anon_subs: &HashMap<String, Type>) -> Type {
    // Check if this exact type is a registered anon param type.
    if matches!(ty, Type::Object { name: None, .. }) {
        let key = format!("{:?}", ty.erase_lambda_sets());
        if let Some(concrete) = anon_subs.get(&key) {
            return concrete.clone();
        }
    }
    // Recurse structurally.
    match ty {
        Type::Array(t) => Type::Array(Box::new(subst_anon_type(t, anon_subs))),
        Type::Iterator(t) => Type::Iterator(Box::new(subst_anon_type(t, anon_subs))),
        Type::Shared(t) => Type::Shared(Box::new(subst_anon_type(t, anon_subs))),
        Type::Stream(t) => Type::Stream(Box::new(subst_anon_type(t, anon_subs))),
        Type::Promise(t) => Type::Promise(Box::new(subst_anon_type(t, anon_subs))),
        Type::Opaque(n, ts) => Type::Opaque(n.clone(), ts.iter().map(|t| subst_anon_type(t, anon_subs)).collect()),
        Type::Map { key, value, .. } => Type::Map { key: Box::new(subst_anon_type(key, anon_subs)), value: Box::new(subst_anon_type(value, anon_subs)), name: None },
        Type::FixedArray(ts) => Type::FixedArray(ts.iter().map(|t| subst_anon_type(t, anon_subs)).collect()),
        Type::Union(ts) => Type::Union(ts.iter().map(|t| subst_anon_type(t, anon_subs)).collect()),
        Type::Object { fields, sealed, .. } => Type::Object {
            fields: fields.iter().map(|(k, v)| (k.clone(), subst_anon_type(v, anon_subs))).collect(),
            sealed: *sealed,
            name: None,
        },
        Type::Function { params, ret, required, lset, opaque } => Type::Function {
            params: params.iter().map(|p| subst_anon_type(p, anon_subs)).collect(),
            ret: Box::new(subst_anon_type(ret, anon_subs)),
            required: *required,
            lset: lset.clone(),
            opaque: *opaque,
        },
        _ => ty.clone(),
    }
}

/// The substitution an anon-layout specialisation applies to its cloned body.
struct AnonSubst {
    /// Anon param type (debug string) -> concrete layout, for every type mentioning it. A type
    /// shared by params bound to DIFFERENT layouts (`(x: { "b": Int32 }, y: { "b": Int32 })` called
    /// with `{ "b", "a" }` and `{ "c", "b" }`) is ambiguous and left out (#560): there only the
    /// params themselves (`by_slot`) take their own layouts.
    by_key: HashMap<String, Type>,
    /// Anon param slot -> (its declared type's key, its own layout), per position, so params of the
    /// same type never collide (#560). A param that is not specialised maps to its declared type.
    by_slot: HashMap<usize, (String, Type)>,
    /// Slots bound inside the function (params, inner vals, closures' params). A call through any
    /// OTHER slot names a module-level function, compiled at its declared signature.
    locals: HashSet<usize>,
    /// Intrinsic slots: their codegen dispatches on the argument types, so their call results follow
    /// the substitution like any other node.
    intrinsics: HashSet<usize>,
    /// Slots that keep their DECLARED type: the spec's non-layout params, and the closures (and
    /// their params and `val` aliases) that escape the body (`freeze_escaping_closures`, #724).
    fixed: HashSet<usize>,
    /// The escaping closure literals ([`closure_key`]): their signatures stay declared.
    frozen_fns: HashSet<(u32, u32, u32)>,
}

fn anon_key(ty: &Type) -> String {
    format!("{:?}", ty.erase_lambda_sets())
}

impl AnonSubst {
    fn new(func: &TypedExpr, layouts: &[(usize, Type)], intrinsics: HashSet<usize>) -> Self {
        let mut by_slot = HashMap::new();
        let mut per_key: HashMap<String, Vec<Type>> = HashMap::new();
        if let TypedExpr::Function { params, .. } = func {
            for (i, p) in params.iter().enumerate() {
                if !is_anon_struct_param(&p.ty) {
                    continue;
                }
                let key = anon_key(&p.ty);
                let concrete = layouts.iter().find(|(li, _)| *li == i).map_or_else(|| p.ty.clone(), |(_, t)| t.clone());
                per_key.entry(key.clone()).or_default().push(concrete.clone());
                by_slot.insert(p.slot, (key, concrete));
            }
        }
        let mut by_key: HashMap<String, Type> = per_key
            .into_iter()
            .filter_map(|(k, ts)| {
                let first = anon_key(&ts[0]);
                (first != k && ts.iter().all(|t| anon_key(t) == first)).then(|| (k, ts[0].clone()))
            })
            .collect();
        if let TypedExpr::Function { params, .. } = func {
            for p in params {
                if let Some(concrete) = by_key.get(&anon_key(&p.ty)).cloned() {
                    if let Type::Object { fields, .. } = &p.ty {
                        let twin = Type::Object { fields: fields.clone(), sealed: true, name: None };
                        by_key.entry(anon_key(&twin)).or_insert(concrete);
                    }
                }
            }
        }
        let mut locals = HashSet::new();
        collect_local_slots(func, &mut locals);
        AnonSubst { by_key, by_slot, locals, intrinsics, fixed: HashSet::new(), frozen_fns: HashSet::new() }
    }

    fn ty(&self, ty: &Type) -> Type {
        subst_anon_type(ty, &self.by_key)
    }

    /// The type of a reference to `slot`: an anon param read at its declared type takes its own
    /// layout; anything else takes the keyed substitution.
    fn slot_ty(&self, slot: usize, ty: &Type) -> Type {
        if self.fixed.contains(&slot) {
            return ty.clone();
        }
        match self.by_slot.get(&slot) {
            Some((key, concrete)) if anon_key(ty) == *key => concrete.clone(),
            _ => self.ty(ty),
        }
    }

    fn changes(&self, ty: &Type) -> bool {
        anon_key(&self.ty(ty)) != anon_key(ty)
    }

    /// A plain keyed substitution (a pattern's literal), with no params in scope.
    fn keyed(by_key: &HashMap<String, Type>) -> Self {
        AnonSubst {
            by_key: by_key.clone(),
            by_slot: HashMap::new(),
            locals: HashSet::new(),
            intrinsics: HashSet::new(),
            fixed: HashSet::new(),
            frozen_fns: HashSet::new(),
        }
    }
}

fn is_record_or_array(ty: &Type) -> bool {
    matches!(ty, Type::Object { .. } | Type::Array(_))
}

fn collect_record_stores(e: &TypedExpr, s: &AnonSubst, out: &mut Vec<(usize, TypedExpr)>) {
    match e {
        TypedExpr::LocalSet { slot, value, .. } if is_record_or_array(&value.ty()) => out.push((*slot, (**value).clone())),
        TypedExpr::IndexSet { object, value, .. } if is_record_or_array(&value.ty()) => {
            if let TypedExpr::LocalGet { slot, .. } = object.as_ref() {
                out.push((*slot, (**value).clone()));
            }
        }
        TypedExpr::Call { func, args, .. } => {
            if let (TypedExpr::LocalGet { .. }, Some(TypedExpr::LocalGet { slot, ty, .. })) = (func.as_ref(), args.first()) {
                if s.changes(ty) {
                    for a in &args[1..] {
                        if is_record_or_array(&a.ty()) {
                            out.push((*slot, a.clone()));
                        }
                    }
                }
            }
        }
        _ => {}
    }
    for_each_child(e, &mut |c| collect_record_stores(c, s, out));
}

/// True when the value of `e`, at its anon-typed positions, is one of the anon params in `params`:
/// directly, through a `val` alias, merged from such values by `if`/`match`, wrapped in an array or
/// record literal or a closure, or the result of a call it is passed to. Only then does an
/// anon-layout specialisation RETURN the caller's packed layout (`anon_spec_ret`). A freshly built
/// value (`{ ...o, "b": 1 }`) is returned at the declared type, with no packed round trip.
fn anon_result_from_params(e: &TypedExpr, params: &mut HashSet<usize>, s: &AnonSubst, cx: &mut AnonRetCx<'_>) -> bool {
    match e {
        TypedExpr::LocalGet { slot, .. } => params.contains(slot),
        TypedExpr::Block { stmts, expr, .. } => {
            let mut stores = Vec::new();
            collect_record_stores(e, s, &mut stores);
            for st in stmts {
                if let TypedStmt::Val { slot, value, .. } = st {
                    if anon_result_from_params(value, params, s, cx)
                        && stores.iter().filter(|(t, _)| t == slot).all(|(_, v)| anon_result_from_params(v, params, s, cx))
                    {
                        params.insert(*slot);
                    } else if anon_fresh_record(value, cx) {
                        cx.fresh.insert(*slot);
                    }
                }
            }
            anon_result_from_params(expr, params, s, cx)
        }
        TypedExpr::If { then_br, else_br, .. } => anon_result_from_arms([then_br.as_ref(), else_br.as_ref()], params, s, cx),
        TypedExpr::Match { arms, .. } => !arms.is_empty() && anon_result_from_arms(arms.iter().map(|a| &a.body), params, s, cx),
        TypedExpr::MakeArray { elements, spreads, .. } => spreads.is_empty() && !elements.is_empty() && anon_result_from_arms(elements.iter(), params, s, cx),
        TypedExpr::MakeObject { fields, spreads, computed_fields, .. } => {
            spreads.is_empty()
                && computed_fields.is_empty()
                && fields.iter().any(|(_, v)| s.changes(&v.ty()))
                && fields.iter().all(|(_, v)| !s.changes(&v.ty()) || anon_result_from_params(v, params, s, cx))
        }
        // A returned closure returns at its declared type (`freeze_escaping_closures`).
        TypedExpr::Function { .. } => false,
        // A call is param-derived only when it is re-specialised at the layouts of param-derived
        // arguments and that specialisation's own result is packed (#724): `k(o, { "b": 9 })`
        // returning its unspecialised second param is a plain `{ "b": Int32 }`, not `o`'s layout.
        TypedExpr::Call { func, args, result_type, partial: false, .. } => {
            let TypedExpr::LocalGet { slot, .. } = func.as_ref() else { return false };
            anon_call_result_packed(*slot, args, result_type, params, s, cx)
        }
        TypedExpr::Coerce { expr, .. } => anon_result_from_params(expr, params, s, cx),
        _ => false,
    }
}

/// A freshly built record literal: nothing else holds it, so converting it to the layout of a caller's record
/// it is joined with (an `if` / `match` arm, an array element) copies nothing anyone can observe. It
/// carries only the fields it was written with: the layout's others are absent (`project_fields`).
fn anon_fresh_record(e: &TypedExpr, cx: &AnonRetCx<'_>) -> bool {
    match e {
        TypedExpr::MakeObject { spreads, computed_fields, .. } => spreads.is_empty() && computed_fields.is_empty(),
        TypedExpr::LocalGet { slot, .. } => cx.fresh.contains(slot),
        TypedExpr::Coerce { expr, .. } => anon_fresh_record(expr, cx),
        TypedExpr::Block { expr, .. } => anon_fresh_record(expr, cx),
        _ => false,
    }
}

/// The arms of a join (`if` / `match` arms, array elements) all hold the caller's record or a fresh one,
/// and at least one holds the caller's record.
fn anon_result_from_arms<'e>(
    arms: impl IntoIterator<Item = &'e TypedExpr>,
    params: &mut HashSet<usize>,
    s: &AnonSubst,
    cx: &mut AnonRetCx<'_>,
) -> bool {
    let mut any_param = false;
    let mut all_ok = true;
    for arm in arms {
        if anon_result_from_params(arm, params, s, cx) {
            any_param = true;
        } else if !anon_fresh_record(arm, cx) {
            all_ok = false;
        } else {
            cx.partial = true;
        }
    }
    any_param && all_ok
}

/// What [`anon_result_from_params`] needs to follow a call into the callee it re-specialises: the
/// anon-param functions by slot (in the importer's slot space), the imported modules (a re-homed
/// callee's body still uses its origin module's slots), and the specialisations being analysed.
struct AnonRetCx<'a> {
    anon_fns: &'a HashMap<usize, AnonFn>,
    imports: &'a HashMap<String, TypedModule>,
    generics: &'a HashMap<usize, GenericFn>,
    aliases: &'a HashMap<usize, usize>,
    /// The slot space of the body being analysed: `None` for the importer, `Some(path)` for an
    /// imported function's (not yet re-homed) body.
    origin: Option<String>,
    /// (slot space, callee slot, layout key) of every specialisation on the analysis stack. A call
    /// back into one of them (recursion) is assumed packed: it is the same specialisation.
    stack: Vec<(Option<String>, AnonLayoutKey)>,
    /// Slots bound to a fresh record literal in the body being analysed (`val z: { "b": Int32 } = { "b": 3 }`).
    fresh: HashSet<usize>,
    /// A fresh record was joined with the caller's: the result may carry fewer fields than its layout names.
    partial: bool,
}

impl<'a> AnonRetCx<'a> {
    fn new(state: &'a MonoState<'_>) -> Self {
        AnonRetCx {
            anon_fns: &state.anon_fns,
            imports: state.imports,
            generics: &state.generics,
            aliases: &state.aliases,
            origin: None,
            stack: Vec::new(),
            fresh: HashSet::new(),
            partial: false,
        }
    }

    /// The generic function a call through `slot` names (directly or through a `val` alias), in
    /// the importer's slot space only.
    fn generic(&self, slot: usize) -> Option<&'a TypedExpr> {
        if self.origin.is_some() {
            return None;
        }
        let g = if self.generics.contains_key(&slot) { slot } else { *self.aliases.get(&slot)? };
        self.generics.get(&g).map(|g| &g.func)
    }

    /// The anon-param function a call through `slot` names in the current slot space, and the slot
    /// space of its body.
    fn callee(&self, slot: usize) -> Option<(&'a TypedExpr, Option<String>)> {
        match &self.origin {
            None => self.anon_fns.get(&slot).map(|af| (&af.func, af.origin.clone())),
            Some(path) => {
                let module = self.imports.get(path)?;
                let TypedStmt::Val { name: Some(name), value: func @ TypedExpr::Function { params, .. }, .. } =
                    module.statements.iter().find(|st| matches!(st, TypedStmt::Val { slot: s, .. } if *s == slot))?
                else {
                    return None;
                };
                let anon = params.iter().any(|p| is_anon_struct_param(&p.ty)) && !params.iter().any(|p| mentions_generic_tv(&p.ty));
                anon.then(|| (func, Some(path.clone())))
            }
        }
    }
}

/// The type of `e` under the substitution `s`.
fn anon_subst_ty(e: &TypedExpr, s: &AnonSubst) -> Type {
    match e {
        TypedExpr::LocalGet { slot, ty, .. } => s.slot_ty(*slot, ty),
        _ => s.ty(&e.ty()),
    }
}

/// True when the call `slot(args)` (inside a body under `s`) is re-specialised at the layout of
/// param-derived arguments and that specialisation returns its packed result, of the type the
/// caller's substitution gives the call.
fn anon_call_result_packed(
    slot: usize,
    args: &[TypedExpr],
    result_type: &Type,
    params: &mut HashSet<usize>,
    s: &AnonSubst,
    cx: &mut AnonRetCx<'_>,
) -> bool {
    // A generic callee returning its type param `T` (`gen = <T>(x: T): T => x`) is specialised at
    // its arguments' types: its result is the packed layout exactly when every `T` argument is
    // param-derived and the call's substituted type is that layout.
    if let Some(TypedExpr::Function { params: gparams, ret_type: Type::TypeVar(tv), .. }) = cx.generic(slot) {
        let t_args: Vec<&TypedExpr> =
            gparams.iter().zip(args.iter()).filter(|(p, _)| matches!(p.ty, Type::TypeVar(id) if id == *tv)).map(|(_, a)| a).collect();
        let want = anon_key(&s.ty(result_type));
        return !t_args.is_empty()
            && t_args.iter().all(|a| anon_key(&anon_subst_ty(a, s)) == want)
            && t_args.iter().all(|a| anon_result_from_params(a, params, s, cx));
    }
    let Some((callee, callee_origin)) = cx.callee(slot) else { return false };
    let TypedExpr::Function { params: cparams, ret_type, body, .. } = callee else { return false };
    let layouts: Vec<(usize, Type)> = cparams
        .iter()
        .enumerate()
        .filter_map(|(i, p)| {
            if !is_anon_struct_param(&p.ty) {
                return None;
            }
            let at = anon_subst_ty(args.get(i)?, s);
            anon_layout_needs_spec(&p.ty, &at).then_some((i, at))
        })
        .collect();
    if layouts.is_empty() || !layouts.iter().all(|(i, _)| anon_result_from_params(&args[*i], params, s, cx)) {
        return false;
    }
    let cs = AnonSubst::new(callee, &layouts, HashSet::new());
    if anon_key(&cs.ty(ret_type)) != anon_key(&s.ty(result_type)) {
        return false;
    }
    let key = (cx.origin.clone(), anon_layout_key(slot, &layouts.iter().map(|(i, t)| (*i, t)).collect::<Vec<_>>()));
    if cx.stack.contains(&key) {
        return true;
    }
    if cx.stack.len() >= 16 {
        return false;
    }
    let mut from: HashSet<usize> = layouts.iter().filter_map(|(i, _)| cparams.get(*i).map(|p| p.slot)).collect();
    cx.stack.push(key);
    let saved = std::mem::replace(&mut cx.origin, callee_origin);
    let packed = anon_result_from_params(body, &mut from, &cs, cx);
    cx.origin = saved;
    cx.stack.pop();
    packed
}

/// An anon-layout specialisation that returns its DECLARED type `ret` (its result is not a packed
/// param, `anon_spec_ret`) converts each result position to `ret` itself, rather than converting
/// the substituted (packed) body value at the return. A result the substitution only wrapped in a
/// conversion to the packed layout (a module-level call such as `k(o, { "b": 9 })`, `subst_expr_anon`)
/// is then returned as is: the round trip through the packed record would invent its missing
/// fields as `null` and keep them in the result (#724).
fn sink_result_conversion(e: &mut TypedExpr, ret: &Type) {
    match e {
        TypedExpr::Block { ty, expr, .. } => {
            *ty = ret.clone();
            sink_result_conversion(expr, ret);
        }
        TypedExpr::If { result_type, then_br, else_br, .. } => {
            *result_type = ret.clone();
            sink_result_conversion(then_br, ret);
            sink_result_conversion(else_br, ret);
        }
        TypedExpr::Match { result_type, arms, .. } => {
            *result_type = ret.clone();
            arms.iter_mut().for_each(|a| sink_result_conversion(&mut a.body, ret));
        }
        TypedExpr::Coerce { expr, from, .. } if anon_key(from) == anon_key(ret) => {
            let inner = std::mem::replace(expr.as_mut(), TypedExpr::NullLit(lin_common::Span::dummy()));
            *e = inner;
        }
        _ => {
            let from = e.ty();
            if anon_key(&from) != anon_key(ret) {
                let span = e.span();
                let inner = std::mem::replace(e, TypedExpr::NullLit(span));
                *e = TypedExpr::Coerce { expr: Box::new(inner), from, to: ret.clone(), span };
            }
        }
    }
}

/// Substitute anon-structural types throughout a `TypedExpr` tree (the D3 analogue of `subst_expr`
/// for the TypeVar → concrete generic substitution). Updates all type annotations that mention the
/// anon param type so the specialised body reads/writes at the concrete record's offsets.
///
/// A node whose lowering does NOT follow its recorded type keeps that type and is wrapped in a
/// `Coerce` to the substituted one, so a substituted type never describes a value it isn't:
/// - a call to a module-level function returns at that function's declared signature, unless the
///   call rewriter re-specialises it (`anon_spec_call` / `repoint_call_native` then type the call
///   at the spec's result, and `rewrite_expr` folds the round-trip `Coerce` away);
/// - an object literal with a spread or a computed key is always built as a map.
fn subst_expr_anon(expr: &mut TypedExpr, s: &AnonSubst) {
    let frozen_closure = matches!(expr, TypedExpr::Function { .. }) && frozen_value(expr, s);
    let pre_array_elem = match expr {
        TypedExpr::MakeArray { ty: Type::Array(e), .. } => Some((**e).clone()),
        _ => None,
    };
    let declared = match expr {
        TypedExpr::Call { func, result_type, partial: false, .. } => match func.as_ref() {
            TypedExpr::LocalGet { slot, .. } if s.fixed.contains(slot) || (!s.locals.contains(slot) && !s.intrinsics.contains(slot)) => {
                Some(result_type.clone())
            }
            _ => None,
        },
        TypedExpr::MakeObject { spreads, computed_fields, ty, .. } if !spreads.is_empty() || !computed_fields.is_empty() => Some(ty.clone()),
        _ => None,
    };
    if let Some(declared) = declared {
        // Only the arguments / entries are substituted: a module-level callee keeps its declared
        // signature, so `lower_coerce_arg` converts a packed argument to it.
        if let TypedExpr::Call { args, .. } = expr {
            for a in args.iter_mut() {
                subst_expr_anon(a, s);
            }
        } else {
            for_each_child_mut(expr, &mut |c| subst_expr_anon(c, s));
        }
        if s.changes(&declared) {
            let to = s.ty(&declared);
            let span = expr.span();
            let inner = std::mem::replace(expr, TypedExpr::NullLit(span));
            *expr = TypedExpr::Coerce { expr: Box::new(inner), from: declared, to, span };
        }
        return;
    }
    match expr {
        TypedExpr::IntLit(_, ty, _) | TypedExpr::FloatLit(_, ty, _) | TypedExpr::StringLit(_, ty, _) => {
            *ty = s.ty(ty);
        }
        TypedExpr::BoolLit(..) | TypedExpr::NullLit(..) => {}
        TypedExpr::LocalGet { ty, slot, .. } | TypedExpr::LocalSet { ty, slot, .. } => {
            *ty = s.slot_ty(*slot, ty);
        }
        TypedExpr::BinaryOp { result_type, .. } | TypedExpr::UnaryOp { result_type, .. } => {
            *result_type = s.ty(result_type);
        }
        TypedExpr::Coerce { from, to, .. } => {
            *from = s.ty(from);
            *to = s.ty(to);
        }
        TypedExpr::Call { result_type, .. } => {
            *result_type = s.ty(result_type);
        }
        TypedExpr::If { result_type, .. } => {
            *result_type = s.ty(result_type);
        }
        TypedExpr::FromJson { target, result_type, .. } => {
            *target = s.ty(target);
            *result_type = s.ty(result_type);
        }
        TypedExpr::Match { result_type, arms, .. } => {
            *result_type = s.ty(result_type);
            for arm in arms.iter_mut() {
                subst_match_pattern_anon(&mut arm.pattern, &s.by_key);
            }
        }
        TypedExpr::Block { ty, .. } => {
            *ty = s.ty(ty);
        }
        TypedExpr::Function { params, ret_type, captures, .. } => {
            for p in params.iter_mut() {
                p.ty = s.slot_ty(p.slot, &p.ty);
                if let Some(d) = p.default.as_mut() { subst_expr_anon(d, s); }
            }
            if !frozen_closure {
                *ret_type = s.ty(ret_type);
            }
            for c in captures.iter_mut() { c.ty = s.slot_ty(c.outer_slot, &c.ty); }
        }
        // A literal written at the closed form of an anon param's type is built at that type and converted
        // to the substituted layout where it is joined (the layout's other fields are absent).
        TypedExpr::MakeObject { ty: ty @ Type::Object { sealed: true, name: None, .. }, .. } if s.by_key.contains_key(&anon_key(ty)) => {}
        TypedExpr::MakeObject { ty, .. } | TypedExpr::MakeArray { ty, .. } => {
            *ty = s.ty(ty);
        }
        TypedExpr::Index { result_type, .. } | TypedExpr::FieldGet { result_type, .. } => {
            *result_type = s.ty(result_type);
        }
        TypedExpr::IndexSet { obj_ty, .. } => {
            *obj_ty = s.ty(obj_ty);
        }
        TypedExpr::Is { pattern, .. } | TypedExpr::Has { pattern, .. } => {
            subst_pattern_anon(pattern, &s.by_key);
        }
        TypedExpr::Return { .. } => {}
        TypedExpr::StringInterp { .. } => {}
    }
    if let TypedExpr::Block { stmts, .. } = expr {
        for st in stmts.iter_mut() {
            subst_stmt_types_anon(st, s);
        }
    }
    for_each_child_mut(expr, &mut |c| subst_expr_anon(c, s));
    // An escaping closure keeps its declared signature: its (substituted) body is converted to the
    // declared result. A literal array / record holding one takes the element / field types.
    match expr {
        TypedExpr::Function { body, ret_type, .. } if frozen_closure => {
            if anon_key(&body.ty()) != anon_key(ret_type) {
                sink_result_conversion(body, ret_type);
            }
            for_each_return_mut(body, &mut |v| sink_result_conversion(v, ret_type));
        }
        TypedExpr::MakeArray { elements, ty, .. } if elements.iter().any(|e| frozen_value(e, s)) => {
            if let Some(first) = elements.first() {
                *ty = Type::Array(Box::new(first.ty()));
            }
        }
        // A fresh record literal next to the caller's records (`[o, { "b": 3 }]`) is converted to their layout:
        // the array holds one representation, and nothing else holds the literal.
        TypedExpr::MakeArray { elements, spreads, ty: Type::Array(elem), .. }
            if spreads.is_empty()
                && matches!(elem.as_ref(), Type::Object { sealed: true, .. })
                && elements.iter().any(|e| anon_key(&e.ty()) == anon_key(elem))
                && elements.iter().any(|e| anon_key(&e.ty()) != anon_key(elem))
                && elements.iter().filter(|e| anon_key(&e.ty()) != anon_key(elem)).all(|e| matches!(e, TypedExpr::MakeObject { spreads, computed_fields, .. } if spreads.is_empty() && computed_fields.is_empty())) =>
        {
            for e in elements.iter_mut() {
                let from = e.ty();
                if anon_key(&from) != anon_key(elem) {
                    let span = e.span();
                    let inner = std::mem::replace(e, TypedExpr::NullLit(span));
                    *e = TypedExpr::Coerce { expr: Box::new(inner), from, to: (**elem).clone(), span };
                }
            }
        }
        // Elements that disagree on the substituted element type (a packed param next to an open
        // value: `[o, x]` with `x` a fixed-type param): the literal keeps its declared element type
        // and each element is converted to it.
        TypedExpr::MakeArray { elements, spreads, ty: Type::Array(elem), .. }
            if spreads.is_empty() && elements.iter().any(|e| anon_key(&e.ty()) != anon_key(elem)) =>
        {
            let declared = pre_array_elem.clone().unwrap_or_else(|| (**elem).clone());
            if elements.iter().any(|e| anon_key(&e.ty()) == anon_key(&declared)) {
                for e in elements.iter_mut() {
                    let from = e.ty();
                    if anon_key(&from) != anon_key(&declared) {
                        let span = e.span();
                        let inner = std::mem::replace(e, TypedExpr::NullLit(span));
                        *e = TypedExpr::Coerce { expr: Box::new(inner), from, to: declared.clone(), span };
                    }
                }
                **elem = declared;
            }
        }
        TypedExpr::MakeObject { fields, ty: Type::Object { fields: tf, .. }, .. } => {
            for (k, v) in fields.iter() {
                if frozen_value(v, s) {
                    if let Some(t) = tf.get_mut(k) {
                        *t = v.ty();
                    }
                }
            }
        }
        _ => {}
    }
}

/// The identity of a closure literal: its checker lambda id and source span.
fn closure_key(e: &TypedExpr) -> Option<(u32, u32, u32)> {
    match e {
        TypedExpr::Function { lambda_id, span, .. } => Some((*lambda_id, span.start, span.end)),
        _ => None,
    }
}

/// `e` is an escaping closure, or a reference to one, kept at its declared type.
fn frozen_value(e: &TypedExpr, s: &AnonSubst) -> bool {
    match e {
        TypedExpr::Function { .. } => closure_key(e).is_some_and(|k| s.frozen_fns.contains(&k)),
        TypedExpr::LocalGet { slot, ty, .. } => s.fixed.contains(slot) && mentions_function(ty),
        _ => false,
    }
}

/// Closures created in an anon-layout specialisation that ESCAPE it keep their declared signatures
/// (#724, #516). The specialisation is shared by every caller with the same param layouts, and the
/// closure's signature is all a consumer outside sees: one returned (directly, through a `val`
/// alias, or inside an array / record literal), or passed to a function compiled at its declared
/// signature (a module-level function or anon-layout function, or a fixed-type local such as a
/// function-typed param), would otherwise take or return the packed layout where the consumer
/// reads the open one. A closure only called locally, or passed to a generic or intrinsic call
/// (whose specialisation follows its argument types), keeps the substituted signature.
fn freeze_escaping_closures(body: &TypedExpr, generics: &HashSet<usize>, s: &mut AnonSubst) {
    let mut vals: HashMap<usize, Vec<TypedExpr>> = HashMap::new();
    collect_fn_vals(body, &mut vals);
    lin_check::typed_ir::for_each_result_value(body, &mut |v| freeze_value(v, &vals, s));
    freeze_call_args(body, &vals, generics, s);
}

fn mentions_function(ty: &Type) -> bool {
    match ty {
        Type::Function { .. } => true,
        Type::Array(t) => mentions_function(t),
        Type::FixedArray(ts) | Type::Union(ts) => ts.iter().any(mentions_function),
        Type::Object { fields, .. } => fields.values().any(mentions_function),
        _ => false,
    }
}

/// Every `val` in `e` whose type holds a function.
fn collect_fn_vals(e: &TypedExpr, vals: &mut HashMap<usize, Vec<TypedExpr>>) {
    if let TypedExpr::Block { stmts, .. } = e {
        for st in stmts {
            // A `var`'s initial value is one of the closures it can hold (a reassignment is collected below).
            if let TypedStmt::Val { slot, value, ty, .. } | TypedStmt::Var { slot, value, ty, .. } = st {
                if mentions_function(ty) {
                    vals.entry(*slot).or_default().push(value.clone());
                }
            }
        }
    }
    // A reassigned `var` can hold the assigned closure too.
    if let TypedExpr::LocalSet { slot, value, ty, .. } = e {
        if mentions_function(ty) {
            vals.entry(*slot).or_default().push((**value).clone());
        }
    }
    for_each_child(e, &mut |c| collect_fn_vals(c, vals));
}

/// Freeze the closures the value of `e` can be.
fn freeze_value(e: &TypedExpr, vals: &HashMap<usize, Vec<TypedExpr>>, s: &mut AnonSubst) {
    match e {
        TypedExpr::Function { params, body, .. } => {
            if let Some(k) = closure_key(e) {
                if s.frozen_fns.insert(k) {
                    s.fixed.extend(params.iter().map(|p| p.slot));
                    // A closure that returns a closure (`() => () => [o]`): the inner one escapes through it.
                    freeze_value(body, vals, s);
                }
            }
        }
        TypedExpr::LocalGet { slot, .. } => {
            if let Some(vs) = vals.get(slot) {
                if s.fixed.insert(*slot) {
                    for v in vs {
                        freeze_value(v, vals, s);
                    }
                }
            }
        }
        TypedExpr::Block { expr, .. } => freeze_value(expr, vals, s),
        TypedExpr::If { then_br, else_br, .. } => {
            freeze_value(then_br, vals, s);
            freeze_value(else_br, vals, s);
        }
        TypedExpr::Match { arms, .. } => arms.iter().for_each(|a| freeze_value(&a.body, vals, s)),
        TypedExpr::MakeArray { elements, .. } => elements.iter().for_each(|x| freeze_value(x, vals, s)),
        TypedExpr::MakeObject { fields, .. } => fields.iter().for_each(|(_, v)| freeze_value(v, vals, s)),
        TypedExpr::Coerce { expr, .. } => freeze_value(expr, vals, s),
        _ => {}
    }
}

/// Freeze the closures passed to a callee compiled at its declared signature.
fn freeze_call_args(e: &TypedExpr, vals: &HashMap<usize, Vec<TypedExpr>>, generics: &HashSet<usize>, s: &mut AnonSubst) {
    if let TypedExpr::Call { func, args, .. } = e {
        if let TypedExpr::LocalGet { slot, .. } = func.as_ref() {
            let declared_sig = s.fixed.contains(slot)
                || (!s.locals.contains(slot) && !s.intrinsics.contains(slot) && !generics.contains(slot));
            if declared_sig {
                args.iter().for_each(|a| freeze_value(a, vals, s));
            }
        }
    }
    for_each_child(e, &mut |c| freeze_call_args(c, vals, generics, s));
}

fn subst_match_pattern_anon(pat: &mut TypedMatchPattern, anon_subs: &HashMap<String, Type>) {
    match pat {
        TypedMatchPattern::Is(p) | TypedMatchPattern::Has(p) => subst_pattern_anon(p, anon_subs),
        TypedMatchPattern::Else => {}
    }
}

fn subst_pattern_anon(pat: &mut TypedPattern, anon_subs: &HashMap<String, Type>) {
    match pat {
        TypedPattern::TypeCheck(ty, _) => *ty = subst_anon_type(ty, anon_subs),
        TypedPattern::TypeCheckDeep(ty, named_defs, _) => {
            *ty = subst_anon_type(ty, anon_subs);
            for (_, t) in named_defs.iter_mut() { *t = subst_anon_type(t, anon_subs); }
        }
        TypedPattern::Literal(e) => subst_expr_anon(e, &AnonSubst::keyed(anon_subs)),
        TypedPattern::Object { fields, .. } => {
            for f in fields.iter_mut() {
                f.ty = subst_anon_type(&f.ty, anon_subs);
                if let Some(vp) = f.value_pattern.as_mut() { subst_expr_anon(vp, &AnonSubst::keyed(anon_subs)); }
                if let Some(tt) = f.type_test.as_mut() { subst_pattern_anon(tt, anon_subs); }
            }
        }
        TypedPattern::Array { elements, rest_ty, .. } => {
            *rest_ty = subst_anon_type(rest_ty, anon_subs);
            for e in elements.iter_mut() { subst_pattern_anon(e, anon_subs); }
        }
        TypedPattern::Binding(_, ty, _) => *ty = subst_anon_type(ty, anon_subs),
        TypedPattern::Wildcard(_) => {}
    }
}

fn subst_stmt_types_anon(stmt: &mut TypedStmt, s: &AnonSubst) {
    let anon_subs = &s.by_key;
    match stmt {
        TypedStmt::Val { slot, ty, .. } | TypedStmt::Var { slot, ty, .. } => {
            if s.fixed.contains(slot) {
                return;
            }
            *ty = subst_anon_type(ty, anon_subs);
        }
        TypedStmt::Destructure { obj_ty, fields, .. } => {
            *obj_ty = subst_anon_type(obj_ty, anon_subs);
            for (_, _, fty) in fields.iter_mut() { *fty = subst_anon_type(fty, anon_subs); }
        }
        TypedStmt::ArrayDestructure { elem_ty, elements, rest, .. } => {
            *elem_ty = subst_anon_type(elem_ty, anon_subs);
            for (_, _, ety) in elements.iter_mut() { *ety = subst_anon_type(ety, anon_subs); }
            if let Some((_, rty)) = rest { *rty = subst_anon_type(rty, anon_subs); }
        }
        TypedStmt::Expr(_) | TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => {}
    }
}

/// Rename every INNER named function (a nested `Function` node with `name: Some(x)`) in the
/// given expression tree by appending `suffix`. The OUTER function (the spec itself) is already
/// renamed by the caller; this only touches nested lambdas/closures that have a name (e.g.
/// `val get = () => …` inside the spec body). Without this, the spec's inner closure and the
/// original function's inner closure would share the same LLVM symbol name, and codegen's
/// `get_function`/`add_function` deduplication would reuse the first body (sealed offset reads
/// from the spec) for both — causing a garbage read when the original is called with an unsealed
/// argument (the "closure-captured param + inferred-literal arg" cell).
fn rename_inner_fns(expr: &mut TypedExpr, suffix: &str) {
    // Visit each immediate child. `for_each_child_mut` descends into Block stmts via
    // `for_each_child_stmt_mut` (which calls `f(value)` for Val/Var), so every nested Function
    // literal — including those bound by inner `val`/`var` statements — is reached exactly once.
    for_each_child_mut(expr, &mut |c| {
        if let TypedExpr::Function { name, body, .. } = c {
            if let Some(n) = name {
                *n = format!("{}{}", n, suffix);
            }
            // Recurse into the inner function's body to rename any further-nested functions.
            rename_inner_fns(body, suffix);
        } else {
            rename_inner_fns(c, suffix);
        }
    });
}

/// True if `concrete_ty` is a concrete sealed record that satisfies the `anon_param_ty` anonymous
/// structural constraint — i.e. every field of `anon_param_ty` is present in `concrete_ty` with
/// a compatible type — AND the two types differ (so specialisation is actually needed). A call
/// with `concrete_ty == anon_param_ty` already works today (no copy) and is not re-specialised.
fn anon_layout_needs_spec(anon_param_ty: &Type, concrete_ty: &Type) -> bool {
    let Type::Object { fields: param_fields, sealed: false, .. } = anon_param_ty else { return false };
    let Type::Object { fields: arg_fields, sealed: true, .. } = concrete_ty else { return false };
    // Every required field of the anon param must be present in the concrete arg.
    if !param_fields.keys().all(|k| arg_fields.contains_key(k)) {
        return false;
    }
    // Only specialise when the concrete type is actually different (wider or sealed-only flip)
    // — if they are equal under Type PartialEq (ignoring sealed) AND the only difference is sealed,
    // we still specialise because sealed changes the lowering path.
    true
}

fn std_import_names(stmts: &[TypedStmt]) -> HashMap<usize, String> {
    let mut out = HashMap::new();
    for st in stmts {
        if let TypedStmt::Import { path, bindings, .. } = st {
            if path.starts_with("std/") {
                for b in bindings {
                    out.insert(b.slot, b.name.clone());
                }
            }
        }
    }
    out
}

/// Standard-library functions that write through an argument (everything else in `std/` only reads).
const STDLIB_MUTATORS: &[&str] = &["push", "set", "shuffleInPlace"];

/// Filter the layouts a call would specialise at down to those the callee can safely share
/// (`anon_safety`). A parameter whose use could put a mistyped value into the caller's record is a
/// compile error (`None`, diagnostic pushed); one that is only read but cannot be proved safe is
/// dropped from the layouts, so the argument is copied into the declared type as for a named record.
fn anon_share_layouts(
    fn_slot: usize,
    layouts: Vec<(usize, Type)>,
    span: Span,
    state: &mut MonoState<'_>,
) -> Option<Vec<(usize, Type)>> {
    let af = &state.anon_fns[&fn_slot];
    let (func, fname, origin) = (af.func.clone(), af.name.clone(), af.origin.clone());
    let TypedExpr::Function { params, body, .. } = &func else { return Some(layouts) };
    judge_share_layouts(params, body, &fname, origin, layouts, span, state)
}

/// Whether `ty` holds a union of at least two record types, at any depth of a container.
fn has_record_union(ty: &Type) -> bool {
    match ty {
        Type::Union(ms) => {
            ms.iter().filter(|m| matches!(m, Type::Object { .. })).count() >= 2 || ms.iter().any(has_record_union)
        }
        Type::Array(t) | Type::Iterator(t) | Type::Shared(t) | Type::Promise(t) => has_record_union(t),
        Type::FixedArray(ts) => ts.iter().any(has_record_union),
        Type::Map { value, .. } => has_record_union(value),
        Type::Object { fields, .. } => fields.values().any(has_record_union),
        _ => false,
    }
}

/// Whether `f` is a function with a hidden record parameter (an inline record annotation).
fn has_hidden_record_param(f: &TypedExpr) -> bool {
    matches!(f, TypedExpr::Function { params, .. } if params.iter().any(|p| lin_check::compat::record_bound_of(&p.ty).is_some()))
}

/// [`anon_share_layouts`] for a function given by value: the verdict for sharing the caller's
/// records `layouts` with the function's record parameters.
fn judge_share_layouts(
    params: &[TypedParam],
    body: &TypedExpr,
    fname: &str,
    origin: Option<String>,
    layouts: Vec<(usize, Type)>,
    span: Span,
    state: &mut MonoState<'_>,
) -> Option<Vec<(usize, Type)>> {
    use crate::anon_safety::{judge, Callee, RejectReason, Verdict};
    if layouts.is_empty() {
        return Some(layouts);
    }
    let origin_std: HashMap<usize, String> = origin
        .as_deref()
        .and_then(|o| state.imports.get(o))
        .map(|m| std_import_names(&m.statements))
        .unwrap_or_default();
    let by_std_name = |name: &str| {
        if STDLIB_MUTATORS.contains(&name) { Callee::Mutating(name.to_string()) } else { Callee::ReadOnly }
    };
    let classify = |func: &TypedExpr| -> Callee {
        let TypedExpr::LocalGet { slot, .. } = func else { return Callee::Unknown };
        if origin.is_some() {
            if let Some(m) = origin.as_deref().and_then(|o| state.imports.get(o)) {
                let hidden = m.statements.iter().any(|st| matches!(st,
                    TypedStmt::Val { slot: s, value, .. } if s == slot && has_hidden_record_param(value)));
                if hidden {
                    return Callee::Anon;
                }
            }
            return origin_std.get(slot).map_or(Callee::Unknown, |n| by_std_name(n));
        }
        if state.anon_fns.contains_key(&canonical_anon_slot(*slot, state)) {
            return Callee::Anon;
        }
        let slot = state.aliases.get(slot).copied().unwrap_or(*slot);
        if state.generics.get(&slot).is_some_and(|g| has_hidden_record_param(&g.func)) {
            return Callee::Anon;
        }
        if let Some(n) = state.std_imports.get(&slot) {
            return by_std_name(n);
        }
        match state.generics.get(&slot).or_else(|| state.hof_fns.get(&slot)) {
            Some(g) if g.origin.as_deref().is_some_and(|o| o.starts_with("std/")) => by_std_name(&g.name),
            _ => Callee::Unknown,
        }
    };
    let anon_fn = |func: &TypedExpr| -> Option<TypedExpr> {
        let TypedExpr::LocalGet { slot, .. } = func else { return None };
        if let Some(origin) = origin.as_deref() {
            return state.imports.get(origin).and_then(|m| {
                m.statements.iter().find_map(|st| match st {
                    TypedStmt::Val { slot: s, value: v @ TypedExpr::Function { .. }, .. } if s == slot => Some(v.clone()),
                    _ => None,
                })
            });
        }
        let slot = state.aliases.get(slot).copied().unwrap_or(*slot);
        state.anon_fns.get(&canonical_anon_slot(slot, state)).map(|a| a.func.clone())
            .or_else(|| state.generics.get(&slot).filter(|g| has_hidden_record_param(&g.func)).map(|g| g.func.clone()))
    };
    match judge(params, body, &layouts, &classify, &anon_fn) {
        Verdict::Share => Some(layouts),
        Verdict::Copy => Some(Vec::new()),
        Verdict::Reject(r) => {
            let fname = fname.to_string();
            let msg = match &r.reason {
                RejectReason::Write { path, declared, caller } => format!(
                    "'{}' writes {}{} as {}, but this call passes a record whose field is {}",
                    fname, r.param, path, declared, caller
                ),
                RejectReason::Passed { callee, path, declared, caller } => format!(
                    "'{}' passes {}{} to '{}', which writes through it as {}, but this call passes a record whose field is {}",
                    fname, r.param, path, callee, declared, caller
                ),
                RejectReason::WriteAndEscape => format!(
                    "'{}' writes through `{}` and also returns or stores a part of it whose declared type differs from the one this call passes",
                    fname, r.param
                ),
                RejectReason::Unprovable => format!(
                    "'{}' writes through `{}` in a way that cannot be proved safe for the record this call passes",
                    fname, r.param
                ),
            };
            state.diagnostics.push(
                Diagnostic::error(span, msg).with_help(format!(
                    "the write could put a value of the wrong type or shape into the caller's record; annotate the parameter `{}` with the record's type",
                    r.param
                )),
            );
            None
        }
    }
}

/// The result type of an anon-layout specialisation of `func`. It is the caller's packed layout
/// (the declared result under the body's substitution) only when the result really is a specialised
/// param, or derived from one (`anon_result_from_params`): `(o: { "b": Int32 }) => o` at
/// `{ "b", "a" }` returns the packed record with no conversion. Any other result (a new object
/// built from the param, `{ ...o, "b": 1 }`) is returned at the declared type. The call site
/// (`anon_spec_call`) and the materialised spec (the anon worklist drain) both use this.
fn anon_spec_ret(fn_slot: usize, layouts: &[(usize, Type)], state: &MonoState<'_>) -> Type {
    let Some(af) = state.anon_fns.get(&fn_slot) else { return Type::Null };
    let func = &af.func;
    let TypedExpr::Function { params, ret_type, body, .. } = func else { return Type::Null };
    let s = AnonSubst::new(func, layouts, HashSet::new());
    let mut from: HashSet<usize> = layouts.iter().filter_map(|(i, _)| params.get(*i).map(|p| p.slot)).collect();
    let mut cx = AnonRetCx::new(state);
    if af.origin.is_none() {
        cx.stack.push((None, anon_layout_key(fn_slot, &layouts.iter().map(|(i, t)| (*i, t)).collect::<Vec<_>>())));
    }
    cx.origin = af.origin.clone();
    if anon_result_from_params(body, &mut from, &s, &mut cx) {
        s.ty(ret_type)
    } else {
        ret_type.clone()
    }
}

/// The result of the anon-layout specialisation of `fn_slot` at `layouts` may be a record built beside the
/// caller's (a join with a fresh literal), which names fewer fields than its layout.
fn anon_spec_ret_partial(fn_slot: usize, layouts: &[(usize, Type)], state: &MonoState<'_>) -> bool {
    let Some(af) = state.anon_fns.get(&fn_slot) else { return false };
    let TypedExpr::Function { params, body, .. } = &af.func else { return false };
    let s = AnonSubst::new(&af.func, layouts, HashSet::new());
    let mut from: HashSet<usize> = layouts.iter().filter_map(|(i, _)| params.get(*i).map(|p| p.slot)).collect();
    let mut cx = AnonRetCx::new(state);
    if af.origin.is_none() {
        cx.stack.push((None, anon_layout_key(fn_slot, &layouts.iter().map(|(i, t)| (*i, t)).collect::<Vec<_>>())));
    }
    cx.origin = af.origin.clone();
    anon_result_from_params(body, &mut from, &s, &mut cx) && cx.partial
}

/// A call just repointed to an anon-layout specialisation returning `spec_ret` (#507). The call node
/// takes that type. Where the call site was checked at another type, the call is wrapped in a
/// `Coerce` to it, so the conversion happens at the call site, not inside the callee: a caller
/// outside any specialisation (`val x = id(wide)`, typed by the checker as the open `{ "b": Int32 }`)
/// converts the packed result, and a caller that is itself a specialisation of the same layout
/// (`outer$L` calling `inner$L`), whose call node was already rewritten to the packed type, does not.
fn anon_spec_call(expr: &mut TypedExpr, spec_ret: Type, partial: bool) {
    let TypedExpr::Call { result_type, span, .. } = expr else { return };
    if format!("{:?}", result_type.erase_lambda_sets()) == format!("{:?}", spec_ret.erase_lambda_sets()) {
        return;
    }
    let site_ty = std::mem::replace(result_type, spec_ret.clone());
    let span = *span;
    let call = std::mem::replace(expr, TypedExpr::NullLit(span));
    // A record that may name fewer fields than its layout is opened through its descriptor (a boxed record
    // read by name), which lists the fields it carries; the static field list would invent the others as null.
    if partial && matches!(spec_ret, Type::Object { .. }) {
        let any = Type::TypeVar(u32::MAX);
        let boxed = TypedExpr::Coerce { expr: Box::new(call), from: spec_ret, to: any.clone(), span };
        *expr = TypedExpr::Coerce { expr: Box::new(boxed), from: any, to: site_ty, span };
        return;
    }
    *expr = TypedExpr::Coerce { expr: Box::new(call), from: spec_ret, to: site_ty, span };
}

/// True when a module declares any top-level function with an anonymous structural parameter.
pub fn module_has_anon_param_fn(module: &TypedModule) -> bool {
    module.statements.iter().any(|stmt| {
        if let TypedStmt::Val { value: TypedExpr::Function { params, .. }, .. } = stmt {
            params.iter().any(|p| is_anon_struct_param(&p.ty))
        } else {
            false
        }
    })
}

/// A canonical, hashable key for an instantiation (generic slot + sorted concrete args + optional
/// callback-devirt identity). Two calls with identical type args but DIFFERENT named callbacks (or
/// one devirted and one not) must key distinctly so each gets its own specialization.
fn instantiation_key(
    slot: usize,
    subs: &HashMap<u32, Type>,
    devirt: &Option<CallbackDevirt>,
) -> (usize, Vec<(u32, String)>, Option<CallbackDevirt>) {
    // Erase lambda-set metadata before keying: the key uses `Debug`, and two otherwise-identical
    // instantiations whose function-typed args carry DIFFERENT lambda sets must still collapse to
    // ONE specialization (the set is inert metadata, never a codegen distinction). Without this the
    // Path-11 field would silently split specializations and change which monomorphizations are
    // emitted — a behaviour change. Erasing keeps the key byte-identical to pre-Path-11.
    let mut entries: Vec<(u32, String)> =
        subs.iter().map(|(id, t)| (*id, format!("{:?}", t.erase_lambda_sets()))).collect();
    entries.sort();
    (slot, entries, devirt.clone())
}

/// Cheap pre-check: does the module declare any top-level generic function? Lets callers skip the
/// clone+rewrite entirely for ordinary modules (the overwhelming common case), keeping their
/// lowering byte-identical.
pub fn module_has_generic_fn(module: &TypedModule) -> bool {
    module.statements.iter().any(|stmt| {
        if let TypedStmt::Val { value: TypedExpr::Function { params, ret_type, .. }, .. } = stmt {
            params.iter().any(|p| mentions_generic_tv(&p.ty)) || mentions_generic_tv(ret_type)
        } else {
            false
        }
    })
}

/// Cheap pre-check: does this module either declare its own generic function OR import a generic
/// function from another module? When neither holds, monomorphization is skipped entirely and the
/// module lowers byte-for-byte as before (the no-op invariant). An imported binding is "generic" if
/// its declared type mentions a quantified TypeVar — the importing module's `ImportSlot.ty` carries
/// the origin module's generic signature. Also returns true when the module has any function with
/// an anonymous structural parameter — those are eligible for D3 per-layout specialisation.
pub fn module_uses_generic(module: &TypedModule, imports: &HashMap<String, TypedModule>) -> bool {
    if module_has_generic_fn(module) {
        return true;
    }
    if module_has_anon_param_fn(module) {
        return true;
    }
    if module.statements.iter().any(|stmt| {
        matches!(stmt, TypedStmt::Val { value: TypedExpr::Function { params, .. }, .. }
            if params.iter().any(|p| matches!(p.ty, Type::Function { .. })))
    }) {
        return true;
    }
    module.statements.iter().any(|stmt| {
        if let TypedStmt::Import { path, bindings, .. } = stmt {
            if !imports.contains_key(path) {
                return false;
            }
            // Check for TypeVar-generic params OR anon-structural-param imports.
            // mirrors the cross-module discovery rule, so intrinsic-wrapper exports whose only
            // TypeVar is in the return (e.g. `iter: (…) => Iterator<T>`) don't trip the pass.
            bindings.iter().any(|b| match &b.ty {
                Type::Function { params, .. } => {
                    params.iter().any(mentions_generic_tv)
                        || params.iter().any(|p| is_anon_struct_param(p))
                }
                _ => false,
            })
        } else {
            false
        }
    })
}

/// Entry point: rewrite generic-function calls to monomorphized specializations.
/// Returns the diagnostics produced (errors for generic calls that cannot be instantiated);
/// the module is left unchanged when it contains no generic functions.
///
/// Three improvements over the original Phase-0 pass (single-module hardening):
///   - **Worklist/fixpoint (BUG 1):** materializing one specialization clones the generic body,
///     substitutes its quantified TypeVars with the concrete instantiation, then re-runs the call
///     rewriter *over that body*. A nested call to another generic (`wrap`→`id`) is therefore
///     re-monomorphized under the composed substitution, routing to the native `id$Int32` instead
///     of leaving a half-generic `id$T9002` copy. New specs minted while materializing are pushed
///     back onto the worklist and processed until it drains.
///   - **Alias propagation + boxed fallback (BUG 2):** a generic bound to another `val`
///     (`val f = id`) is tracked as an alias, so an indirect call `f(5)` monomorphizes to
///     `id$Int32` exactly like a direct call. Any generic call that still can't be turned into a
///     native specialization (a generic used as a first-class value that escapes, or a budget
///     overflow) routes through a *boxed/type-erased* call to the kept generic original: the call
///     boxes its args (TypeVar params ⇒ uniform boxed ptr ABI) and the result is unboxed back to
///     the concrete type via a wrapping `Coerce`. Correct, just not unboxed — and never a panic.
///   - **Budget (`SPECIALIZATION_BUDGET`):** caps distinct native specializations per generic;
///     overflow instantiations take the boxed fallback and emit a one-time diagnostic.
pub fn monomorphize(module: &mut TypedModule) -> Vec<Diagnostic> {
    let no_imports: HashMap<String, TypedModule> = HashMap::new();
    monomorphize_inner(module, &no_imports, false, &ReplacedExports::new(), &HashSet::new())
}

/// Cross-module entry point: like `monomorphize`, but also discovers generic functions reachable
/// through this module's `import { … }` statements (whose generic bodies live in `imports`). A call
/// to an imported generic is specialized HERE — the imported body is cloned, type-substituted, its
/// free references re-homed into the importer (sibling calls → `Named` exports of the origin module,
/// intrinsics → merged intrinsic slots, imports → the importer's own re-imports), and emitted as a
/// local specialization. The importing module's call is then rerouted to that native specialization,
/// so the Int32 instantiation of e.g. `std/array.map` lowers to a flat unboxed loop. The single
/// boxed copy compiled into the imported module is left untouched (and simply goes unused when every
/// caller specializes).
pub fn monomorphize_with_imports(
    module: &mut TypedModule,
    imports: &HashMap<String, TypedModule>,
    replaced: &ReplacedExports,
) -> Vec<Diagnostic> {
    monomorphize_inner(module, imports, false, replaced, &HashSet::new())
}

/// Like `monomorphize_with_imports` for an ENTRY module that a dependency imports back (#298):
/// every local generic original is kept so an importer's boxed `Named` call resolves.
pub fn monomorphize_entry_with_imports(
    module: &mut TypedModule,
    imports: &HashMap<String, TypedModule>,
    replaced: &ReplacedExports,
) -> Vec<Diagnostic> {
    monomorphize_inner(module, imports, true, replaced, &HashSet::new())
}

/// Like `monomorphize_with_imports`, but compiling a module that is itself being lowered as an
/// IMPORT (`lower_import_module`). Cross-module generic calls it makes (e.g. `examples/report`'s
/// `records.reduce(0, …)` calling the generic `std/array.reduce`) are specialized HERE using the
/// program's `imports` map — exactly like the top-level importer — so the boxed-generic fallback
/// (which returns a type-erased `AnyVal`, mismatching a concrete scalar use site and crashing
/// codegen) is avoided. `keep_all_originals` is true because an external importer of THIS module's
/// own generics may still issue a boxed `Named` call to the kept originals.
pub fn monomorphize_import_with_imports(
    module: &mut TypedModule,
    imports: &HashMap<String, TypedModule>,
    replaced: &ReplacedExports,
    own_replaced: &HashSet<String>,
) -> Vec<Diagnostic> {
    monomorphize_inner(module, imports, true, replaced, own_replaced)
}

/// ADR-036: test `replace` targets, `module path -> export names`. A replaced export must never be
/// specialised from its original generic body (the specialised copy would bypass the mock); calls to
/// it stay as `Named` calls to the canonical symbol, which the test program defines as the mock.
pub type ReplacedExports = HashMap<String, HashSet<String>>;

fn monomorphize_inner(
    module: &mut TypedModule,
    imports: &HashMap<String, TypedModule>,
    keep_all_originals: bool,
    replaced: &ReplacedExports,
    own_replaced: &HashSet<String>,
) -> Vec<Diagnostic> {
    let module_intrinsic_slots: HashSet<usize> = module.intrinsics.keys().copied().collect();
    // 1. Discover top-level generic functions defined in THIS module (slot -> GenericFn).
    let mut generics: HashMap<usize, GenericFn> = HashMap::new();
    // D3: also discover functions with anonymous structural parameters.
    let mut anon_fns: HashMap<usize, AnonFn> = HashMap::new();
    // ADR-036: generic slots whose export is mocked by a test `replace`. They stay registered so a
    // call keeps the generic (boxed) ABI the mock is lowered with, but every call is forced through
    // `boxed_fallback_call` instead of being specialised from the original body.
    let mut force_boxed: HashSet<usize> = HashSet::new();
    // Non-generic top-level functions with a function-typed parameter: specialised per known callback.
    let mut hof_fns: HashMap<usize, GenericFn> = HashMap::new();
    for stmt in &module.statements {
        if let TypedStmt::Val { slot, name: Some(name), value, .. } = stmt {
            if let TypedExpr::Function { params, ret_type, captures, .. } = value {
                let is_generic = params.iter().any(|p| mentions_generic_tv(&p.ty))
                    || mentions_generic_tv(ret_type);
                if !is_generic
                    && captures.iter().all(|c| c.outer_slot == *slot)
                    && !own_replaced.contains(name)
                    && !params.iter().any(|p| is_anon_struct_param(&p.ty))
                    && params.iter().any(|p| matches!(p.ty, Type::Function { .. }))
                {
                    hof_fns.insert(*slot, GenericFn { name: name.clone(), func: value.clone(), origin: None });
                }
                // ADR-036: a replaced export keeps its original single compilation (the mock owns
                // the symbol); never specialise from the original body.
                if is_generic {
                    generics.insert(*slot, GenericFn { name: name.clone(), func: value.clone(), origin: None });
                    if own_replaced.contains(name) {
                        force_boxed.insert(*slot);
                    }
                }
                // D3: a function with any anon-structural param is eligible for layout specialisation.
                // A function that is ALSO generic is handled by the generic path (its TypeVar subs
                // already change the body; the anon params in a generic fn are resolved there too).
                if !is_generic && params.iter().any(|p| is_anon_struct_param(&p.ty)) {
                    anon_fns.insert(*slot, AnonFn { name: name.clone(), func: value.clone(), symbol: None, origin: None });
                }
            }
        }
    }

    // 1a. Discover generic functions reachable through imports. For each `import { name } from
    //     "path"` binding whose imported definition is a generic function, register it keyed by the
    //     IMPORTER's binding slot, tagged with its origin module path. A call through that binding
    //     slot is then specialized exactly like a local generic call (the body is re-homed first).
    // D3 cross-module: also discover anon-structural-param functions from imports so they receive
    // per-layout specs re-homed into the importing module, exactly like cross-module TypeVar generics.
    for stmt in &module.statements {
        if let TypedStmt::Import { path, bindings, .. } = stmt {
            let Some(origin) = imports.get(path) else { continue };
            for b in bindings {
                let is_replaced = replaced.get(path).is_some_and(|s| s.contains(&b.name));
                // ADR-014: for an overload member `b.symbol` holds the exact mangled LLVM symbol;
                // pass it to `find_exported_fn` so overloads with the same source name are
                // resolved to the correct body, not the first same-named member.
                if let Some(func) = find_exported_fn(origin, &b.name, b.symbol.as_deref()) {
                    if let TypedExpr::Function { params, .. } = &func {
                        // A TRUE cross-module generic has a `<T>` parameter mentioned in its PARAMS
                        // (the call site can then pin it from argument types). We deliberately do
                        // NOT treat a function generic only in its RETURN as monomorphizable here:
                        // stdlib intrinsic wrappers (`iter`, `iterOf`, `range`, …) carry an
                        // intrinsic-polymorphism TypeVar (e.g. `Iterator<TypeVar(9021)>`) in their
                        // INFERRED return — those are not user generics and must keep their single
                        // boxed compilation (specializing them would be both wrong and uninferrable).
                        let is_generic = params.iter().any(|p| mentions_generic_tv(&p.ty));
                        if is_generic {
                            generics.insert(
                                b.slot,
                                GenericFn { name: b.name.clone(), func, origin: Some(path.clone()) },
                            );
                            if is_replaced {
                                force_boxed.insert(b.slot);
                            }
                        } else if params.iter().any(|p| is_anon_struct_param(&p.ty)) {
                            // D3 cross-module: imported function with anon-structural param(s).
                            // Register keyed by the IMPORTER's binding slot; origin path drives re-homing.
                            anon_fns.insert(
                                b.slot,
                                AnonFn { name: b.name.clone(), func, symbol: b.symbol.clone(), origin: Some(path.clone()) },
                            );
                        }
                    }
                }
            }
        }
    }
    resolve_anon_fn_aliases(module, &anon_fns);
    if generics.is_empty() && anon_fns.is_empty() && hof_fns.is_empty() {
        return Vec::new(); // No-op for ordinary modules.
    }

    // 1b. Build the alias map: `val f = id` where `id` (transitively) names a generic. The call
    //     rewriter treats a call through an alias slot exactly like a direct call to the underlying
    //     generic. This is what lets `val f = id; f(5)` monomorphize correctly (BUG 2).
    let aliases = collect_generic_aliases(&module.statements, &generics);

    // The slot allocator must clear not just the importer's own max slot, but every slot
    // appearing inside an imported generic body we may clone in (origin-module param/local slots
    // live in the origin module's numbering and would otherwise collide). Take the max across all.
    let mut next_slot = max_slot(module) + 1;
    for g in generics.values() {
        if g.origin.is_some() {
            let mut m = 0usize;
            max_slot_expr(&g.func, &mut m);
            next_slot = next_slot.max(m + 1);
        }
    }
    // D3 cross-module: same bump for imported anon-structural-param bodies.
    for af in anon_fns.values() {
        if af.origin.is_some() {
            let mut m = 0usize;
            max_slot_expr(&af.func, &mut m);
            next_slot = next_slot.max(m + 1);
        }
    }

    let direct_callable_fn_slots = collect_direct_callable_fn_slots(module);
    let no_capture_fn_slots = collect_no_capture_fn_slots(module, imports);

    let module_lenient = module.lenient_json;
    let mut bind_env = lin_check::env::TypeEnv::new();
    for (id, params, body) in module.decls.iter().chain(imports.values().flat_map(|m| m.decls.iter())) {
        bind_env.define_foreign_decl(id, params, body);
    }
    let mut state = MonoState {
        bind_env,
        lenient_json: module.lenient_json,
        generics,
        hof_fns,
        lifted_callbacks: Vec::new(),
        lifted_slots: HashSet::new(),
        lifted_origins: HashMap::new(),
        lambda_spec_count: HashMap::new(),
        named_spec_count: HashMap::new(),
        total_callback_specs: 0,
        lifted_counter: 0,
        lifted_by_lambda: HashMap::new(),
        current_source: None,
        current_origin: None,
        local_intrinsics: module.intrinsics.clone(),
        aliases,
        specs: HashMap::new(),
        worklist: Vec::new(),
        per_generic_count: HashMap::new(),
        boxed_fallback_used: std::collections::HashSet::new(),
        local_generic_tvs: std::collections::HashSet::new(),
        force_boxed,
        replaced,
        next_slot,
        used_generic_slots: std::collections::HashSet::new(),
        diagnostics: Vec::new(),
        current_spec: None,
        budget: specialization_budget(),
        imports,
        drain_key: None,
        spec_parent: HashMap::new(),
        rehomed_imports: Vec::new(),
        rehomed_intrinsics: HashMap::new(),
        rehome_binding_cache: HashMap::new(),
        keep_all_originals,
        rehome_intrinsic_cache: HashMap::new(),
        direct_callable_fn_slots,
        no_capture_fn_slots,
        anon_fns,
        anon_specs: HashMap::new(),
        std_imports: std_import_names(&module.statements),
        anon_worklist: Vec::new(),
        anon_per_fn_count: HashMap::new(),
        in_anon_spec: false,
        node_only: false,
    };

    // 2. Walk the whole module, rewriting calls to generic functions and queuing specializations.
    let mut stmts = std::mem::take(&mut module.statements);
    for i in 0..stmts.len() {
        let (head, rest) = stmts.split_at_mut(i + 1);
        let stmt = &mut head[i];
        rewrite_stmt(stmt, &mut state);
        // An entry module's top-level binding has no importer to see its type, so it can keep the packed
        // result an anon-layout specialisation returns, as a block-local binding does (`rewrite_block`).
        if !keep_all_originals {
            let mut tail = TypedExpr::NullLit(lin_common::Span::dummy());
            keep_packed_binding(stmt, rest, &mut tail, &state);
        }
    }

    // 3. Drain the worklist: materialize each native specialization by cloning the generic body,
    //    substituting its quantified TypeVars, then re-running the call rewriter over the body
    //    (which may mint further specializations — pushed back onto the worklist). Fixpoint.
    let mut materialized: Vec<TypedStmt> = Vec::new();
    // Coverage attribution for cross-module specializations: spec slot → origin module path.
    let mut spec_origins: HashMap<usize, String> = HashMap::new();
    let mut templated: HashSet<usize> = HashSet::new();
    // Steps 3 and 3a run to a JOINT fixpoint: an anon-layout specialisation's body can call a generic
    // at the caller's packed layout (`(o: { "b": Int32 }) => gen(o)`), which queues a native
    // specialisation after step 3 has drained (#507). (Not re-indented, to keep the diff small.)
    loop {
    while let Some(key) = state.worklist.pop() {
        let (generic_slot, spec_slot, spec_name, subs, callback_devirt) = {
            let info = &state.specs[&key];
            (info.generic_slot, info.slot, info.name.clone(), info.subs.clone(), info.callback_devirt.clone())
        };
        let source = state.generics.get(&generic_slot).unwrap_or_else(|| &state.hof_fns[&generic_slot]);
        let origin = source.origin.clone();
        let mut func = source.func.clone();
        if state.hof_fns.contains_key(&generic_slot) {
            // The only capture of a registered function is itself, which the clone reaches as a
            // top-level symbol.
            if let TypedExpr::Function { captures, .. } = &mut func {
                captures.clear();
            }
        }
        let span = func.span();
        // A concretely declared return, before `subst_expr` may re-sync a numeric one to the body.
        let declared_ret = match &func {
            TypedExpr::Function { ret_type, .. } if !ret_type.contains_type_var() => Some(ret_type.clone()),
            _ => None,
        };
        let generic_sites = collect_generic_operand_sites(&func);
        subst_expr(&mut func, &subs);
        prune_dead_type_arms(&mut func);
        if let TypedExpr::Function { name, body, .. } = &mut func {
            *name = Some(spec_name.clone());
            // Rename inner named closures (e.g. `val inner = () => …` inside the generic body) so
            // each specialization gets distinct LLVM symbols. Without this, `pick$Int32` and
            // `pick$String` would both register `@inner`; codegen's get_function/add_function
            // dedup would keep whichever body landed first, causing the other specialization to
            // run the wrong closure body (misaligned-pointer deref / type mismatch).
            let inner_suffix = spec_name.trim_start_matches(|c: char| c != '$');
            rename_inner_fns(body, inner_suffix);
        }
        // For a CROSS-MODULE generic, the cloned body's free references (sibling calls,
        // intrinsics, the origin module's own imports/vals) and its local slots are numbered in
        // the ORIGIN module's scope — meaningless in the importer. Re-home them: remap every
        // local slot to a fresh importer slot, and rewrite each free reference into an
        // importer-side construct (a Named import binding / merged intrinsic / re-import) that the
        // importer's lowering already knows how to resolve. Must run BEFORE `rewrite_expr` so its
        // re-monomorphization of nested generic calls sees importer-stable slots.
        if let Some(origin_path) = &origin {
            rehome_imported_body(&mut func, origin_path, &mut state);
        }
        // WAVE C: substitute the callback parameter with the named no-capture function `L`. Runs
        // AFTER rehome so the callback param's slot is in the importer's numbering, and BEFORE
        // `rewrite_expr` so the resulting direct `L(item)` call is seen by the call rewriter as an
        // ordinary named call (it lowers to a Direct call via `global_fn_slots`). The substitution
        // reaches into the nested `item => …f…` closure passed to `lin_while`: rewriting `f`→`L`
        // there removes `f` from that closure's capture set (it now names a top-level symbol).
        if let Some(cb) = &callback_devirt {
            apply_callback_devirt(&mut func, cb, generic_slot, &mut state);
            if spec_drops_callback_param(&g_name(&state, generic_slot), origin.as_deref()) {
                if let TypedExpr::Function { params, .. } = &mut func {
                    params.remove(cb.param_index);
                }
            }
        }
        // Re-monomorphize calls inside the now-concrete body (worklist fixpoint). The calls in a
        // re-homed body were checked in its ORIGIN module (stdlib bodies with `lenient_json`), so
        // merge their argument bindings under that module's flag, not the importer's.
        state.lenient_json = match &origin {
            Some(path) => state.imports.get(path).map_or(module_lenient, |m| m.lenient_json),
            None => module_lenient,
        };
        state.current_spec = Some(key.clone());
        state.current_source = Some(generic_slot);
        state.current_origin = origin.clone();
        state.drain_key = Some(key.clone());
        rewrite_expr(&mut func, &mut state);
        state.drain_key = None;
        state.current_source = None;
        state.current_origin = None;
        state.current_spec = None;
        // #508 backstop: the substituted body must be well typed at its concrete types. A violation
        // is a type error at the outermost instantiating call in this module.
        let same_generic_slots: HashSet<usize> =
            state.specs.values().filter(|i| i.generic_slot == generic_slot).map(|i| i.slot).collect();
        if let Some(v) = crate::mono_verify::verify_specialisation(&func, declared_ret.as_ref(), &state.bind_env, state.lenient_json, &generic_sites, &same_generic_slots) {
            let d = instantiation_error(&state, &key, origin.is_none(), v);
            // One error per instantiating call: a chain `h -> g -> f` whose inner bodies fail in
            // turn reports only the first failure found at that call (#525 review).
            let dup = state.diagnostics.iter().any(|e| e.span == d.span && e.message.starts_with("This call instantiates"));
            if !dup {
                state.diagnostics.push(d);
            }
        }
        state.lenient_json = module_lenient;
        let ty = func.ty();
        // Coverage: a CROSS-MODULE specialization's body was cloned from `origin`; its block spans
        // index into the ORIGIN module's source, not the importer's. Record the origin path so
        // lowering can stamp it on the spec's LinFunction and codegen attributes the spec's regions
        // to the generic definition's file (otherwise the imported generic reports 0% coverage even
        // though its instances run).
        if let Some(origin_path) = &origin {
            spec_origins.insert(spec_slot, origin_path.clone());
        }
        materialized.push(TypedStmt::Val {
            slot: spec_slot,
            name: Some(spec_name),
            value: func,
            ty,
            annotated: false,
            span,
        });
    }

    // 3a-D3: Drain the anon-layout specialization worklist: materialize each per-concrete-layout
    // specialisation of an anonymous-structural-param function. The body is cloned, each anon param
    // type replaced with the concrete arg type (so FieldGet/FieldSet in the body uses the concrete
    // record's offsets), and the call is re-examined for further specialization opportunities.
    while let Some(key) = state.anon_worklist.pop() {
        let (fn_slot, spec_slot, spec_name, layouts) = {
            let info = &state.anon_specs[&key];
            (info.fn_slot, info.slot, info.name.clone(), info.layouts.clone())
        };
        let origin = state.anon_fns[&fn_slot].origin.clone();
        let mut func = state.anon_fns[&fn_slot].func.clone();
        let span = func.span();
        let spec_ret = anon_spec_ret(fn_slot, &layouts, &state);
        // D3 cross-module: re-home the cloned body into the importing module's slot space, exactly
        // like generic specializations. Runs BEFORE the substitution, which tells module-level
        // callees and intrinsics apart by their importer slots, and before `rewrite_expr`, so nested
        // call rewrites see importer-stable slots. Local (same-module) anon specs skip this step.
        if let Some(origin_path) = &origin {
            rehome_imported_body(&mut func, origin_path, &mut state);
        }
        // Substitute the anon types throughout the body, each param at its own layout. The result
        // type is `anon_spec_ret`, which every call repointed here already carries (`anon_spec_call`,
        // #507); a body value of another type is converted by the return.
        let intrinsics: HashSet<usize> = module_intrinsic_slots.iter().copied().chain(state.rehomed_intrinsics.keys().copied()).collect();
        let mut anon_subst = AnonSubst::new(&func, &layouts, intrinsics);
        // The spec's signature is its declared one except at the layout params (the repointed
        // call's `spec_fn_ty`): every other param keeps its declared type in the body too.
        if let TypedExpr::Function { params, body, .. } = &func {
            for (i, p) in params.iter().enumerate() {
                if !layouts.iter().any(|(li, _)| *li == i) && anon_subst.changes(&p.ty) {
                    anon_subst.fixed.insert(p.slot);
                }
            }
            let generics: HashSet<usize> = state.generics.keys().chain(state.aliases.keys()).copied().collect();
            freeze_escaping_closures(body, &generics, &mut anon_subst);
        }
        subst_expr_anon(&mut func, &anon_subst);
        if let TypedExpr::Function { ret_type, body, .. } = &mut func {
            if anon_key(&body.ty()) != anon_key(&spec_ret) {
                sink_result_conversion(body, &spec_ret);
            }
            for_each_return_mut(body, &mut |v| sink_result_conversion(v, &spec_ret));
            *ret_type = spec_ret;
        }
        if let TypedExpr::Function { name, body, .. } = &mut func {
            *name = Some(spec_name.clone());
            // Rename inner named functions (nested closures/lambdas) with the spec's layout
            // suffix so they get distinct LLVM symbol names from the original body's inner
            // functions. Without this, the spec's `val get = () => …` and the original's `val
            // get = () => …` both register the LLVM symbol "get"; codegen's
            // `get_function`/`add_function` deduplication reuses the first body (sealed offset
            // reads) for both → garbage when the original is called with an unsealed argument.
            let inner_suffix = spec_name.trim_start_matches(|c: char| c != '$');
            rename_inner_fns(body, inner_suffix);
        }
        // Re-run the call rewriter so any generic calls inside the specialised body are handled.
        // A re-homed body's calls were checked in its ORIGIN module: merge their argument bindings
        // under that module's `lenient_json`, as the generic drain does.
        state.lenient_json = match &origin {
            Some(path) => state.imports.get(path).map_or(module_lenient, |m| m.lenient_json),
            None => module_lenient,
        };
        state.current_source = Some(fn_slot);
        state.current_origin = origin.clone();
        state.in_anon_spec = true;
        rewrite_expr(&mut func, &mut state);
        state.in_anon_spec = false;
        state.current_source = None;
        state.current_origin = None;
        state.lenient_json = module_lenient;
        let ty = func.ty();
        materialized.push(TypedStmt::Val {
            slot: spec_slot,
            name: Some(spec_name),
            value: func,
            ty,
            annotated: false,
            span,
        });
    }
    if state.worklist.is_empty() && state.anon_worklist.is_empty() {
        // The kept originals are only known once the specialisation fixpoint has drained; specialise
        // concrete calls in each newly kept one (import compilation does this up front) and drain
        // again, since that can queue further specialisations or keep further originals.
        if !keep_all_originals && specialise_kept_originals(&mut stmts, &mut state, &mut templated) {
            continue;
        }
        break;
    }
    }

    materialized.append(&mut state.lifted_callbacks);
    spec_origins.extend(std::mem::take(&mut state.lifted_origins));
    // Deterministic order so codegen/IR output is stable across runs.
    materialized.sort_by_key(|s| if let TypedStmt::Val { slot, .. } = s { *slot } else { 0 });

    // 3b. A generic function used as a FIRST-CLASS VALUE that escapes (e.g. passed as an argument
    //     to another function, `apply(f, 5)`) cannot be monomorphized: there is no single concrete
    //     type to specialize at, and emitting the bare generic as a closure value would feed
    //     codegen a half-typed function (the historical malformed-IR / parameter-type-mismatch).
    //     Detect any surviving generic/alias `LocalGet` that is not (a) the direct callee of a
    //     boxed-fallback call or (b) the RHS of a plain alias `val`, and report a clear diagnostic
    //     rather than letting codegen emit broken IR. (Out of single-module Phase 0/3.5 scope.)
    let generic_slots: std::collections::HashSet<usize> = state.generics.keys().copied().collect();
    let alias_slots: std::collections::HashSet<usize> = state.aliases.keys().copied().collect();
    let mut value_use: Option<(usize, lin_common::Span)> = None;
    let scanned = stmts.iter().filter(|s| !is_dropped_generic_original(s, &generic_slots, &state, keep_all_originals));
    for stmt in scanned.chain(materialized.iter()) {
        scan_value_uses(stmt, &generic_slots, &alias_slots, &mut |slot, span| {
            if value_use.is_none() {
                value_use = Some((slot, span));
            }
        });
    }
    if let Some((slot, span)) = value_use {
        let gslot = if generic_slots.contains(&slot) { slot } else { state.aliases[&slot] };
        let name = state.generics[&gslot].name.clone();
        state.diagnostics.push(
            Diagnostic::error(span, format!(
                "generic function '{}' is used as a first-class value here, which is not supported",
                name
            ))
            .with_help("call the generic directly (e.g. `f(x)`) so it can be monomorphized to a concrete type".to_string())
        );
    }

    // 4. Drop generic originals that are no longer referenced. An original is KEPT when it is still
    //    used: either directly as a first-class value, or as the target of a boxed-fallback call.
    //    `keep_all_originals` (import compilation) additionally keeps EVERY local generic original
    //    so that an external importer that doesn't specialize a call still resolves the boxed
    //    `{module_key}_{name}` symbol. (Cross-module re-homed generics — `origin.is_some()` — are
    //    never emitted as locals anyway; only this module's own generics are subject to the drop.)
    let keep: std::collections::HashSet<usize> = state
        .used_generic_slots
        .union(&state.boxed_fallback_used)
        .copied()
        .collect();
    stmts.retain(|stmt| {
        if let TypedStmt::Val { slot, value: TypedExpr::Function { .. }, .. } = stmt {
            if generic_slots.contains(slot) {
                return keep_all_originals || keep.contains(slot);
            }
        }
        true
    });

    // Merge any intrinsic slots discovered while re-homing cross-module bodies into the module's
    // intrinsic map, so lowering resolves them (e.g. `lin_array_allocate`, `lin_for`).
    for (slot, name) in &state.rehomed_intrinsics {
        module.intrinsics.insert(*slot, name.clone());
    }

    // Prepend the re-homed import statements (sibling/foreign/val bindings of the origin modules)
    // so lowering's Import pre-pass registers their Named symbols before the specializations that
    // call them are lowered.
    let rehomed = std::mem::take(&mut state.rehomed_imports);

    // Insert specializations after the originals. Order is immaterial — top-level function `val`s
    // are forward-declared by slot in lowering.
    stmts.extend(materialized);
    let mut final_stmts = rehomed;
    final_stmts.extend(stmts);
    module.statements = final_stmts;
    module.spec_origins = spec_origins;
    // Report in source order: the worklist drains specialisations last-in first-out, so the
    // instantiation errors were collected back to front (#525 review).
    let mut diags = state.diagnostics;
    diags.sort_by_key(|d| (d.span.file_id, d.span.start));
    diags
}

/// Find an exported top-level function `val name = <Function>` in `module` by name, returning a
/// clone of its `TypedExpr::Function`. Used to pull an imported generic's body into the importer.
///
/// For ADR-014 overload sets, pass the import binding's `symbol` (the mangled LLVM name stored in
/// `TypedExpr::Function.name`) as `exact_symbol` to pin the lookup to the correct overload member.
/// When `exact_symbol` is `Some`, the `TypedExpr::Function.name` must match it exactly; otherwise
/// the first function with a matching `TypedStmt::Val.name` is returned (the pre-overload behaviour).
fn find_exported_fn(module: &TypedModule, name: &str, exact_symbol: Option<&str>) -> Option<TypedExpr> {
    module.statements.iter().find_map(|s| match s {
        TypedStmt::Val { name: Some(n), value: value @ TypedExpr::Function { .. }, .. } if n == name => {
            // For an overload import (exact_symbol is Some), only return this body if its emitted
            // LLVM symbol matches the requested mangled symbol. This prevents the import of one
            // overload member from accidentally picking up a sibling member's body.
            if let Some(sym) = exact_symbol {
                if let TypedExpr::Function { name: fn_name, .. } = value {
                    if fn_name.as_deref() != Some(sym) {
                        return None;
                    }
                }
            }
            Some(value.clone())
        }
        _ => None,
    })
}

// ---------------------------------------------------------------------------
// Cross-module body re-homing
// ---------------------------------------------------------------------------

/// How a free (non-local) slot referenced inside a re-homed cross-module body resolves in the
/// origin module — used to pick the importer-side construct it should be rewritten into.
/// If `ty` is a combinator's iterable-union parameter `T[] | Iterator | Stream` (in any order),
/// return the quantified element TypeVar id of the `T[]` arm. Used to default `T` to the `AnyVal`
/// wildcard when such a parameter is applied to an OPAQUE `Iterator`/`Stream` argument that carries
/// no static element type. Only fires for the exact iterable-union shape (an `Array(TypeVar)` arm
/// alongside `Iterator`/`Stream` arms); a plain `T[]` param is NOT matched (its `T` binds normally
/// from the array's element type).
fn iterable_union_elem_tv(ty: &Type) -> Option<u32> {
    let Type::Union(arms) = ty else { return None };
    let mut has_iter_or_stream = false;
    let mut elem_id = None;
    for arm in arms {
        match arm {
            Type::Array(inner) => {
                if let Type::TypeVar(id) = **inner {
                    if id >= GENERIC_TV_BASE && id != u32::MAX {
                        elem_id = Some(id);
                    }
                }
            }
            Type::Iterator(_) | Type::Stream(_) => has_iter_or_stream = true,
            _ => {}
        }
    }
    if has_iter_or_stream { elem_id } else { None }
}

/// True if a cross-module generic's body has a FREE reference to a top-level mutable `var` of its
/// origin module (e.g. `std/random`'s global `g: Rng` read by `pick`/`shuffled`). Such a global is
/// genuine shared state living in the origin module; a native specialization clones the body into
/// the IMPORTER, where that global is NOT in scope — `classify_origin_slot` cannot re-home a `Var`
/// (it has no exported symbol), so the reference is silently dropped (its `LocalGet` produces no
/// value → the call to a function taking it loses an argument → codegen arity error). Detecting this
/// lets the caller route to the boxed (type-erased) fallback, which keeps the original body in the
/// origin module where the global resolves.
fn body_refs_origin_global_var(body: &TypedExpr, origin: &TypedModule) -> bool {
    // Origin top-level `var` slots (the genuine module globals).
    let mut origin_var_slots = std::collections::HashSet::new();
    for stmt in &origin.statements {
        if let TypedStmt::Var { slot, .. } = stmt {
            origin_var_slots.insert(*slot);
        }
    }
    if origin_var_slots.is_empty() {
        return false;
    }
    // Slots bound locally inside the body (params/vals/vars) are not the origin globals.
    let mut locals = std::collections::HashSet::new();
    collect_local_slots(body, &mut locals);
    let mut found = false;
    walk_local_slot_refs(body, &mut |slot| {
        if origin_var_slots.contains(&slot) && !locals.contains(&slot) {
            found = true;
        }
    });
    found
}

/// Visit every `LocalGet`/`LocalSet` slot referenced anywhere in `expr`.
fn walk_local_slot_refs(expr: &TypedExpr, f: &mut impl FnMut(usize)) {
    match expr {
        TypedExpr::LocalGet { slot, .. } | TypedExpr::LocalSet { slot, .. } => f(*slot),
        _ => {}
    }
    for_each_child(expr, &mut |c| walk_local_slot_refs(c, f));
}

enum OriginRef {
    /// An intrinsic (origin's `intrinsics[slot]` = name). Merged into the importer's intrinsic map.
    Intrinsic(String),
    /// A top-level function/val (or import-of-import) that resolves to a `Named` export of some
    /// module. `path` is the module that actually DEFINES the symbol (the origin module itself for
    /// a local sibling, or the origin's own import source for an import-of-import — the symbol lives
    /// under THAT module's mangled prefix, never the intermediate importer's).
    ///
    /// `symbol` is the exact mangled symbol of one member of an overload set (ADR-014); `None` for
    /// an ordinary export, whose symbol derives from `name`.
    Sibling { path: String, name: String, ty: Type, is_value: bool, symbol: Option<String> },
    /// A foreign (FFI) binding `name` with type `ty`. Re-declared as a ForeignImport so the raw
    /// symbol resolves.
    Foreign(String, Type),
}

/// Classify an origin-module slot. Returns `None` for a slot that is local to the function body
/// (param / inner `val`/`var`/destructure) — those are slot-remapped, not re-imported.
///
/// `origin_path` is the module the body came from. For an import-of-import (the origin module
/// itself imported the name from elsewhere), the resolved `Sibling.path` is the SOURCE module that
/// defines the symbol — the symbol lives under that module's mangled prefix, never the
/// intermediate's. This is what makes `helpers.lin`'s `import { for, push } from "std/array"`
/// re-home to `std_array_for` / `std_array_push`, not the non-existent `._helpers_for`.
fn classify_origin_slot(
    origin: &TypedModule,
    origin_path: &str,
    slot: usize,
    imports: &HashMap<String, TypedModule>,
) -> Option<OriginRef> {
    if let Some(name) = origin.intrinsics.get(&slot) {
        return Some(OriginRef::Intrinsic(name.clone()));
    }
    for stmt in &origin.statements {
        match stmt {
            TypedStmt::Val { slot: s, name: Some(name), value, ty, .. } if *s == slot => {
                // A thin intrinsic wrapper (`for = (it, f) => lin_for(it, f)`,
                // `push = (a, x) => lin_push(a, x)`, `length = (x) => lin_length(x)`) is INLINED to
                // the underlying intrinsic. This is the flat-array lever: routing the re-homed body
                // through the polymorphic `lin_*` builtin (which dispatches on the array's concrete
                // runtime element type) keeps Int32 elements unboxed, whereas a `Named` call to the
                // boxed `{key}_{name}` wrapper would force the uniform boxed-Function/TaggedVal
                // element ABI — defeating the specialization (and, for `for`'s callback, mismatching
                // the concrete-element closure → a tagged-value misread at runtime).
                if let Some(intr) = thin_intrinsic_wrapper(origin, value) {
                    return Some(OriginRef::Intrinsic(intr));
                }
                // Otherwise: a real sibling, resolved through a Named symbol under the origin's
                // mangled prefix (`{key}_{name}` for fns, `{key}_{name}__valref` for non-fn vals).
                let overloaded = origin
                    .statements
                    .iter()
                    .filter(|s| matches!(s, TypedStmt::Val { name: Some(n), .. } if n == name))
                    .count()
                    > 1;
                let symbol = match value {
                    TypedExpr::Function { name: Some(f), .. } if overloaded => Some(f.clone()),
                    _ => None,
                };
                return Some(OriginRef::Sibling {
                    path: origin_path.to_string(),
                    name: name.clone(),
                    ty: ty.clone(),
                    is_value: !matches!(value, TypedExpr::Function { .. }),
                    symbol,
                });
            }
            TypedStmt::ForeignImport { bindings, .. } => {
                for b in bindings {
                    if b.slot == slot {
                        return Some(OriginRef::Foreign(b.name.clone(), b.ty.clone()));
                    }
                }
            }
            TypedStmt::Import { path, bindings, .. } => {
                for b in bindings {
                    if b.slot == slot {
                        // Import-of-import: the symbol is defined by `path` (the source module),
                        // not by `origin_path`. If the SOURCE module defines it as a thin intrinsic
                        // wrapper (`push = <T>(a, x) => lin_push(a, x)`), INLINE it to the intrinsic —
                        // exactly as the direct-sibling arm does. Without this, a generic re-homed
                        // body that calls a re-exported thin wrapper (e.g. `helpers.lin`'s
                        // `import { push } from "std/array"` used inside a generic `mymap<T,U>`)
                        // re-homes to the boxed `std_array_push` $AnyVal specialization, which routes a
                        // monomorphized FLAT `Int32[]` element through `lin_array_push_tagged` (a
                        // 16-byte tagged write into a 4-byte flat slot → heap-buffer-overflow). The
                        // intrinsic dispatches on the array's concrete runtime element type, keeping
                        // the flat representation correct.
                        if let Some(src) = imports.get(path) {
                            // ADR-014: for an overload member `b.symbol` holds the exact mangled
                            // LLVM symbol; use it to select the correct overload body so a
                            // re-homed body that references one overload member is not routed to
                            // a sibling member that happens to be a thin intrinsic wrapper.
                            if let Some(intr) = src.statements.iter().find_map(|s| match s {
                                TypedStmt::Val { name: Some(n), value, .. } if *n == b.name => {
                                    // Pin to the exact overload body when a mangled symbol is present.
                                    if let Some(sym) = b.symbol.as_deref() {
                                        if let TypedExpr::Function { name: fn_name, .. } = value {
                                            if fn_name.as_deref() != Some(sym) {
                                                return None;
                                            }
                                        }
                                    }
                                    thin_intrinsic_wrapper(src, value)
                                }
                                _ => None,
                            }) {
                                return Some(OriginRef::Intrinsic(intr));
                            }
                        }
                        // Re-home the reference to that source module as a sibling Named call.
                        return Some(OriginRef::Sibling {
                            path: path.clone(),
                            name: b.name.clone(),
                            ty: b.ty.clone(),
                            is_value: b.is_value,
                            symbol: b.symbol.clone(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// If `value` is a thin intrinsic wrapper — a function whose body is exactly a call to an origin
/// intrinsic `lin_X` forwarding its parameters 1:1 in order (modulo a transparent `Coerce`/`Block`
/// wrapper) — return the intrinsic name `lin_X`. Used to INLINE such wrappers (`for`, `push`,
/// `length`, …) to the intrinsic when re-homing, so the polymorphic builtin's concrete-element
/// dispatch is preserved. Returns `None` for any non-trivial body.
fn thin_intrinsic_wrapper(origin: &TypedModule, value: &TypedExpr) -> Option<String> {
    let TypedExpr::Function { params, body, .. } = value else { return None };
    // Unwrap a transparent trailing-expression Block or a Coerce around the call.
    let mut inner = body.as_ref();
    loop {
        match inner {
            TypedExpr::Block { stmts, expr, .. } if stmts.is_empty() => inner = expr,
            TypedExpr::Coerce { expr, .. } => inner = expr,
            _ => break,
        }
    }
    let TypedExpr::Call { func, args, .. } = inner else { return None };
    // Callee must be an intrinsic LocalGet of THIS module.
    let TypedExpr::LocalGet { slot, .. } = func.as_ref() else { return None };
    let intr = origin.intrinsics.get(slot)?;
    // Arguments must be exactly the params, in order, by slot (each possibly Coerce-wrapped).
    if args.len() != params.len() {
        return None;
    }
    for (a, p) in args.iter().zip(params.iter()) {
        let mut ai = a;
        while let TypedExpr::Coerce { expr, .. } = ai {
            ai = expr;
        }
        match ai {
            TypedExpr::LocalGet { slot: s, .. } if *s == p.slot => {}
            _ => return None,
        }
    }
    Some(intr.clone())
}

/// Collect every slot that is BOUND locally within a function body: its own params, plus any
/// `val`/`var`/destructure slot introduced inside (including nested functions' params/captures
/// targets). These are remapped to fresh importer slots; everything else is a free reference.
fn collect_local_slots(func: &TypedExpr, out: &mut std::collections::HashSet<usize>) {
    if let TypedExpr::Function { params, body, .. } = func {
        for p in params {
            out.insert(p.slot);
        }
        collect_local_slots_expr(body, out);
    }
}

fn collect_local_slots_expr(expr: &TypedExpr, out: &mut std::collections::HashSet<usize>) {
    match expr {
        TypedExpr::Function { params, body, .. } => {
            for p in params { out.insert(p.slot); }
            collect_local_slots_expr(body, out);
        }
        TypedExpr::Block { stmts, expr, .. } => {
            for s in stmts { collect_local_slots_stmt(s, out); }
            collect_local_slots_expr(expr, out);
        }
        TypedExpr::Match { arms, .. } => {
            for arm in arms {
                if let TypedMatchPattern::Is(p) | TypedMatchPattern::Has(p) = &arm.pattern {
                    pattern_slots(p, &mut |slot| { out.insert(slot); });
                }
            }
            for_each_child(expr, &mut |c| collect_local_slots_expr(c, out));
        }
        _ => for_each_child(expr, &mut |c| collect_local_slots_expr(c, out)),
    }
}

/// Visit every slot a match pattern binds (identifier bindings, object-field bindings, rest slots).
fn pattern_slots(pat: &TypedPattern, f: &mut dyn FnMut(usize)) {
    match pat {
        TypedPattern::Binding(slot, _, _) => f(*slot),
        TypedPattern::Object { fields, rest, .. } => {
            for fld in fields {
                if let Some(s) = fld.binding_slot { f(s); }
                if let Some(tt) = &fld.type_test { pattern_slots(tt, f); }
            }
            if let Some(s) = rest { f(*s); }
        }
        TypedPattern::Array { elements, rest, .. } => {
            for e in elements { pattern_slots(e, f); }
            if let Some(s) = rest { f(*s); }
        }
        _ => {}
    }
}

fn pattern_slots_mut(pat: &mut TypedPattern, f: &mut dyn FnMut(&mut usize)) {
    match pat {
        TypedPattern::Binding(slot, _, _) => f(slot),
        TypedPattern::Object { fields, rest, .. } => {
            for fld in fields {
                if let Some(s) = fld.binding_slot.as_mut() { f(s); }
                if let Some(tt) = fld.type_test.as_mut() { pattern_slots_mut(tt, f); }
            }
            if let Some(s) = rest { f(s); }
        }
        TypedPattern::Array { elements, rest, .. } => {
            for e in elements { pattern_slots_mut(e, f); }
            if let Some(s) = rest { f(s); }
        }
        _ => {}
    }
}

fn collect_local_slots_stmt(stmt: &TypedStmt, out: &mut std::collections::HashSet<usize>) {
    match stmt {
        TypedStmt::Val { slot, value, .. } | TypedStmt::Var { slot, value, .. } => {
            out.insert(*slot);
            collect_local_slots_expr(value, out);
        }
        TypedStmt::Destructure { obj_slot, value, fields, rest, .. } => {
            out.insert(*obj_slot);
            for (_, s, _) in fields { out.insert(*s); }
            if let Some(s) = rest { out.insert(*s); }
            collect_local_slots_expr(value, out);
        }
        TypedStmt::ArrayDestructure { arr_slot, value, elements, rest, .. } => {
            out.insert(*arr_slot);
            for (_, s, _) in elements { out.insert(*s); }
            if let Some((s, _)) = rest { out.insert(*s); }
            collect_local_slots_expr(value, out);
        }
        TypedStmt::Expr(e) => collect_local_slots_expr(e, out),
        TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => {}
    }
}

/// Re-home a cloned cross-module generic body into the importing module.
///
/// 1. Every locally-bound slot (params, inner `val`/`var`, destructure targets) is remapped to a
///    FRESH importer slot, so it can't collide with the importer's own slots or with another
///    specialization minted from the same/another origin module.
/// 2. Every FREE slot (a reference to the origin module's own scope — a sibling function, an
///    intrinsic, a foreign binding, or a non-function val) is rewritten to a fresh importer slot
///    that is registered with the importer via either a synthesised `TypedStmt::Import` /
///    `ForeignImport` (so lowering issues a `Named` call to the origin module's exported symbol)
///    or a merged intrinsic-slot entry. References are deduped per (origin, name) so one binding
///    serves all uses across all specializations.
fn rehome_imported_body(func: &mut TypedExpr, origin_path: &str, state: &mut MonoState<'_>) {
    let origin = match state.imports.get(origin_path) {
        Some(m) => m.clone(),
        None => return,
    };
    // 1. Determine which slots are local to this body.
    let mut locals = std::collections::HashSet::new();
    collect_local_slots(func, &mut locals);

    // 2. Build the slot remap: locals → fresh importer slots; frees → fresh importer slots backed
    //    by a re-homed binding/intrinsic. Done lazily during the rewrite walk.
    let mut remap: HashMap<usize, usize> = HashMap::new();
    for &local in &locals {
        let fresh = state.next_slot;
        state.next_slot += 1;
        remap.insert(local, fresh);
    }

    // 3. Resolve (or mint) the importer slot for a free origin slot, registering the matching
    //    importer-side binding the first time it is seen.
    rehome_walk(func, &origin, origin_path, &locals, &mut remap, state);
}

// NOTE: `rename_inner_fns` (the shared inner-closure symbol de-collision pass — see its definition
// earlier in this file) is called by ALL THREE spec drains: the generic axis, the Wave-C
// CallbackDevirt axis, and the D3a anonymous-structural-parameter axis. Every new spec axis MUST
// call it with that spec's suffix, or specialisations with inner named closures silently run each
// other's bodies (the pre-2026-06 generic-axis crash class).

/// WAVE C callback devirt: rewrite the cloned spec body so the callback parameter is replaced by a
/// direct reference to the named no-capture function `L`. `func` is the freshly-cloned-and-rehomed
/// spec `Function`; `cb.param_index` selects the callback parameter (its slot is read from `func`'s
/// own param list, already in importer numbering). Every `LocalGet` of that slot becomes a
/// `LocalGet` of `cb.l_slot` (typed as `L`), and any call THROUGH that slot is truncated to `L`'s
/// arity (a predicate `(T) => Boolean` passed where the body calls `f(item, idx)`). References inside
/// the nested `item => …f…` closure are rewritten too, and `f` drops out of that closure's capture
/// set — it now names a top-level symbol, not a captured slot, so the per-element call lowers Direct.
fn apply_callback_devirt(func: &mut TypedExpr, cb: &CallbackDevirt, self_slot: usize, state: &MonoState<'_>) {
    let TypedExpr::Function { params, body, .. } = func else { return };
    let Some(cb_param) = params.get(cb.param_index) else { return };
    let cb_slot = cb_param.slot;
    let l_ty = match state.no_capture_fn_slots.get(&cb.l_slot) {
        Some(t) => t.clone(),
        None => return,
    };
    devirt_walk(body, cb_slot, cb.l_slot, &l_ty, cb.l_arity);
    clear_diverging_tail_calls(body, cb, self_slot);
}

/// A self-recursive tail call is compiled as a jump back to the function's entry with the callback
/// parameter overwritten. The devirtualised body no longer reads that parameter, so a tail call of
/// `self_slot` that passes anything other than the substituted function must be an ordinary call.
/// Nested functions have their own tail positions and are left alone.
fn clear_diverging_tail_calls(expr: &mut TypedExpr, cb: &CallbackDevirt, self_slot: usize) {
    if let TypedExpr::Call { func, args, is_tail, .. } = expr {
        let self_call = matches!(func.as_ref(), TypedExpr::LocalGet { slot, .. } if *slot == self_slot);
        let keeps = matches!(args.get(cb.param_index), Some(TypedExpr::LocalGet { slot, .. }) if *slot == cb.l_slot);
        if *is_tail && self_call && !keeps {
            *is_tail = false;
        }
    }
    for_each_child_mut(expr, &mut |c| {
        if !matches!(c, TypedExpr::Function { .. }) {
            clear_diverging_tail_calls(c, cb, self_slot);
        }
    });
}

/// The slot under which the imported generic bound at importer slot `import_slot` is defined in its
/// origin module, or `None` when that cannot be determined unambiguously.
fn origin_fn_slot(state: &MonoState<'_>, origin: &str, import_slot: usize) -> Option<usize> {
    let generic = state.generics.get(&import_slot)?;
    let name = &generic.name;
    let symbol = match &generic.func {
        TypedExpr::Function { name, .. } => name.as_deref(),
        _ => None,
    };
    let module = state.imports.get(origin)?;
    let mut found = module.statements.iter().filter_map(|st| match st {
        TypedStmt::Val { slot, name: Some(n), value: TypedExpr::Function { name: sym, .. }, .. }
            if n == name && (symbol.is_none() || sym.as_deref() == symbol) =>
        {
            Some(*slot)
        }
        _ => None,
    });
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

fn has_tail_call(expr: &TypedExpr) -> bool {
    if matches!(expr, TypedExpr::Call { is_tail: true, .. }) {
        return true;
    }
    let mut found = false;
    for_each_child(expr, &mut |c| {
        if !found && !matches!(c, TypedExpr::Function { .. }) {
            found = has_tail_call(c);
        }
    });
    found
}

/// True when every self tail call of `self_slot` in `body` (outside nested functions) passes each
/// function-typed parameter through unchanged; otherwise a clone with one callback fixed would
/// turn that loop into ordinary recursion between specialisations.
fn self_tail_calls_forward_callbacks(body: &TypedExpr, self_slot: usize, params: &[TypedParam]) -> bool {
    if let TypedExpr::Call { func, args, is_tail: true, .. } = body {
        if matches!(func.as_ref(), TypedExpr::LocalGet { slot, .. } if *slot == self_slot) {
            let forwarded = params.iter().enumerate().all(|(i, p)| {
                !matches!(p.ty, Type::Function { .. })
                    || matches!(args.get(i), Some(TypedExpr::LocalGet { slot, .. }) if *slot == p.slot)
            });
            if !forwarded {
                return false;
            }
        }
    }
    let mut ok = true;
    for_each_child(body, &mut |c| {
        if ok && !matches!(c, TypedExpr::Function { .. }) {
            ok = self_tail_calls_forward_callbacks(c, self_slot, params);
        }
    });
    ok
}

/// Recursive worker for `apply_callback_devirt`. Rewrites `LocalGet{cb_slot}` → `LocalGet{l_slot}`,
/// truncates calls through the callback slot to `l_arity` args, and removes the callback from any
/// nested closure's capture set.
fn devirt_walk(expr: &mut TypedExpr, cb_slot: usize, l_slot: usize, l_ty: &Type, l_arity: usize) {
    // A call THROUGH the callback slot: repoint the callee to `L` and truncate args to `L`'s arity.
    if let TypedExpr::Call { func, args, .. } = expr {
        if let TypedExpr::LocalGet { slot, .. } = func.as_ref() {
            if *slot == cb_slot {
                if let TypedExpr::LocalGet { slot, ty, .. } = func.as_mut() {
                    *slot = l_slot;
                    *ty = l_ty.clone();
                }
                if args.len() > l_arity {
                    args.truncate(l_arity);
                }
            }
        }
    }
    // Drop the callback from any nested closure's capture set — it now references a top-level symbol.
    if let TypedExpr::Function { captures, .. } = expr {
        captures.retain(|c| c.outer_slot != cb_slot);
    }
    // Rewrite a bare reference (non-call use, or the callee just repointed above is now `l_slot`).
    if let TypedExpr::LocalGet { slot, ty, .. } = expr {
        if *slot == cb_slot {
            *slot = l_slot;
            *ty = l_ty.clone();
        }
    }
    for_each_child_mut(expr, &mut |c| devirt_walk(c, cb_slot, l_slot, l_ty, l_arity));
}

/// Resolve the importer slot a free origin slot should be rewritten to, minting + registering the
/// re-homed binding/intrinsic on first encounter (deduped per origin+name).
fn rehome_free_slot(
    origin_slot: usize,
    origin: &TypedModule,
    origin_path: &str,
    state: &mut MonoState<'_>,
) -> Option<usize> {
    let origin_ref = classify_origin_slot(origin, origin_path, origin_slot, state.imports)?;
    match origin_ref {
        OriginRef::Intrinsic(name) => {
            // Intrinsics are global runtime builtins — dedupe by name alone (not per-origin) so a
            // single merged intrinsic slot serves every re-homed body that uses it.
            let key = (String::new(), name.clone());
            if let Some(&s) = state.rehome_intrinsic_cache.get(&key) {
                return Some(s);
            }
            let fresh = state.next_slot;
            state.next_slot += 1;
            state.rehome_intrinsic_cache.insert(key, fresh);
            state.rehomed_intrinsics.insert(fresh, name);
            Some(fresh)
        }
        OriginRef::Sibling { path, name, ty, is_value, symbol } => {
            let fresh = rehome_import_binding(&path, &name, ty, false, is_value, symbol.clone(), state)?;
            register_rehomed_anon_fn(fresh, &path, &name, symbol.as_deref(), state);
            Some(fresh)
        }
        OriginRef::Foreign(name, ty) => {
            rehome_import_binding(origin_path, &name, ty, true, false, None, state)
        }
    }
}

/// The lowest slot registered for the same imported function as `slot` (same origin, name and
/// overload symbol): a direct import and a re-homed sibling reference register one function under
/// different importer slots, and specialising through each would emit the same layout twice.
fn canonical_anon_slot(slot: usize, state: &MonoState<'_>) -> usize {
    let Some(af) = state.anon_fns.get(&slot) else { return slot };
    if af.origin.is_none() {
        return slot;
    }
    state
        .anon_fns
        .iter()
        .filter(|(_, o)| o.origin == af.origin && o.name == af.name && o.symbol == af.symbol)
        .map(|(s, _)| *s)
        .min()
        .unwrap_or(slot)
}

/// A re-homed sibling reference (`b1` inside an imported `b2 = (o: { "b": Int32 }) => b1(o)`) that
/// names an anonymous-structural-param function is registered under its fresh importer slot,
/// exactly as a direct import of it is (step 1a). The call through it in the cloned body is then
/// re-specialised at the caller's layout, as the same-module chain is. Unregistered, it called the
/// origin's open-ABI symbol while the specialised body typed its result at the packed layout: a map
/// read as a packed record (#507 review). (A GENERIC sibling is registered by
/// `rehome_import_binding` itself.) Replaced exports and overloaded names keep their plain call,
/// as generic siblings do.
fn register_rehomed_anon_fn(slot: usize, path: &str, name: &str, symbol: Option<&str>, state: &mut MonoState<'_>) {
    if state.anon_fns.contains_key(&slot) || state.generics.contains_key(&slot) {
        return;
    }
    if state.replaced.get(path).is_some_and(|s| s.contains(name)) {
        return;
    }
    let Some(module) = state.imports.get(path) else { return };
    let defs = module.statements.iter().filter(|s| matches!(s, TypedStmt::Val { name: Some(n), .. } if n == name)).count();
    if defs != 1 && symbol.is_none() {
        return;
    }
    let Some(func) = find_exported_fn(module, name, symbol) else { return };
    let TypedExpr::Function { params, .. } = &func else { return };
    if params.iter().any(|p| mentions_generic_tv(&p.ty)) || !params.iter().any(|p| is_anon_struct_param(&p.ty)) {
        return;
    }
    // The cloned body's origin-numbered slots must not collide with importer slots (step 1b).
    let mut m = 0usize;
    max_slot_expr(&func, &mut m);
    state.next_slot = state.next_slot.max(m + 1);
    state.anon_fns.insert(slot, AnonFn { name: name.to_string(), func, symbol: symbol.map(str::to_string), origin: Some(path.to_string()) });
}

/// The body of `module`'s top-level generic function `name`. An overloaded name (ADR-014) is
/// selected by the member's exact `symbol`; without one a by-name lookup could pick the wrong member.
fn generic_sibling_fn(module: &TypedModule, name: &str, symbol: Option<&str>) -> Option<TypedExpr> {
    let defs = module
        .statements
        .iter()
        .filter(|s| matches!(s, TypedStmt::Val { name: Some(n), .. } if n == name))
        .count();
    if defs != 1 && symbol.is_none() {
        return None;
    }
    let func = find_exported_fn(module, name, symbol)?;
    match &func {
        TypedExpr::Function { params, .. } if params.iter().any(|p| mentions_generic_tv(&p.ty)) => Some(func),
        _ => None,
    }
}

/// Mint (deduped) a fresh importer slot for a re-homed import/foreign binding and append the
/// matching one-binding `TypedStmt::Import`/`ForeignImport` to `rehomed_imports`.
fn rehome_import_binding(
    origin_path: &str,
    name: &str,
    ty: Type,
    foreign: bool,
    is_value: bool,
    symbol: Option<String>,
    state: &mut MonoState<'_>,
) -> Option<usize> {
    let key = (origin_path.to_string(), symbol.clone().unwrap_or_else(|| name.to_string()));
    if let Some(&s) = state.rehome_binding_cache.get(&key) {
        return Some(s);
    }
    // A re-homed reference to a sibling that is itself generic must stay a generic call in the
    // importer so the fixpoint specialises it at this body's concrete types; left as a plain
    // Named call it would run the boxed original against unboxed arguments. Trusted stdlib
    // siblings and replaced exports keep their boxed call.
    let generic_sibling = if foreign
        || origin_path.starts_with("std/")
        || state.replaced.get(origin_path).is_some_and(|s| s.contains(name))
    {
        None
    } else {
        state.imports.get(origin_path).and_then(|m| generic_sibling_fn(m, name, symbol.as_deref()))
    };
    if generic_sibling.is_some() {
        let existing = state
            .generics
            .iter()
            .filter(|(_, g)| {
                g.name == name
                    && g.origin.as_deref() == Some(origin_path)
                    && symbol.as_deref().is_none_or(|sym| {
                        matches!(&g.func, TypedExpr::Function { name: Some(f), .. } if f == sym)
                    })
            })
            .map(|(&slot, _)| slot)
            .min();
        if let Some(slot) = existing {
            state.rehome_binding_cache.insert(key, slot);
            return Some(slot);
        }
    }
    let fresh = state.next_slot;
    state.next_slot += 1;
    state.rehome_binding_cache.insert(key, fresh);
    let span = lin_common::Span::dummy();
    if let Some(func) = generic_sibling {
        let mut m = 0usize;
        max_slot_expr(&func, &mut m);
        state.next_slot = state.next_slot.max(m + 1);
        state.generics.insert(
            fresh,
            GenericFn { name: name.to_string(), func, origin: Some(origin_path.to_string()) },
        );
    }
    if foreign {
        state.rehomed_imports.push(TypedStmt::ForeignImport {
            path: "lin-runtime".to_string(),
            bindings: vec![ForeignSlot { name: name.to_string(), slot: fresh, ty, valid: true }],
            span,
        });
    } else {
        state.rehomed_imports.push(TypedStmt::Import {
            path: origin_path.to_string(),
            bindings: vec![ImportSlot { name: name.to_string(), slot: fresh, ty, symbol, is_value }],
            span,
        });
    }
    Some(fresh)
}

/// Rewrite slots throughout a cloned body: locals via `remap`, frees via `rehome_free_slot`
/// (registering the importer binding on first encounter and extending `remap`).
fn rehome_walk(
    expr: &mut TypedExpr,
    origin: &TypedModule,
    origin_path: &str,
    locals: &std::collections::HashSet<usize>,
    remap: &mut HashMap<usize, usize>,
    state: &mut MonoState<'_>,
) {
    // Resolve a single slot to its importer-side target, minting bindings as needed.
    fn resolve(
        slot: usize,
        origin: &TypedModule,
        origin_path: &str,
        locals: &std::collections::HashSet<usize>,
        remap: &mut HashMap<usize, usize>,
        state: &mut MonoState<'_>,
    ) -> usize {
        if let Some(&s) = remap.get(&slot) {
            return s;
        }
        if locals.contains(&slot) {
            // A local we somehow hadn't pre-mapped (shouldn't happen — pre-seeded). Mint one.
            let fresh = state.next_slot;
            state.next_slot += 1;
            remap.insert(slot, fresh);
            return fresh;
        }
        if let Some(fresh) = rehome_free_slot(slot, origin, origin_path, state) {
            remap.insert(slot, fresh);
            fresh
        } else {
            // Unknown free slot (e.g. a forward-declared origin global not classified). Leave it;
            // lowering will treat it as an out-of-scope placeholder. Record identity to avoid loop.
            remap.insert(slot, slot);
            slot
        }
    }

    match expr {
        TypedExpr::LocalGet { slot, .. } | TypedExpr::LocalSet { slot, .. } => {
            *slot = resolve(*slot, origin, origin_path, locals, remap, state);
        }
        TypedExpr::Function { params, captures, .. } => {
            for p in params.iter_mut() {
                p.slot = resolve(p.slot, origin, origin_path, locals, remap, state);
            }
            for c in captures.iter_mut() {
                c.outer_slot = resolve(c.outer_slot, origin, origin_path, locals, remap, state);
            }
        }
        _ => {}
    }
    // Slots bound by match-arm patterns are locals of the cloned body too.
    if let TypedExpr::Match { arms, .. } = expr {
        for arm in arms.iter_mut() {
            if let TypedMatchPattern::Is(p) | TypedMatchPattern::Has(p) = &mut arm.pattern {
                pattern_slots_mut(p, &mut |slot| {
                    *slot = resolve(*slot, origin, origin_path, locals, remap, state);
                });
            }
        }
    }
    // Statement-bound slots inside blocks need their binding slot remapped too.
    if let TypedExpr::Block { stmts, .. } = expr {
        for s in stmts.iter_mut() {
            rehome_stmt_slots(s, origin, origin_path, locals, remap, state);
        }
    }
    for_each_child_mut(expr, &mut |c| rehome_walk(c, origin, origin_path, locals, remap, state));
}

fn rehome_stmt_slots(
    stmt: &mut TypedStmt,
    origin: &TypedModule,
    origin_path: &str,
    locals: &std::collections::HashSet<usize>,
    remap: &mut HashMap<usize, usize>,
    state: &mut MonoState<'_>,
) {
    let r = |slot: usize, state: &mut MonoState<'_>, remap: &mut HashMap<usize, usize>| {
        if let Some(&s) = remap.get(&slot) { return s; }
        let fresh = state.next_slot;
        state.next_slot += 1;
        remap.insert(slot, fresh);
        fresh
    };
    match stmt {
        TypedStmt::Val { slot, .. } | TypedStmt::Var { slot, .. } => {
            *slot = r(*slot, state, remap);
        }
        TypedStmt::Destructure { obj_slot, fields, rest, .. } => {
            *obj_slot = r(*obj_slot, state, remap);
            for (_, s, _) in fields.iter_mut() { *s = r(*s, state, remap); }
            if let Some(s) = rest { *s = r(*s, state, remap); }
        }
        TypedStmt::ArrayDestructure { arr_slot, elements, rest, .. } => {
            *arr_slot = r(*arr_slot, state, remap);
            for (_, s, _) in elements.iter_mut() { *s = r(*s, state, remap); }
            if let Some((s, _)) = rest { *s = r(*s, state, remap); }
        }
        _ => {}
    }
    let _ = (origin, origin_path, locals);
}

/// Mutable working state threaded through the rewrite/worklist passes.
struct MonoState<'a> {
    /// Type declarations of this module and its imports, for the checker-identical compatibility
    /// rule used when merging generic argument bindings (`merge_arg_subs`).
    bind_env: lin_check::env::TypeEnv,
    /// The module's checker ran in trusted-stdlib `lenient_json` mode.
    lenient_json: bool,
    /// Top-level generic functions, keyed by their `val` slot.
    generics: HashMap<usize, GenericFn>,
    /// Non-generic functions cloned per known callback argument; kept apart from `generics` so they
    /// are never treated as generic originals (value-use diagnostics, original dropping).
    hof_fns: HashMap<usize, GenericFn>,
    /// Capture-free literal lambdas lifted to top-level functions to serve as devirtualised callbacks.
    lifted_callbacks: Vec<TypedStmt>,
    /// Slots of those lifted lambdas, the origin module of cross-module spec bodies they came from,
    /// and the number of lambda-keyed specs per callee.
    lifted_slots: HashSet<usize>,
    lifted_origins: HashMap<usize, String>,
    lambda_spec_count: HashMap<usize, usize>,
    named_spec_count: HashMap<usize, usize>,
    total_callback_specs: usize,
    lifted_counter: usize,
    /// Lifted slot per (origin module, lambda id, lambda type): identical lambdas share one spec.
    lifted_by_lambda: HashMap<(Option<String>, u32, String), usize>,
    /// Source function and origin module of the spec body currently being re-rewritten.
    current_source: Option<usize>,
    current_origin: Option<String>,
    /// The module's own intrinsic slot table (`TypedModule::intrinsics`).
    local_intrinsics: HashMap<usize, String>,
    /// Alias slot -> underlying generic slot (`val f = id`).
    aliases: HashMap<usize, usize>,
    /// Deduped specializations, keyed by (generic slot + sorted concrete args).
    specs: HashMap<SpecKey, SpecInfo>,
    /// Spec keys awaiting materialization (worklist for the fixpoint).
    worklist: Vec<SpecKey>,
    /// Native specialization count per generic slot (for the budget).
    per_generic_count: HashMap<usize, usize>,
    /// Generic slots that have emitted the one-time budget-overflow diagnostic.
    boxed_fallback_used: std::collections::HashSet<usize>,
    /// Type parameters of generic functions nested inside a specialised body: the nested function is
    /// not specialised, so inside it these are dynamic values.
    local_generic_tvs: std::collections::HashSet<u32>,
    /// ADR-036: generic slots mocked by a test `replace`; calls always take the boxed fallback.
    force_boxed: HashSet<usize>,
    /// The mocked exports (`replace`), per module path: a re-homed sibling generic that is mocked
    /// is registered force-boxed like a directly imported one.
    replaced: &'a ReplacedExports,
    next_slot: usize,
    /// Generic slots still referenced as plain first-class values (kept, not dropped).
    used_generic_slots: std::collections::HashSet<usize>,
    diagnostics: Vec<Diagnostic>,
    /// The specialisation whose body is being rewritten (worklist drain), so a specialisation it
    /// instantiates records where it came from (the instantiation chain of a #508 diagnostic).
    current_spec: Option<SpecKey>,
    /// Per-generic native-specialization cap (see `specialization_budget`).
    budget: usize,
    /// Imported TypedModules, keyed by import path — the source of cross-module generic bodies
    /// and the scope used to classify a re-homed body's free references.
    imports: &'a HashMap<String, TypedModule>,
    /// The specialisation whose body is currently being re-monomorphized.
    drain_key: Option<SpecKey>,
    /// The specialisation whose body was being re-monomorphized when each spec was first requested.
    spec_parent: HashMap<SpecKey, SpecKey>,
    /// `TypedStmt::Import`/`ForeignImport` statements synthesised while re-homing cross-module
    /// bodies (sibling/foreign/val bindings of the origin modules), prepended to the module.
    rehomed_imports: Vec<TypedStmt>,
    /// Intrinsic slots (fresh importer slot → intrinsic name) discovered while re-homing; merged
    /// into the module's intrinsic map so lowering resolves them.
    rehomed_intrinsics: HashMap<usize, String>,
    /// Dedup: (origin_path, exported-name) → the fresh importer slot already minted for re-homing
    /// a reference to that origin binding (sibling fn / foreign / val). Keeps one binding per use.
    rehome_binding_cache: HashMap<(String, String), usize>,
    /// Import compilation keeps every generic original (an importer that does not specialise a
    /// call resolves the boxed symbol), so their bodies are emitted and must not call a generic
    /// sibling at a concrete type through its boxed ABI.
    keep_all_originals: bool,
    /// Dedup: (origin_path, intrinsic-name) → fresh importer slot already minted.
    rehome_intrinsic_cache: HashMap<(String, String), usize>,
    /// Module-level slots that name a DIRECT-CALLABLE function: a top-level `val f = (…) => …` or an
    /// imported/FFI function binding. A bare reference to one of these as a combinator callback can
    /// be eta-expanded to `(p…) => f(p…)` (a genuinely CAPTURE-LESS lambda — `f` is a module symbol,
    /// not a captured slot) so `try_inline_combinator_wrapper` routes it through the inline intrinsic.
    /// A first-class function PARAMETER, a stored closure, or a local fn-typed `val` is NOT here, so
    /// it keeps the closure-call path. Populated once in `monomorphize_with_imports`.
    direct_callable_fn_slots: std::collections::HashSet<usize>,
    /// Module-level slots naming a top-level NO-CAPTURE function (see `collect_no_capture_fn_slots`),
    /// mapped to the function's type. A bare reference to one of these passed as a HOF callback can
    /// be devirtualized: the callback param is substituted with a direct reference to this symbol
    /// inside a per-callback spec. The type gives `L`'s param arity, used to truncate the call args
    /// (a predicate `(T) => Boolean` accepts the optional index, so the body's `f(item, idx)` call
    /// must drop the extra `idx` when devirted to a 1-param `L`).
    no_capture_fn_slots: HashMap<usize, Type>,

    // D3 anon-layout specialization fields -----------------------------------
    /// Top-level functions with at least one anonymous structural parameter, keyed by slot.
    anon_fns: HashMap<usize, AnonFn>,
    /// Deduped anon-layout specializations, keyed by (fn_slot, per-param concrete-type-string).
    anon_specs: HashMap<AnonLayoutKey, AnonSpecInfo>,
    /// Slot -> exported name of every standard-library function this module imports.
    std_imports: HashMap<usize, String>,
    /// Anon-layout spec keys awaiting materialization.
    anon_worklist: Vec<AnonLayoutKey>,
    /// Per-anon-fn specialization count (shares the same SPECIALIZATION_BUDGET).
    anon_per_fn_count: HashMap<usize, usize>,
    /// Set while the call rewriter runs over an anon-layout specialisation's body.
    in_anon_spec: bool,
    /// Set by `specialise_concrete_calls_in_template`: the next `rewrite_expr` handles only the node
    /// itself, its children having been rewritten already.
    node_only: bool,
}

struct SpecInfo {
    generic_slot: usize,
    slot: usize,
    name: String,
    subs: HashMap<u32, Type>,
    /// The call that first instantiated this specialisation, and the specialisation that call sits
    /// in (`None`: the module's own code). Reported when the body fails `mono_verify`.
    site: Span,
    parent: Option<SpecKey>,
    /// Wave C callback devirt: when set, this specialization binds the callback parameter at
    /// `(param_index)` to the top-level no-capture function symbol at module slot `L_slot`. During
    /// materialization the cloned body's callback-param references are rewritten to `L_slot` (a
    /// direct named-fn ref), turning the per-element indirect call into a direct call. `None` for an
    /// ordinary type-only specialization.
    callback_devirt: Option<CallbackDevirt>,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct CallbackDevirt {
    /// Index of the callback parameter in the generic's param list.
    param_index: usize,
    /// Module slot of the top-level no-capture function `L` to substitute in.
    l_slot: usize,
    /// Number of params `L` actually declares. The HOF body may call its callback with MORE args
    /// than `L` accepts (a predicate `(T) => Boolean` is passed where the body calls `f(item, idx)`);
    /// the devirted direct call to `L` must be truncated to this arity.
    l_arity: usize,
}

/// True if `slot` names a generic function or an alias of one.
fn is_generic_or_alias(
    slot: usize,
    generic_slots: &std::collections::HashSet<usize>,
    alias_slots: &std::collections::HashSet<usize>,
) -> bool {
    generic_slots.contains(&slot) || alias_slots.contains(&slot)
}

/// Walk a top-level statement reporting any `LocalGet` of a generic/alias slot that ESCAPES as a
/// first-class value. Legitimate, non-escaping occurrences are skipped:
///   - a plain alias `val f = <generic LocalGet>` RHS (just records the binding), and
///   - the direct callee (`func`) of a `Call` (a call we either monomorphized or routed through
///     the boxed fallback — both fine).
fn scan_value_uses(
    stmt: &TypedStmt,
    generic_slots: &std::collections::HashSet<usize>,
    alias_slots: &std::collections::HashSet<usize>,
    report: &mut dyn FnMut(usize, lin_common::Span),
) {
    match stmt {
        // Skip the RHS of a pure alias binding (`val f = id`).
        TypedStmt::Val { value: TypedExpr::LocalGet { slot, .. }, .. }
            if is_generic_or_alias(*slot, generic_slots, alias_slots) => {}
        TypedStmt::Val { value, .. } | TypedStmt::Var { value, .. } => {
            scan_value_uses_expr(value, generic_slots, alias_slots, report)
        }
        TypedStmt::Destructure { value, .. } | TypedStmt::ArrayDestructure { value, .. } => {
            scan_value_uses_expr(value, generic_slots, alias_slots, report)
        }
        TypedStmt::Expr(e) => scan_value_uses_expr(e, generic_slots, alias_slots, report),
        TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => {}
    }
}

fn scan_value_uses_expr(
    expr: &TypedExpr,
    generic_slots: &std::collections::HashSet<usize>,
    alias_slots: &std::collections::HashSet<usize>,
    report: &mut dyn FnMut(usize, lin_common::Span),
) {
    // A direct LocalGet of a generic/alias slot reached here (i.e. NOT excluded as a Call func or
    // alias RHS) is an escaping value use.
    if let TypedExpr::LocalGet { slot, span, .. } = expr {
        if is_generic_or_alias(*slot, generic_slots, alias_slots) {
            report(*slot, *span);
            return;
        }
    }
    // For a Call, the callee `func` is allowed to be a generic/alias LocalGet (monomorphized or
    // boxed-fallback call). Scan only the arguments for escaping value uses.
    if let TypedExpr::Call { args, .. } = expr {
        for a in args {
            scan_value_uses_expr(a, generic_slots, alias_slots, report);
        }
        return;
    }
    for_each_child(expr, &mut |c| scan_value_uses_expr(c, generic_slots, alias_slots, report));
}

/// Build the alias map: every `val X = <LocalGet of a generic-or-alias slot>` records `X`'s slot
/// pointing at the underlying generic. Resolved transitively so `val g = f; val f = id` both map
/// to `id`. Only plain re-bindings are aliases; any other use is a real value reference.
fn collect_generic_aliases(
    stmts: &[TypedStmt],
    generics: &HashMap<usize, GenericFn>,
) -> HashMap<usize, usize> {
    let mut aliases: HashMap<usize, usize> = HashMap::new();
    // Direct generic-slot targets first.
    let mut changed = true;
    while changed {
        changed = false;
        for stmt in stmts {
            if let TypedStmt::Val { slot, value: TypedExpr::LocalGet { slot: src, .. }, ty, .. } = stmt {
                // A binding annotated with a nullable function type holds a value (instantiated where it is bound), not a name for the generic.
                if nullable_function_member(ty).is_some() {
                    continue;
                }
                let target = if generics.contains_key(src) {
                    Some(*src)
                } else {
                    aliases.get(src).copied()
                };
                if let Some(t) = target {
                    if aliases.insert(*slot, t) != Some(t) {
                        changed = true;
                    }
                }
            }
        }
    }
    aliases
}

/// Collect the module-level slots that name a DIRECT-CALLABLE function — a binding whose bare
/// reference may be eta-expanded to `(p…) => f(p…)` (capture-less, since `f` is a module symbol) at a
/// combinator call site. These are: top-level `val f = (…) => …` (function literals), and
/// imported / FFI function bindings (their slots carry a `Type::Function`). Deliberately EXCLUDES a
/// fn-typed top-level `val` whose RHS is NOT a literal function (an alias / stored closure) — calling
/// it is still indirect — and of course any nested local binding or parameter (those aren't
/// module-level statements). See `MonoState::direct_callable_fn_slots` and `eta_expand_named_arg`.
fn collect_direct_callable_fn_slots(module: &TypedModule) -> std::collections::HashSet<usize> {
    let mut out = std::collections::HashSet::new();
    for stmt in &module.statements {
        match stmt {
            // A top-level function definition (`val f = (…) => …`). A non-function val RHS is not a
            // direct-callable symbol (it's data); a generic one is still a top-level fn and remains
            // direct-callable, but the combinator-inline path only fires for a NON-generic callback
            // anyway (a generic callback isn't a concrete combinator argument here).
            TypedStmt::Val { slot, value: TypedExpr::Function { .. }, .. } => {
                out.insert(*slot);
            }
            // Imported functions and FFI functions: direct-callable by their mangled symbol.
            TypedStmt::Import { bindings, .. } => {
                for b in bindings {
                    if matches!(b.ty, Type::Function { .. }) {
                        out.insert(b.slot);
                    }
                }
            }
            TypedStmt::ForeignImport { bindings, .. } => {
                for b in bindings {
                    if matches!(b.ty, Type::Function { .. }) {
                        out.insert(b.slot);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Module-level slots naming a top-level function that captures NOTHING — a `val f = (…) => …`
/// whose `captures` list is empty (it may reference module globals/intrinsics, but those are not
/// runtime captures), or an import of such a function from another module. A bare reference
/// to one of these passed as a higher-order combinator's callback (`find(xs, isEven)`) names a
/// stable top-level symbol `L` with no closure environment, so the callback parameter can be
/// substituted with a DIRECT reference to `L` inside a per-callback specialization (Wave C devirt).
/// A capturing local closure, a first-class function PARAMETER, or a generic fn is deliberately
/// EXCLUDED — those keep the existing indirect closure-call path.
fn collect_no_capture_fn_slots(module: &TypedModule, imports: &HashMap<String, TypedModule>) -> HashMap<usize, Type> {
    let mut out = HashMap::new();
    for stmt in &module.statements {
        match stmt {
            TypedStmt::Val { slot, value: value @ TypedExpr::Function { captures, .. }, .. } => {
                if captures.is_empty() {
                    out.insert(*slot, value.ty());
                }
            }
            // An import is a direct-callable top-level function only when the origin module defines
            // it as a capture-free function literal; an exported closure value (`export val f =
            // makeAdder(1)`) is not. Foreign bindings use the C ABI and are never called directly
            // with the closure ABI the callee body expects.
            TypedStmt::Import { path, bindings, .. } => {
                let Some(origin) = imports.get(path) else { continue };
                for b in bindings {
                    if matches!(b.ty, Type::Function { .. })
                        && matches!(
                            find_exported_fn(origin, &b.name, b.symbol.as_deref()),
                            Some(TypedExpr::Function { captures, .. }) if captures.is_empty()
                        )
                    {
                        out.insert(b.slot, b.ty.clone());
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Highest slot index referenced anywhere in the module (Val/Var/param/destructure/LocalGet).
fn max_slot(module: &TypedModule) -> usize {
    let mut m = 0usize;
    for (slot, _) in module.intrinsics.iter() {
        m = m.max(*slot);
    }
    for stmt in &module.statements {
        max_slot_stmt(stmt, &mut m);
    }
    m
}

fn max_slot_stmt(stmt: &TypedStmt, m: &mut usize) {
    match stmt {
        TypedStmt::Val { slot, value, .. } => { *m = (*m).max(*slot); max_slot_expr(value, m); }
        TypedStmt::Var { slot, value, .. } => { *m = (*m).max(*slot); max_slot_expr(value, m); }
        TypedStmt::Destructure { obj_slot, value, fields, rest, .. } => {
            *m = (*m).max(*obj_slot);
            max_slot_expr(value, m);
            for (_, s, _) in fields { *m = (*m).max(*s); }
            if let Some(s) = rest { *m = (*m).max(*s); }
        }
        TypedStmt::ArrayDestructure { arr_slot, value, elements, rest, .. } => {
            *m = (*m).max(*arr_slot);
            max_slot_expr(value, m);
            for (_, s, _) in elements { *m = (*m).max(*s); }
            if let Some((s, _)) = rest { *m = (*m).max(*s); }
        }
        TypedStmt::Import { bindings, .. } => {
            for b in bindings { *m = (*m).max(b.slot); }
        }
        TypedStmt::ForeignImport { bindings, .. } => {
            for b in bindings { *m = (*m).max(b.slot); }
        }
        TypedStmt::Expr(e) => max_slot_expr(e, m),
    }
}

fn max_slot_expr(expr: &TypedExpr, m: &mut usize) {
    match expr {
        TypedExpr::LocalGet { slot, .. } | TypedExpr::LocalSet { slot, .. } => {
            *m = (*m).max(*slot);
        }
        TypedExpr::Function { params, body, captures, .. } => {
            for p in params { *m = (*m).max(p.slot); if let Some(d) = &p.default { max_slot_expr(d, m); } }
            for c in captures { *m = (*m).max(c.outer_slot); }
            max_slot_expr(body, m);
        }
        _ => for_each_child(expr, &mut |c| max_slot_expr(c, m)),
    }
    // LocalSet has a value child handled via for_each_child; cover params/captures above.
    if let TypedExpr::LocalSet { value, .. } = expr {
        max_slot_expr(value, m);
    }
}

// ---------------------------------------------------------------------------
// Call rewriting
// ---------------------------------------------------------------------------

/// Inside a kept generic original, specialise the calls to generic functions whose result type and
/// argument types are free of the original's type parameters (`ident(5)` in `<T>(xs: T[]) => ident(5)`,
/// `ident(xs.map(x => 1).length())`): the boxed callee would hand back a boxed value where the call is
/// typed as a scalar. Calls whose types depend on a type parameter stay as they are. Children are
/// specialised first and the call itself is then rewritten alone (`node_only`), so nothing is rewritten
/// twice. The specialisations share keys with real instantiations of the same generic.
fn specialise_concrete_calls_in_template(expr: &mut TypedExpr, state: &mut MonoState<'_>) {
    for_each_child_mut(expr, &mut |c| specialise_concrete_calls_in_template(c, state));
    if let TypedExpr::Call { func, args, result_type, .. } = expr {
        if let TypedExpr::LocalGet { slot, .. } = func.as_ref() {
            let generic = state.generics.contains_key(slot) || state.aliases.contains_key(slot);
            if generic
                && !mentions_generic_tv(result_type)
                && !args.iter().any(|a| mentions_generic_tv(&a.ty()) || is_generic_function_expr(a))
            {
                state.node_only = true;
                rewrite_expr(expr, state);
                state.node_only = false;
            } else if generic {
                // The call stays on the callee's boxed original, which must outlive the drop of
                // unreferenced originals.
                let gslot = state.aliases.get(slot).copied().unwrap_or(*slot);
                if state.generics.contains_key(&gslot) {
                    state.boxed_fallback_used.insert(gslot);
                }
            }
        }
    }
}

/// A function literal whose parameter or return types mention a type parameter.
fn is_generic_function_expr(expr: &TypedExpr) -> bool {
    matches!(expr, TypedExpr::Function { params, ret_type, .. }
        if params.iter().any(|p| mentions_generic_tv(&p.ty)) || mentions_generic_tv(ret_type))
}

/// Specialise concrete calls in every this-module generic original that the fixpoint kept (still
/// used as a value, or the target of a boxed-fallback call) and not yet processed. Returns whether any
/// original was processed.
fn specialise_kept_originals(stmts: &mut [TypedStmt], state: &mut MonoState<'_>, done: &mut HashSet<usize>) -> bool {
    let kept: HashSet<usize> = state
        .used_generic_slots
        .union(&state.boxed_fallback_used)
        .copied()
        .filter(|s| !done.contains(s) && state.generics.get(s).is_some_and(|g| g.origin.is_none()))
        .collect();
    if kept.is_empty() {
        return false;
    }
    for stmt in stmts.iter_mut() {
        if let TypedStmt::Val { slot, value: value @ TypedExpr::Function { .. }, .. } = stmt {
            if kept.contains(slot) {
                specialise_concrete_calls_in_template(value, state);
            }
        }
    }
    done.extend(kept);
    true
}

fn rewrite_stmt(stmt: &mut TypedStmt, state: &mut MonoState<'_>) {
    match stmt {
        // The body of a top-level generic function is a TEMPLATE whose param/return types are
        // still symbolic TypeVars. Do NOT rewrite calls inside it here — its calls are only
        // resolvable once the body is cloned and substituted at a concrete instantiation
        // (materialization re-runs `rewrite_expr` on the substituted body). Rewriting the template
        // in place would see an inner call like `id(y:U)` as an unconstrained generic call.
        TypedStmt::Val { slot, value, .. } if state.generics.contains_key(slot) && matches!(value, TypedExpr::Function { .. }) => {
            if state.keep_all_originals {
                specialise_concrete_calls_in_template(value, state);
            }
        }
        TypedStmt::Val { value, ty, .. } | TypedStmt::Var { value, ty, .. } => {
            if has_generic_value_ref(value, state) {
                let ty = ty.clone();
                instantiate_in_value(value, &ty, state);
            }
            rewrite_expr(value, state)
        }
        TypedStmt::Destructure { value, .. } | TypedStmt::ArrayDestructure { value, .. } => {
            rewrite_expr(value, state)
        }
        TypedStmt::Expr(e) => rewrite_expr(e, state),
        TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => {}
    }
}

/// An unnamed record type a call site was checked at: the open anonymous parameter type itself, or the
/// unnamed closed type of a result that joined the parameter with a literal. The closed form must read its
/// fields at the packed record's own types, since its reads are not retyped.
fn is_anon_record_view(to: &Type, packed: &Type) -> bool {
    match (to, packed) {
        (Type::Object { sealed: false, .. }, _) => is_anon_struct_param(to),
        (Type::Object { name: None, fields, .. }, Type::Object { fields: pf, .. }) => {
            !fields.is_empty() && fields.iter().all(|(k, t)| pf.get(k).is_some_and(|p| anon_key(p) == anon_key(t)))
        }
        _ => false,
    }
}

/// The call-site conversion of a possibly partial record result is two steps (through `AnyVal`); the keep-packed
/// analysis reads the inner one, which names the packed type.
fn peel_anon_call_conversion(e: &TypedExpr) -> &TypedExpr {
    if let TypedExpr::Coerce { expr, from: Type::TypeVar(u32::MAX), .. } = e {
        if matches!(expr.as_ref(), TypedExpr::Coerce { .. }) {
            return expr;
        }
    }
    e
}

/// The packed result under a call-site conversion added by [`anon_spec_call`]: `Coerce` from a
/// sealed record to an open one around a call. The conversion materialises the packed record as a
/// map, so a consumer that can read the packed record directly should take the call instead.
fn anon_spec_packed_result(e: &TypedExpr) -> Option<Type> {
    let TypedExpr::Coerce { to: site, .. } = e else { return None };
    let TypedExpr::Coerce { expr, from, .. } = peel_anon_call_conversion(e) else { return None };
    let packed = matches!(from, Type::Object { sealed: true, .. }) && crate::lower::is_sealed_scalar_repr(from);
    (packed && is_anon_record_view(site, from) && matches!(expr.as_ref(), TypedExpr::Call { .. })).then(|| from.clone())
}

/// Every read of the local `slot` in `stmts`/`tail` takes the PACKED record as well as the open type
/// it was checked at: a constant-key field read of a field the packed record has, or an argument to
/// an anonymous structural parameter of a top-level function (re-specialised at the packed layout,
/// or converted by `lower_coerce_arg`). A read anywhere else (inside a closure, returned, stored,
/// compared, ...) keeps the binding at its checked type.
fn local_reads_take_packed(slot: usize, _packed: &Type, fields: &indexmap::IndexMap<String, Type>, stmts: &mut [TypedStmt], tail: &mut TypedExpr, state: &MonoState<'_>) -> bool {
    fn walk(e: &mut TypedExpr, slot: usize, fields: &indexmap::IndexMap<String, Type>, in_fn: bool, state: &MonoState<'_>, ok: &mut bool) {
        if !*ok {
            return;
        }
        match e {
            TypedExpr::LocalGet { slot: s, .. } | TypedExpr::LocalSet { slot: s, .. } if *s == slot => {
                *ok = false;
                return;
            }
            TypedExpr::Index { object, key, .. } if !in_fn && matches!(object.as_ref(), TypedExpr::LocalGet { slot: s, .. } if *s == slot) => {
                if !matches!(key.as_ref(), TypedExpr::StringLit(k, ..) if fields.contains_key(k)) {
                    *ok = false;
                }
                return;
            }
            TypedExpr::IndexSet { object, key, value, .. } if !in_fn && matches!(object.as_ref(), TypedExpr::LocalGet { slot: s, .. } if *s == slot) => {
                if !matches!(key.as_ref(), TypedExpr::StringLit(k, ..) if fields.contains_key(k)) {
                    *ok = false;
                    return;
                }
                walk(value, slot, fields, in_fn, state, ok);
                return;
            }
            TypedExpr::Call { func, args, .. } => {
                let any_params: Vec<bool> = match func.ty() {
                    Type::Function { params, .. } => params.iter().map(|p| matches!(p, Type::TypeVar(u32::MAX))).collect(),
                    _ => Vec::new(),
                };
                let anon_params: Option<Vec<bool>> = match func.as_ref() {
                    TypedExpr::LocalGet { slot: fs, .. } => match state.anon_fns.get(fs).map(|a| &a.func) {
                        Some(TypedExpr::Function { params, .. }) => Some(params.iter().map(|p| is_anon_struct_param(&p.ty)).collect()),
                        _ => None,
                    },
                    _ => None,
                };
                walk(func, slot, fields, in_fn, state, ok);
                for (i, a) in args.iter_mut().enumerate() {
                    let direct = matches!(a, TypedExpr::LocalGet { slot: s, .. } if *s == slot);
                    if direct {
                        let anon = anon_params.as_ref().is_some_and(|p| p.get(i).copied().unwrap_or(false));
                        if in_fn || !(anon || any_params.get(i).copied().unwrap_or(false)) {
                            *ok = false;
                        }
                    } else {
                        walk(a, slot, fields, in_fn, state, ok);
                    }
                }
                return;
            }
            TypedExpr::Function { captures, .. } if captures.iter().any(|c| c.outer_slot == slot) => {
                *ok = false;
                return;
            }
            TypedExpr::Function { .. } => {
                for_each_child_mut(e, &mut |c| walk(c, slot, fields, true, state, ok));
                return;
            }
            _ => {}
        }
        for_each_child_mut(e, &mut |c| walk(c, slot, fields, in_fn, state, ok));
    }
    let mut ok = true;
    for st in stmts.iter_mut() {
        for_each_child_stmt_mut(st, &mut |c| walk(c, slot, fields, false, state, &mut ok));
    }
    walk(tail, slot, fields, false, state, &mut ok);
    ok
}

fn retype_local_reads(slot: usize, ty: &Type, stmts: &mut [TypedStmt], tail: &mut TypedExpr) {
    fn walk(e: &mut TypedExpr, slot: usize, ty: &Type) {
        if let TypedExpr::IndexSet { object, obj_ty, .. } = e {
            if matches!(object.as_ref(), TypedExpr::LocalGet { slot: s, .. } if *s == slot) {
                *obj_ty = ty.clone();
            }
        }
        if let TypedExpr::LocalGet { slot: s, ty: t, .. } = e {
            if *s == slot {
                *t = ty.clone();
            }
            return;
        }
        for_each_child_mut(e, &mut |c| walk(c, slot, ty));
    }
    for st in stmts.iter_mut() {
        for_each_child_stmt_mut(st, &mut |c| walk(c, slot, ty));
    }
    walk(tail, slot, ty);
}

/// The packed array under a call-site conversion added by [`anon_spec_call`]: `Coerce` from an array of
/// sealed records to an array of open ones around a call. Converting materialises every element as a map
/// of its own, so a write through one no longer reaches the record the callee returned (`[o, o]` handed
/// the caller's `w`). Returns the array type and the packed element's fields.
fn anon_spec_packed_array_result(e: &TypedExpr) -> Option<(Type, indexmap::IndexMap<String, Type>)> {
    let TypedExpr::Coerce { expr, from: from @ Type::Array(elem), to: Type::Array(to_elem), .. } = e else { return None };
    let packed = matches!(elem.as_ref(), Type::Object { sealed: true, .. }) && crate::lower::is_sealed_scalar_repr(elem);
    if !(packed && is_anon_record_view(to_elem, elem) && matches!(expr.as_ref(), TypedExpr::Call { .. })) {
        return None;
    }
    crate::repr::sealed_fields(elem).map(|f| (from.clone(), f.clone()))
}

/// Walks every read of the array local `slot` that the packed form serves: an element's field read or
/// write (`g[i]["k"]`, `g[i]["k"] = v`) with `k` a field of the packed element, and a direct argument to
/// an `AnyVal` parameter (`toString(g)`). With `apply` the reads are retyped to the packed array; without
/// it any other read (a closure, a stored or returned binding, a combinator, a whole element) clears
/// `ok` and the binding keeps its checked type.
fn walk_packed_array_reads(
    e: &mut TypedExpr,
    slot: usize,
    arr_ty: &Type,
    fields: &indexmap::IndexMap<String, Type>,
    in_fn: bool,
    apply: bool,
    ok: &mut bool,
) {
    fn is_elem_access(e: &TypedExpr, slot: usize) -> bool {
        matches!(e, TypedExpr::Index { object, key, .. }
            if matches!(object.as_ref(), TypedExpr::LocalGet { slot: s, .. } if *s == slot) && !matches!(key.as_ref(), TypedExpr::StringLit(..)))
    }
    fn visit_elem_access(
        e: &mut TypedExpr,
        slot: usize,
        arr_ty: &Type,
        fields: &indexmap::IndexMap<String, Type>,
        in_fn: bool,
        apply: bool,
        ok: &mut bool,
    ) {
        if in_fn {
            *ok = false;
            return;
        }
        let TypedExpr::Index { object, key, result_type, .. } = e else { return };
        if apply {
            if let (TypedExpr::LocalGet { ty, .. }, Type::Array(elem)) = (object.as_mut(), arr_ty) {
                *ty = arr_ty.clone();
                *result_type = (**elem).clone();
            }
        }
        walk_packed_array_reads(key, slot, arr_ty, fields, in_fn, apply, ok);
    }
    if !*ok {
        return;
    }
    match e {
        TypedExpr::LocalGet { slot: s, .. } | TypedExpr::LocalSet { slot: s, .. } if *s == slot => {
            *ok = false;
        }
        TypedExpr::IndexSet { object, key, value, obj_ty, .. } if is_elem_access(object, slot) => {
            if !matches!(key.as_ref(), TypedExpr::StringLit(k, ..) if fields.contains_key(k)) {
                *ok = false;
                return;
            }
            if apply {
                if let Type::Array(elem) = arr_ty {
                    *obj_ty = (**elem).clone();
                }
            }
            visit_elem_access(object, slot, arr_ty, fields, in_fn, apply, ok);
            walk_packed_array_reads(value, slot, arr_ty, fields, in_fn, apply, ok);
        }
        TypedExpr::Index { object, key, .. } if is_elem_access(object, slot) => {
            if !matches!(key.as_ref(), TypedExpr::StringLit(k, ..) if fields.contains_key(k)) {
                *ok = false;
                return;
            }
            visit_elem_access(object, slot, arr_ty, fields, in_fn, apply, ok);
        }
        TypedExpr::FieldGet { object, field, .. } if is_elem_access(object, slot) => {
            if !fields.contains_key(field) {
                *ok = false;
                return;
            }
            visit_elem_access(object, slot, arr_ty, fields, in_fn, apply, ok);
        }
        TypedExpr::Call { func, args, .. } => {
            let params = match func.ty() {
                Type::Function { params, .. } => params,
                _ => Vec::new(),
            };
            walk_packed_array_reads(func, slot, arr_ty, fields, in_fn, apply, ok);
            for (i, a) in args.iter_mut().enumerate() {
                if let TypedExpr::LocalGet { slot: s, ty, .. } = a {
                    if *s == slot {
                        if in_fn || !params.get(i).is_some_and(|p| matches!(p, Type::TypeVar(u32::MAX))) {
                            *ok = false;
                        } else if apply {
                            *ty = arr_ty.clone();
                        }
                        continue;
                    }
                }
                walk_packed_array_reads(a, slot, arr_ty, fields, in_fn, apply, ok);
            }
        }
        TypedExpr::Function { captures, .. } if captures.iter().any(|c| c.outer_slot == slot) => {
            *ok = false;
        }
        TypedExpr::Function { .. } => {
            for_each_child_mut(e, &mut |c| walk_packed_array_reads(c, slot, arr_ty, fields, true, apply, ok));
        }
        _ => for_each_child_mut(e, &mut |c| walk_packed_array_reads(c, slot, arr_ty, fields, in_fn, apply, ok)),
    }
}

/// Keep `val g = call(...)` at the packed array a call returns when every later read of `g` is one the
/// packed form serves ([`walk_packed_array_reads`]); retypes those reads. Returns whether it did.
fn keep_packed_array_local(
    slot: usize,
    arr_ty: &Type,
    fields: &indexmap::IndexMap<String, Type>,
    stmts: &mut [TypedStmt],
    tail: &mut TypedExpr,
) -> bool {
    let mut ok = true;
    for apply in [false, true] {
        for st in stmts.iter_mut() {
            for_each_child_stmt_mut(st, &mut |c| walk_packed_array_reads(c, slot, arr_ty, fields, false, apply, &mut ok));
        }
        walk_packed_array_reads(tail, slot, arr_ty, fields, false, apply, &mut ok);
        if !ok {
            return false;
        }
    }
    true
}

/// An unannotated `val` bound to an anon-layout specialisation's packed result keeps it when every later
/// read of the binding accepts the packed form (`local_reads_take_packed`, `keep_packed_array_local`): the
/// call-site conversion would otherwise materialise a copy, and a write through the binding would not reach
/// the record the callee handed back.
fn keep_packed_binding(stmt: &mut TypedStmt, rest: &mut [TypedStmt], tail: &mut TypedExpr, state: &MonoState<'_>) {
    let TypedStmt::Val { slot, value, ty, annotated: false, .. } = stmt else { return };
    let strip = |value: &mut TypedExpr| {
        if let TypedExpr::Coerce { expr: inner, from: Type::TypeVar(u32::MAX), .. } = value {
            if matches!(inner.as_ref(), TypedExpr::Coerce { .. }) {
                let inner = std::mem::replace(inner.as_mut(), TypedExpr::NullLit(lin_common::Span::dummy()));
                *value = inner;
            }
        }
        if let TypedExpr::Coerce { expr: call, .. } = value {
            let call = std::mem::replace(call.as_mut(), TypedExpr::NullLit(lin_common::Span::dummy()));
            *value = call;
        }
    };
    if let Some((arr_ty, fields)) = anon_spec_packed_array_result(value) {
        if keep_packed_array_local(*slot, &arr_ty, &fields, rest, tail) {
            strip(value);
            *ty = arr_ty;
        }
        return;
    }
    let Some(packed) = anon_spec_packed_result(value) else { return };
    let Some(fields) = crate::repr::sealed_fields(&packed).cloned() else { return };
    if local_reads_take_packed(*slot, &packed, &fields, rest, tail, state) {
        strip(value);
        *ty = packed.clone();
        retype_local_reads(*slot, &packed, rest, tail);
    }
}

/// `rewrite_expr` for a block, one statement at a time so that an unannotated `val` bound to an
/// anon-layout specialisation's result (`val x = id(wide)`) can KEEP the packed record (#507). The
/// call-site conversion [`anon_spec_call`] adds would otherwise materialise a map per call, and
/// every field read would be a map lookup. The binding takes the packed type only when every read
/// of it accepts one (`local_reads_take_packed`); those reads are retyped before they are
/// rewritten, so a call passing it on is re-specialised at the packed layout too.
fn rewrite_block(expr: &mut TypedExpr, state: &mut MonoState<'_>) {
    let TypedExpr::Block { stmts, expr: tail, .. } = expr else { return };
    for i in 0..stmts.len() {
        let (head, rest) = stmts.split_at_mut(i + 1);
        let stmt = &mut head[i];
        if let TypedStmt::Val { value, ty, .. } | TypedStmt::Var { value, ty, .. } = stmt {
            if has_generic_value_ref(value, state) {
                let ty = ty.clone();
                instantiate_in_value(value, &ty, state);
            }
        }
        for_each_child_stmt_mut(stmt, &mut |c| rewrite_expr(c, state));
        keep_packed_binding(stmt, rest, tail, state);
    }
    rewrite_expr(tail, state);
}

fn rewrite_expr(expr: &mut TypedExpr, state: &mut MonoState<'_>) {
    // A generic function named where the context fixes its type: the value of an assignment to an annotated
    // `var`, and the tail of a function whose return type is (an array of, a nullable) function type.
    match expr {
        TypedExpr::LocalSet { value, ty, .. } if has_generic_value_ref(value, state) => {
            let ty = ty.clone();
            instantiate_in_value(value, &ty, state);
        }
        TypedExpr::Function { body, ret_type, .. } => {
            let ret = ret_type.clone();
            if has_generic_value_ref(body, state) {
                instantiate_in_value(body, &ret, state);
            }
            let mut early: Vec<*mut TypedExpr> = Vec::new();
            for_each_return_mut(body, &mut |v| early.push(v as *mut TypedExpr));
            for v in early {
                // SAFETY: each pointer names a distinct `return` value of `body`, and `body` is not
                // otherwise touched while they are visited.
                let v = unsafe { &mut *v };
                if has_generic_value_ref(v, state) {
                    instantiate_in_value(v, &ret, state);
                }
            }
        }
        _ => {}
    }
    if let TypedExpr::LocalGet { slot, ty, .. } = expr {
        let rec_generic = matches!(state.generics.get(slot).map(|g| &g.func), Some(TypedExpr::Function { params, .. }) if params.iter().any(|p| lin_check::compat::record_bound_of(&p.ty).is_some()));
        if rec_generic && matches!(ty, Type::Function { .. }) && !mentions_generic_tv(ty) {
            let (slot, ty) = (*slot, ty.clone());
            instantiate_generic_ref_at(expr, slot, &ty, state);
        }
    }
    if matches!(expr, TypedExpr::Block { .. }) {
        return rewrite_block(expr, state);
    }
    // Recurse into children FIRST so any nested generic calls (e.g. in this call's arguments) are
    // rewritten before we handle this node. Doing it first also means that after we (possibly) wrap
    // a generic call in a `Coerce` for the boxed fallback, we do NOT re-descend into the wrapped
    // call — which would otherwise re-trigger the rewrite and loop forever.
    if let TypedExpr::Function { params, ret_type, .. } = &*expr {
        for p in params {
            collect_quantified_ids(&p.ty, &mut state.local_generic_tvs);
        }
        collect_quantified_ids(ret_type, &mut state.local_generic_tvs);
    }
    if !std::mem::take(&mut state.node_only) {
        for_each_child_mut(expr, &mut |c| rewrite_expr(c, state));
    }

    // A call `subst_expr_anon` kept at its declared type inside an anon-layout specialisation, and
    // wrapped in a `Coerce` to the substituted type, that has now been re-specialised: the call
    // returns the substituted type itself (possibly converted back to the declared type by
    // `anon_spec_call` / `repoint_call_native`), so the conversions cancel.
    if let TypedExpr::Coerce { expr: inner, from: outer_from, to: outer_to, .. } = expr {
        let unwrap = state.in_anon_spec && match inner.as_ref() {
            TypedExpr::Call { result_type, .. } => {
                anon_key(result_type) == anon_key(outer_to) && anon_key(outer_from) != anon_key(outer_to)
            }
            TypedExpr::Coerce { expr: call, from, to, .. } => {
                matches!(call.as_ref(), TypedExpr::Call { result_type, .. } if anon_key(result_type) == anon_key(outer_to))
                    && anon_key(from) == anon_key(outer_to)
                    && anon_key(to) == anon_key(outer_from)
            }
            _ => false,
        };
        if unwrap {
            let mut e = std::mem::replace(inner.as_mut(), TypedExpr::NullLit(lin_common::Span::dummy()));
            if let TypedExpr::Coerce { expr: call, .. } = &mut e {
                e = std::mem::replace(call.as_mut(), TypedExpr::NullLit(lin_common::Span::dummy()));
            }
            *expr = e;
        }
    }

    // A constant-key field read straight off an anon-layout specialisation's result (`id(wide)["b"]`)
    // reads the packed record; the call-site conversion would build a map for one read (#507).
    if let TypedExpr::Index { object, key, .. } = expr {
        if let Some(fields) = anon_spec_packed_result(object).as_ref().and_then(crate::repr::sealed_fields) {
            if matches!(key.as_ref(), TypedExpr::StringLit(k, ..) if fields.contains_key(k)) {
                if let TypedExpr::Coerce { expr: call, .. } = object.as_mut() {
                    let call = std::mem::replace(call.as_mut(), TypedExpr::NullLit(lin_common::Span::dummy()));
                    **object = call;
                }
            }
        }
    }

    // ... and so does an anonymous structural parameter (`bump(id(wide))`): the call below is then
    // specialised at the packed layout instead of receiving a map built for it.
    if let TypedExpr::Call { func, args, .. } = expr {
        if let TypedExpr::LocalGet { slot: fs, .. } = func.as_ref() {
            if let Some(TypedExpr::Function { params, .. }) = state.anon_fns.get(fs).map(|a| &a.func) {
                for (a, p) in args.iter_mut().zip(params.iter()) {
                    if is_anon_struct_param(&p.ty) && anon_spec_packed_result(a).is_some() {
                        if let TypedExpr::Coerce { expr: call, .. } = a {
                            let call = std::mem::replace(call.as_mut(), TypedExpr::NullLit(lin_common::Span::dummy()));
                            *a = call;
                        }
                    }
                }
            }
        }
    }

    // Resolve the underlying generic slot of a call's callee (direct or via a `val f = id` alias).
    let callee_generic_slot = if let TypedExpr::Call { func, .. } = expr {
        if let TypedExpr::LocalGet { slot, .. } = func.as_ref() {
            if state.generics.contains_key(slot) {
                Some(*slot)
            } else {
                state.aliases.get(slot).copied()
            }
        } else {
            None
        }
    } else {
        None
    };

    // A function with anonymous record parameters passed BY NAME where the callee fixes the layout it
    // will be called with: eta-expand it so the inner call specialises at that layout and writes,
    // returns and stores act on the caller's record rather than on a map copy.
    if let TypedExpr::Call { func, args, result_type, .. } = expr {
        let gslot = match func.as_ref() {
            TypedExpr::LocalGet { slot, .. } if state.generics.contains_key(slot) => Some(*slot),
            TypedExpr::LocalGet { slot, .. } => state.aliases.get(slot).copied(),
            _ => None,
        };
        for i in 0..args.len() {
            let is_anon_callback = match &args[i] {
                TypedExpr::LocalGet { slot, ty: Type::Function { params, .. }, .. } => {
                    state.direct_callable_fn_slots.contains(slot)
                        && state.anon_fns.contains_key(&canonical_anon_slot(*slot, state))
                        && params.iter().any(is_anon_struct_param)
                }
                _ => false,
            };
            if !is_anon_callback {
                continue;
            }
            let expected = expected_callback_params(func, args, i, result_type, gslot, state);
            if !expected.is_empty() {
                eta_expand_named_arg(&mut args[i], &expected, state);
            }
        }
    }

    // A generic function passed BY NAME as a call argument (`xs.filter(isBig)`): instantiate it at
    // the use site against the callee's expected function type (ADR-017), or leave it for the
    // "first-class value" diagnostic below.
    if let TypedExpr::Call { func, args, result_type, .. } = expr {
        instantiate_generic_value_args(func, args, result_type, callee_generic_slot, state);
    }

    // LITERAL-LAMBDA INLINE (the zero-box win, PERFORMANCE.md § Combinator inlining and fusion): if the callee is a thin intrinsic-combinator
    // wrapper (`map`/`filter`/`reduce` = `lin_map`/… forwarding its params) AND the callback argument
    // is a LITERAL lambda (capturing OR capture-less), inline the wrapper at THIS call site —
    // rewriting the call to a direct `lin_map(arr, <lambda>)` — so the literal lambda becomes visible
    // to the intrinsic's IR lowering (`lower_map`/…). The lowerer's Layer-2 gate then splices the body
    // straight into the loop with NO per-element box/unbox/closure-call when every capture is
    // resolvable, or falls through to its boxed closure-call path when one is not (gate-divergence
    // fix). Done before the type-spec path so the inlined direct-intrinsic form is what lowers. A
    // stored-fn callback (a `Function` VALUE, not a literal lambda node) falls through to the normal
    // (closure-call) specialization path.
    if let Some(gslot) = callee_generic_slot {
        if try_inline_combinator_wrapper(expr, gslot, state) {
            return;
        }
        // SCALAR-SORT INLINE (the zero-box sort win): `sort(arr, cmp)` over a provably-flat scalar
        // array with a CAPTURE-LESS LITERAL comparator is rewritten to a `lin_sort(arr, cmp)`
        // intrinsic, whose IR lowering (`lower_sort`) emits an inline stable merge sort over the flat
        // unboxed buffer with the comparator body spliced in — NO per-comparison box/unbox/closure
        // call. Everything else (non-scalar arrays, capturing/stored comparators, the boxed
        // `AnyVal`-array sort `sortBy` uses) falls through to the normal generic specialization (the pure-Lin merge sort,
        // still correct). Done before the type-spec path so the inlined intrinsic form is what lowers.
        if try_inline_scalar_sort(expr, gslot, state) {
            return;
        }
    }

    // Handle a call to a generic function (directly by name, or through a `val f = id` alias).
    // Copy `partial` before taking a mutable borrow of `expr` (borrow-checker: `expr` is also
    // passed to `repoint_call_native`/`boxed_fallback_call` as `&mut`, which needs full exclusive
    // access; reading through a pattern-bound reference into `expr` at that point would conflict).
    let call_is_partial_app = if let TypedExpr::Call { partial, .. } = expr { *partial } else { false };
    if let TypedExpr::Call { func, args, result_type, span, .. } = expr {
        if let TypedExpr::LocalGet { .. } = func.as_ref() {
            // STREAM RECEIVER: a generic combinator (`map`/`filter`/`reduce`/`while`) called with a
            // DEFINITELY-stream arg0 must NOT be native-specialized to its eager array body. Leave
            // the call as a plain Named import call so the IR lowerer (`lower_call`) redirects it to
            // the lazy `lin_stream_*` backend (mirrors the inline-bail above). Skipping the generic
            // path keeps the original import-binding `func` slot intact for that redirect.
            // Only the `std/iter` combinators redirect to a lazy backend; any OTHER generic
            // (a user `<T>(s: Stream<T>) => …`, or a stdlib generic such as `std/stream.collect`)
            // must still be specialised normally — skipping it left the call pointing at the
            // never-emitted generic original, which silently evaluated to `null`.
            let arg0_is_stream = args.first().map(|a| matches!(a.ty(), Type::Stream(_))).unwrap_or(false)
                && callee_generic_slot
                    .and_then(|gs| state.generics.get(&gs))
                    .is_some_and(|g| {
                        // The SAME predicate as the IR redirect (`stream_combinator_intrinsic_name`,
                        // built from `STD_ITER_STREAM_REDIRECTS`): a std/iter export with a lazy backend.
                        g.origin.as_deref() == Some("std/iter")
                            && lin_common::inline_lowered::std_iter_stream_intrinsic(&g.name).is_some()
                    });
            let generic_slot = if arg0_is_stream { None } else { callee_generic_slot };
            if let Some(gslot) = generic_slot {
                let g = &state.generics[&gslot];
                if let TypedExpr::Function { params, ret_type, body, .. } = &g.func {
                    let params = params.clone();
                    let ret_type = ret_type.clone();
                    let body = (**body).clone();
                    // Unify the generic signature against the concrete call types.
                    let mut subs: HashMap<u32, Type> = HashMap::new();
                    for (p, a) in params.iter().zip(args.iter()) {
                        merge_arg_subs(&p.ty, &a.ty(), &mut subs, &state.bind_env, state.lenient_json);
                    }
                    for p in params.iter() {
                        if let Type::TypeVar(id) = &p.ty {
                            if !subs.contains_key(id) {
                                if let Some(Type::Object { fields, .. }) = lin_check::compat::record_bound(*id) {
                                    subs.insert(*id, Type::object_sealing(fields));
                                }
                            }
                        }
                    }
                    // The checker seeds the bindings from the expected result BEFORE the arguments
                    // (ADR-017), so `val u: Int32 | Null = pick(c, 5, null)` binds `T = Int32 | Null`
                    // where the arguments alone (later wins) give `T = Null`, which `5` does not fit.
                    // When the argument-driven bindings do not fit every argument, take the checker's
                    // order (#736: the `Null` spec returned `null` for every call).
                    let fits = |subs: &HashMap<u32, Type>| {
                        params.iter().zip(args.iter()).all(|(p, a)| {
                            let pt = subst_type(&p.ty, subs);
                            mentions_generic_tv(&pt)
                                || lin_check::compat::arg_compatible_env(&a.ty(), &pt, Some(&state.bind_env), state.lenient_json)
                        })
                    };
                    if !matches!(ret_type, Type::Union(_)) && !fits(&subs) {
                        let mut seeded: HashMap<u32, Type> = HashMap::new();
                        seed_subs(&ret_type, result_type, &mut seeded);
                        seeded.retain(|_, t| !mentions_generic_tv(t));
                        if !seeded.is_empty() {
                            for (p, a) in params.iter().zip(args.iter()) {
                                merge_arg_subs(&p.ty, &a.ty(), &mut seeded, &state.bind_env, state.lenient_json);
                            }
                            if fits(&seeded) {
                                subs = seeded;
                            }
                        }
                    }
                    seed_subs(&ret_type, result_type, &mut subs);
                    // A bare `AnyVal` argument against a generic tuple param binds its
                    // still-unbound type parameters to `AnyVal`, after everything else and never
                    // overriding a binding — the same last pass as the checker (ADR-017).
                    for (p, a) in params.iter().zip(args.iter()) {
                        lin_check::weak_anyval_bind(&p.ty, &a.ty(), &mut subs);
                    }
                    if g.origin.as_deref() == Some("std/array") && g.name == "push" {
                        let ptys: Vec<Type> = params.iter().map(|p| p.ty.clone()).collect();
                        let atys: Vec<Type> = args.iter().map(|a| a.ty()).collect();
                        lin_check::dynamic_container_record_item_bind(&ptys, &atys, &mut subs);
                    }

                    // ITERABLE-UNION over a source with NO usable static element type. A combinator
                    // param of the form `T[] | Iterator | Stream` (the `for`/`while`/`map`/… iterable
                    // union) applied to an opaque `Iterator`/`Stream`, a dynamic `AnyVal` value, or an
                    // empty `Never[]` literal carries no concrete element, so its element TypeVar `T`
                    // is left unbound or bound to a non-concrete/garbage type. Such a source drives the
                    // combinator through the TAGGED runtime path (`lin_for`/…), the element arriving
                    // BOXED — so default `T` to the `AnyVal` wildcard. Without this, the call either
                    // errors "cannot infer" (the only-type-param `for`/`while` over an opaque iterator)
                    // or binds `T` to a representation that mismatches the boxed element (`for` over
                    // `if … else []`, an `AnyVal` value backed at runtime by a tagged array → an
                    // `i8`-vs-`ptr` callback-ABI clash at codegen).
                    for (p, a) in params.iter().zip(args.iter()) {
                        if let Some(elem_id) = iterable_union_elem_tv(&p.ty) {
                            let arg_ty = a.ty();
                            let arg_no_elem = matches!(arg_ty, Type::Iterator(_) | Type::Stream(_) | Type::TypeVar(_))
                                || matches!(&arg_ty, Type::Array(e) if matches!(**e, Type::Never));
                            let unresolved = match subs.get(&elem_id) {
                                None => true,
                                // `Never` (an empty `[]` literal element) and any non-concrete
                                // TypeVar are both "no usable element type" → take the AnyVal default.
                                Some(Type::Never) => true,
                                Some(t) => mentions_generic_tv(t),
                            };
                            if arg_no_elem && unresolved {
                                subs.insert(elem_id, Type::TypeVar(u32::MAX));
                            }
                        }
                    }

                    // A genuinely-`AnyVal` (wildcard) NON-FIRST argument flowing into a bare-TypeVar
                    // param that an earlier CONTAINER argument pinned to a concrete type
                    // (`push(uint8Arr, jsonVal)`, `push(out: Field[], field["bytes"]…)`) must REBIND
                    // that param's TypeVar to the AnyVal wildcard, so the call monomorphizes at the
                    // DYNAMIC `$AnyVal` representation. A `$AnyVal` push routes through `lin_push_dyn`,
                    // which converts the boxed element into the array's runtime element slot at
                    // RUNTIME — the representation the non-generic `push` used. Keeping the concrete
                    // binding instead forces the scalar-param body to receive a raw boxed AnyVal
                    // pointer it then `box_value`s as a scalar (`zext ptr` → codegen verifier error).
                    // Mirrors lin-check's `infer_call`/`infer_dot_call` AnyVal-item rebind. First arg is
                    // the container and keeps its concrete element binding.
                    for (i, p) in params.iter().enumerate() {
                        if i == 0 { continue; }
                        if let Type::TypeVar(id) = &p.ty {
                            if *id != u32::MAX {
                                // A bare-TypeVar item type — the AnyVal wildcard `MAX` OR a leftover
                                // unsolved checker inference var (e.g. `src[i]` indexing an `AnyVal` is
                                // typed `TypeVar(2)`) — is a DYNAMIC value with no concrete scalar
                                // representation. It cannot be soundly stored into a concrete-scalar
                                // element slot, so route the push dynamically.
                                let item_is_any_val = args.get(i)
                                    .map(|a| matches!(a.ty(), Type::TypeVar(_)))
                                    .unwrap_or(false);
                                let bound_concrete = subs.get(id).map(|b| !b.contains_type_var()).unwrap_or(false);
                                if item_is_any_val && bound_concrete {
                                    subs.insert(*id, Type::TypeVar(u32::MAX));
                                }
                            }
                        }
                    }

                    // IN-PLACE RECEIVER MUTATOR over a CONTAINER-STORED array (silent data-loss
                    // fix): `push(obj[k], rec)` / `set(m[k], i, rec)` where `rec`'s record type is
                    // PACKABLE pins `T` to the packed-sealed element via the `item` arg, which would
                    // select the `push$Obj_…`/packed specialization. But the receiver `obj[k]` reads a
                    // BOXED tagged array out of the container, so the packed specialization's arg-coercion
                    // MATERIALIZES a fresh detached packed buffer (`sealed_array_project_owned`), the push
                    // mutates the copy, and the array still stored in the container is never written back
                    // (`length(obj[k])` re-reads the empty original). REBIND every packable-sealed binding
                    // to the AnyVal wildcard so the call specializes at the boxed `$AnyVal` representation
                    // (`lin_push_dyn` / `lin_array_set`), mutating the REAL stored array — the SAME path
                    // that already makes the direct-`AnyVal`-receiver `push(arr, rec)` case correct. Only
                    // fires for an in-place-mutator receiver that is a container index read yielding a
                    // boxed array; a typed `Pt[]` local/param keeps its packed fast path untouched.
                    if receiver_mutator_over_boxed_indexed_array(&g_name(state, gslot), args) {
                        for v in subs.values_mut() {
                            if mentions_sealed(v) || mentions_named(v) {
                                *v = Type::TypeVar(u32::MAX);
                            }
                        }
                    }

                    // A hidden record parameter instantiated at a caller record whose declared fields
                    // are typed differently is shared only where `anon_safety` proves every use safe;
                    // a read-only use converts the argument to the declared record, anything else is
                    // a compile error.
                    {
                        let g_origin = state.generics[&gslot].origin.clone();
                        let g_fname = state.generics[&gslot].name.clone();
                        let mut jparams = params.clone();
                        let mut layouts: Vec<(usize, Type)> = Vec::new();
                        for (i, p) in params.iter().enumerate() {
                            let Type::TypeVar(id) = &p.ty else { continue };
                            let Some(Type::Object { fields: bf, .. }) = lin_check::compat::record_bound(*id) else { continue };
                            let closed = Type::object_sealing(bf);
                            jparams[i].ty = closed.clone();
                            let inst = match subs.get(id) {
                                Some(Type::Named(n)) => Type::named_record_fields(n)
                                    .map(|fields| Type::Object { fields, sealed: true, name: Some(n.clone()) }),
                                other => other.cloned(),
                            };
                            if let Some(inst @ Type::Object { .. }) = inst {
                                if inst != closed {
                                    layouts.push((i, inst));
                                }
                            }
                        }
                        if !layouts.is_empty() {
                            let asked = layouts.clone();
                            let Some(kept) = judge_share_layouts(&jparams, &body, &g_fname, g_origin, layouts, *span, state) else { return };
                            for (i, _) in asked {
                                if !kept.iter().any(|(k, _)| *k == i) {
                                    if let Type::TypeVar(id) = &params[i].ty {
                                        subs.insert(*id, jparams[i].ty.clone());
                                    }
                                }
                            }
                        }
                    }

                    // A function that returns its record parameter joined with another record hands back
                    // a union, which holds copies: at an instance whose layout differs from the other
                    // record's, a write through the result would not reach the caller's record.
                    if lin_check::compat::mentions_hidden_join(&ret_type) {
                        let inst_ret = subst_type(&ret_type, &subs);
                        if has_record_union(&inst_ret) {
                            let fname = state.generics[&gslot].name.clone();
                            state.diagnostics.push(
                                Diagnostic::error(
                                    *span,
                                    format!(
                                        "'{fname}' returns the record it was given joined with a different record, and this call passes a record with other fields: the result would be a copy"
                                    ),
                                )
                                .with_help(
                                    "a write through the result would not reach the caller's record; pass a record with exactly the declared fields, or return one or the other".to_string(),
                                ),
                            );
                            return;
                        }
                    }

                    // GAP 2 SAFETY: a quantified type param may be bound to a type that still
                    // mentions a NON-CONCRETE TypeVar — either the `u32::MAX` AnyVal wildcard (a
                    // `AnyVal` argument, see Gap 1) or a leftover/unsolved checker inference var
                    // (e.g. `TypeVar(44)`, id < GENERIC_TV_BASE). Materializing a specialization
                    // keyed on such a value would read/allocate the array at a BOGUS element type
                    // (`$T44` / `$T4294967295` garbage monomorph → runtime capacity overflow /
                    // heap corruption). The MAIN-module path historically tolerated this only
                    // because such cases rarely arose; the IMPORT path (a stdlib fn calling a
                    // sibling generic on its own `AnyVal` param) hits it routinely. Resolve EVERY
                    // non-concrete TypeVar (any id) to the AnyVal wildcard, producing a tagged
                    // `$AnyVal` monomorph that is representation-consistent and correct.
                    // A quantified param `U` whose return position is determined by a LAMBDA arg's
                    // body — i.e. `U` appears as the RETURN of a function-typed param (`f: (T)=>U`)
                    // — can be left self-bound (`U -> TypeVar(U)`) when that body's inferred type is
                    // dynamic (the `AnyVal` wildcard or an unresolved/index-derived TypeVar):
                    // bidirectional checking records the lambda's return as the expected `U` rather
                    // than the dynamic type, so the self-binding is a no-op that hides an `AnyVal`
                    // result (e.g. `map(arr, x => x + i)` where `i` is an `AnyVal` `for`-lambda param
                    // so `x + i` is `AnyVal` — the RAPTOR #5 cascade). Resolve such ids to `AnyVal` so
                    // the call materialises a correct tagged `$AnyVal` monomorph instead of erroring
                    // as "cannot infer". A genuinely uninferrable param (e.g. `<T>(): T => 0` called
                    // bare) is NOT a lambda-return param, so it still errors below.
                    let lambda_return_ids = function_param_return_tv_ids(&params);
                    // PHANTOM RETURN PARAMS: a quantified id that appears ONLY nested inside the
                    // return type (e.g. the `E` of `ok = <T,E>(v: T): Result<T,E>`, which lives
                    // exclusively in the un-constructed `failure` arm `{ error: E }` of the result
                    // union) is determined by nothing at the call — no argument carries it and the
                    // value built never inhabits that arm. The union-arm matching binds it to ITSELF
                    // (`E -> TypeVar(E)`), which would trip the "cannot infer" error. Such a param is
                    // a representation-irrelevant phantom: erase it to the `$AnyVal` wildcard exactly
                    // like an `AnyVal`-bodied lambda-return param. This is NOT the genuinely-uninferrable
                    // `mk = <T>(): T => 0` case — there `T` IS the BARE return type (a top-level
                    // occurrence), so it is excluded below and still errors.
                    let phantom_return_ids = phantom_return_param_ids(&params, &ret_type);
                    for (id, v) in subs.iter_mut() {
                        let is_self_bound = matches!(v, Type::TypeVar(vid) if *vid == *id);
                        if is_self_bound
                            && (lambda_return_ids.contains(id) || phantom_return_ids.contains(id))
                        {
                            *v = Type::TypeVar(u32::MAX);
                        } else {
                            *v = erase_nonconcrete_typevars(v);
                        }
                        if !state.local_generic_tvs.is_empty() {
                            let dynamic: HashMap<u32, Type> =
                                state.local_generic_tvs.iter().map(|id| (*id, Type::TypeVar(u32::MAX))).collect();
                            *v = subst_type(v, &dynamic);
                        }
                        *v = unroll_named_nullable_binding(v);
                        *v = unroll_named_record_binding(v);
                    }

                    // Fully instantiated ⇔ every quantified id has a (now AnyVal-erased) binding
                    // that no longer mentions a quantified generic TypeVar AND nothing is left
                    // unconstrained.
                    let all_quantified = subs
                        .keys()
                        .all(|id| *id >= GENERIC_TV_BASE && *id != u32::MAX);
                    let fully_concrete = !subs.is_empty()
                        && all_quantified
                        && subs.values().all(|t| !mentions_generic_tv(t));

                    // SEALED-RECORD BOUNDARY: a combinator listed in `combinator_unsound_over_sealed` is
                    // routed through the type-erased boxed fallback when its type arguments hold a packed
                    // record: the call materializes the sealed array to its boxed view at the argument
                    // boundary and re-coerces the boxed result back to the sealed representation.
                    let sealed_arg = subs.values().any(mentions_sealed);
                    let unsound_combinator = combinator_unsound_over_sealed(&g_name(state, gslot));

                    // A cross-module generic whose body reads a top-level `var` GLOBAL of its origin
                    // module (e.g. `std/random`'s `pick`/`shuffled` over the global `g: Rng`) cannot
                    // be native-specialized: the spec is cloned into THIS module, where that global
                    // is out of scope and the reference is dropped (an arg to a call vanishes →
                    // codegen arity error). Route to the boxed (type-erased) original, which stays in
                    // the origin module where the global resolves.
                    let refs_origin_global = state.generics.get(&gslot)
                        .and_then(|gf| gf.origin.as_ref())
                        .and_then(|p| state.imports.get(p).map(|m| (p.clone(), m)))
                        .map(|(_, m)| body_refs_origin_global_var(&body, m))
                        .unwrap_or(false);

                    // CALLBACK DEVIRT: for any generic callee with a function-typed parameter
                    // whose argument is a bare reference to a top-level NO-CAPTURE function `L`,
                    // mint a per-callback specialization. The callback param is substituted with `L`
                    // during materialization, turning the per-element indirect boxed call into a
                    // direct call. Only reached when the spec is otherwise sound to native-specialize
                    // (the boxed-fallback routing below takes priority); a field/index callback, a
                    // capturing closure, or an inline lambda is not a bare no-capture-fn `LocalGet`,
                    // so it stays on the closure-indirect path.
                    let callback_devirt = find_callback_devirt(&params, &body, gslot, state.generics.get(&gslot).and_then(|g| g.origin.clone()).as_deref(), args, &subs, state);

                    // `std/object`'s callback `entries(map, f)` over a typed `{ K: V }` map: keep the
                    // call on the imported generic symbol (`std_object_entries…`) instead of
                    // native-specializing it, so the lowering's ENTRIES INLINE slot-walk
                    // (`lower_entries_inline`, which matches that symbol) still fires — it splices
                    // the callback body into a direct `LinMap` walk with no per-key re-lookup. When
                    // the inline gate declines (non-inlinable callback) the boxed original runs: it
                    // reads the map through the runtime-key-tag dispatch (`lin_map_get_tagged_key`)
                    // and hands the callback a TAGGED `[K, V]` pair — the layout a `FixedArray`
                    // always has — so it is correct for any key type (ADR-026).
                    let object_origin = state.generics.get(&gslot).and_then(|g| g.origin.as_deref())
                        == Some("std/object");
                    let object_entries_inline = object_origin
                        && args.len() == 2
                        && g_name(state, gslot) == "entries"
                        && matches!(args[0].ty(), Type::Map { .. });
                    // The ARRAY-returning `std/object` introspection wrappers must never take the
                    // boxed fallback: their boxed body returns a TAGGED `V[]` / `K[]` / map, which a
                    // flat-scalar or packed-record result type would then misread. Exempt them from
                    // the specialization budget (each instantiation is a tiny body).
                    let object_never_boxed = object_origin
                        && matches!(g_name(state, gslot).as_str(), "keys" | "values" | "entries" | "fromEntries")
                        && !object_entries_inline;

                    if fully_concrete && state.force_boxed.contains(&gslot) {
                        // ADR-036: the mock owns the canonical symbol and is lowered with the
                        // generic (boxed) ABI — box args / unbox the result, never specialise.
                        // Checked first so it also wins over the std/object special cases.
                        state.boxed_fallback_used.insert(gslot);
                        boxed_fallback_call(expr, gslot, &params, &ret_type, state, call_is_partial_app);
                    } else if fully_concrete && object_entries_inline {
                        state.boxed_fallback_used.insert(gslot);
                        boxed_fallback_call(expr, gslot, &params, &ret_type, state, call_is_partial_app);
                    } else if fully_concrete && refs_origin_global {
                        // Boxed fallback: keep the origin-module body (global in scope), share one copy.
                        state.boxed_fallback_used.insert(gslot);
                        boxed_fallback_call(expr, gslot, &params, &ret_type, state, call_is_partial_app);
                    } else if fully_concrete && sealed_arg && unsound_combinator {
                        // Materialize-to-boxed boundary: keep the type-erased generic original and
                        // route this call through it. `box_value` converts the sealed array/record
                        // to its boxed view at the arg boundary; the wrapping Coerce re-seals the
                        // result. (No specialization budget interaction — the boxed original is shared.)
                        state.boxed_fallback_used.insert(gslot);
                        boxed_fallback_call(expr, gslot, &params, &ret_type, state, call_is_partial_app);
                    } else if fully_concrete && instantiates_at_larger_type(state, gslot, &subs) {
                        // Polymorphic recursion: each level would need a strictly larger type, so
                        // specialising never reaches a fixpoint. Share the boxed original.
                        state.boxed_fallback_used.insert(gslot);
                        boxed_fallback_call(expr, gslot, &params, &ret_type, state, call_is_partial_app);
                    } else if fully_concrete {
                        // Sound to native-specialize (no sealed arg, or a sealed arg through a
                        // projection-style combinator that reads the packed element correctly).
                        // Respect the per-generic native-specialization budget.
                        let callback_devirt = match callback_devirt {
                            Some(cb) => Some(cb),
                            None => {
                                let origin = state.generics.get(&gslot).and_then(|g| g.origin.clone());
                                if call_is_partial_app {
                                    None
                                } else {
                                    lift_capture_free_callback(gslot, &params, &body, origin.as_deref(), args, &subs, state)
                                }
                            }
                        };
                        let callback_devirt = callback_within_allowance(state, gslot, &subs, callback_devirt)
                            .filter(|_| !call_is_partial_app);
                        let key = instantiation_key(gslot, &subs, &callback_devirt);
                        let known = state.specs.contains_key(&key);
                        let count = *state.per_generic_count.get(&gslot).unwrap_or(&0);
                        if known
                            || callback_devirt.is_some()
                            || count < state.budget
                            || object_never_boxed
                        {
                            let base_name = g_name(state, gslot);
                            let site = expr.span();
                            let spec_slot = native_spec_slot(state, gslot, &base_name, key, subs.clone(), callback_devirt.clone(), site);
                            let dropped = callback_devirt.as_ref().filter(|_| spec_drops_callback_param(&base_name, state.generics.get(&gslot).and_then(|g| g.origin.as_deref())));
                            if let (Some(cb), TypedExpr::Call { args, .. }) = (dropped, &mut *expr) {
                                args.remove(cb.param_index);
                                let mut kept = params.clone();
                                kept.remove(cb.param_index);
                                repoint_call_native(expr, &kept, &ret_type, &body, &subs, spec_slot, call_is_partial_app);
                            } else {
                                repoint_call_native(expr, &params, &ret_type, &body, &subs, spec_slot, call_is_partial_app);
                            }
                        } else {
                            // Budget exceeded: fall back to one shared boxed copy of the original.
                            if state.boxed_fallback_used.insert(gslot) {
                                let name = g_name(state, gslot);
                                let budget = state.budget;
                                let (what, help) = if state.generics.get(&gslot).is_some_and(|g| has_hidden_record_param(&g.func)) {
                                    (
                                        "function",
                                        "further record layouts are compiled as a single shared copy that reads fields by name — correct, but slower than a per-layout specialization",
                                    )
                                } else {
                                    (
                                        "generic function",
                                        "further instantiations are compiled as a single boxed (type-erased) copy — correct, but slower than a per-type specialization",
                                    )
                                };
                                state.diagnostics.push(
                                    Diagnostic::warning(*span, format!(
                                        "{what} '{name}' exceeded the specialization budget of {budget} distinct {}",
                                        if what == "function" { "record layouts" } else { "instantiations" }
                                    ))
                                    .with_help(help.to_string())
                                );
                            }
                            boxed_fallback_call(expr, gslot, &params, &ret_type, state, call_is_partial_app);
                        }
                    } else if mentions_unconstrained(&subs, &params, &ret_type) {
                        // A type parameter is not pinned down by the arguments or the result type:
                        // we cannot pick a concrete monomorphization. This is a hard error rather
                        // than silently-wrong code.
                        let name = g_name(state, gslot);
                        state.diagnostics.push(
                            Diagnostic::error(*span, format!(
                                "cannot infer a concrete type for the type parameter(s) of generic function '{}' at this call",
                                name
                            ))
                            .with_help("annotate the argument(s) or the surrounding context so every type parameter is determined".to_string())
                        );
                        // Keep the original around so codegen still has a (boxed) definition.
                        state.boxed_fallback_used.insert(gslot);
                        boxed_fallback_call(expr, gslot, &params, &ret_type, state, call_is_partial_app);
                    } else {
                        // No substitution at all (e.g. a generic used purely as a value here).
                        state.used_generic_slots.insert(gslot);
                    }
                }
            }
        }
    }

    // CALLBACK DEVIRT for a non-generic function: a direct call whose function-typed parameter
    // receives a bare top-level no-capture function is repointed at a clone of the callee in which
    // that parameter is the known function, so the per-element call is direct instead of boxed.
    let devirt_site = expr.span();
    if let TypedExpr::Call { func, args, partial: false, .. } = expr {
        if let TypedExpr::LocalGet { slot: fn_slot, .. } = func.as_ref() {
            let fn_slot = *fn_slot;
            if let Some(callee) = state.hof_fns.get(&fn_slot) {
                if let TypedExpr::Function { params, body, .. } = &callee.func {
                    if args.len() == params.len() {
                        let subs = HashMap::new();
                        let params = params.clone();
                        let body = body.clone();
                        let cb = lift_capture_free_callback(fn_slot, &params, &body, None, args, &subs, state);
                        if let Some(cb) = callback_within_allowance(state, fn_slot, &subs, cb) {
                            let key = instantiation_key(fn_slot, &subs, &Some(cb.clone()));
                            {
                                let base_name = g_name(state, fn_slot);
                                let spec_slot = native_spec_slot(state, fn_slot, &base_name, key, subs, Some(cb.clone()), devirt_site);
                                let drops = spec_drops_callback_param(&base_name, None);
                                if let TypedExpr::Call { func, args, .. } = expr {
                                    if let TypedExpr::LocalGet { slot, ty, .. } = func.as_mut() {
                                        *slot = spec_slot;
                                        if drops {
                                            if let Type::Function { params: fp, required, .. } = ty {
                                                fp.remove(cb.param_index);
                                                if cb.param_index < *required {
                                                    *required -= 1;
                                                }
                                            }
                                        }
                                    }
                                    if drops {
                                        args.remove(cb.param_index);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // D3: anon-layout specialization. Detect a direct call to a function with anonymous structural
    // parameters where at least one argument is a wider concrete sealed record. Mint a per-layout
    // specialisation so the body reads/writes at the caller's concrete offsets (sharing, no copy).
    let expr_span = expr.span();
    if let TypedExpr::Call { func, args, .. } = expr {
        if let TypedExpr::LocalGet { slot: fn_slot, .. } = func.as_ref() {
            let fn_slot = canonical_anon_slot(*fn_slot, state);
            if state.anon_fns.contains_key(&fn_slot) {
                // Collect per-param concrete layouts for params that are anon structural types AND
                // whose argument is a wider/different concrete sealed type.
                let layouts: Vec<(usize, Type)> = if let TypedExpr::Function { params, .. } = &state.anon_fns[&fn_slot].func {
                    params.iter().enumerate().filter_map(|(i, param)| {
                        if !is_anon_struct_param(&param.ty) { return None; }
                        let arg_ty = args.get(i)?.ty();
                        if anon_layout_needs_spec(&param.ty, &arg_ty) { Some((i, arg_ty)) } else { None }
                    }).collect()
                } else {
                    vec![]
                };
                let layouts = match anon_share_layouts(fn_slot, layouts, expr_span, state) {
                    Some(l) => l,
                    None => return,
                };
                if !layouts.is_empty() {
                    let key = anon_layout_key(fn_slot, &layouts.iter().map(|(i, t)| (*i, t)).collect::<Vec<_>>());
                    let spec_slot = if let Some(info) = state.anon_specs.get(&key) {
                        info.slot
                    } else {
                        let count = *state.anon_per_fn_count.get(&fn_slot).unwrap_or(&0);
                        if count < state.budget {
                            let base_name = &state.anon_fns[&fn_slot].name.clone();
                            let layout_suffix: String = layouts.iter()
                                .map(|(i, t)| format!("p{}_{}", i, mangle_type(t)))
                                .collect::<Vec<_>>()
                                .join("_");
                            let mut spec_name = format!("{}$L{}", base_name, layout_suffix);
                            // Two same-named anon-layout functions (overloads / an import plus a
                            // local) can share a layout suffix: disambiguate on an ACTUAL collision.
                            if state.anon_specs.values().any(|i| i.name == spec_name && i.fn_slot != fn_slot) {
                                spec_name = format!("{}__g{}", spec_name, fn_slot);
                            }
                            let s = state.next_slot;
                            state.next_slot += 1;
                            state.anon_specs.insert(key.clone(), AnonSpecInfo {
                                fn_slot,
                                slot: s,
                                name: spec_name,
                                layouts: layouts.clone(),
                            });
                            *state.anon_per_fn_count.entry(fn_slot).or_insert(0) += 1;
                            state.anon_worklist.push(key);
                            s
                        } else {
                            // Budget exhausted — leave the call as-is (falls back to today's copy path).
                            return;
                        }
                    };
                    // Repoint the call to the specialisation. The specialised function's param types
                    // ARE the concrete arg types, so no coercion is inserted by lower_coerce_arg. Its
                    // return type is `anon_spec_ret`: the call takes it, converted back to the type
                    // the call site was checked at where that differs (`anon_spec_call`).
                    let anon_fn = &state.anon_fns[&fn_slot];
                    let TypedExpr::Function { params, .. } = &anon_fn.func else { return };
                    // Build the specialised param types (anon params replaced by concrete, rest unchanged).
                    let spec_params: Vec<Type> = params.iter().enumerate().map(|(i, p)| {
                        if let Some((_, t)) = layouts.iter().find(|(li, _)| *li == i) {
                            t.clone()
                        } else {
                            p.ty.clone()
                        }
                    }).collect();
                    let required = params.iter().filter(|p| p.default.is_none()).count();
                    let spec_ret = anon_spec_ret(fn_slot, &layouts, &state);
                    let spec_fn_ty = Type::Function {
                        params: spec_params,
                        ret: Box::new(spec_ret.clone()),
                        required,
                        lset: lin_check::types::LambdaSet::Top,
                        opaque: false,
                    };
                    if let TypedExpr::LocalGet { slot: fslot, ty, .. } = func.as_mut() {
                        *fslot = spec_slot;
                        *ty = spec_fn_ty;
                    }
                    let partial = anon_spec_ret_partial(fn_slot, &layouts, &state);
                    anon_spec_call(expr, spec_ret, partial);
                }
            }
        }
    }
}

/// A generic function's ORIGINAL definition that step 4 drops (not used as a value, not a boxed-fallback
/// target, not kept for importers). Its body is never lowered, so a generic function named as a value
/// inside it (`<T>(xs: T[]) => xs.filter(isError)`, where `T` is still rigid) is not a first-class use:
/// each specialisation rewrites its own copy at the concrete type (ADR-017). Mirrors step 4's `keep`.
fn is_dropped_generic_original(
    stmt: &TypedStmt,
    generic_slots: &std::collections::HashSet<usize>,
    state: &MonoState,
    keep_all_originals: bool,
) -> bool {
    match stmt {
        TypedStmt::Val { slot, value: TypedExpr::Function { .. }, .. } if generic_slots.contains(slot) => {
            !keep_all_originals && !state.used_generic_slots.contains(slot) && !state.boxed_fallback_used.contains(slot)
        }
        _ => false,
    }
}

/// True when instantiating `gslot` at `subs` from inside a specialisation whose chain of
/// requesting specialisations already contains `gslot` at a smaller total type depth. The same
/// body would then request an ever larger instantiation (polymorphic recursion, direct or
/// through other generics), so specialising never reaches a fixpoint.
fn instantiates_at_larger_type(state: &MonoState<'_>, gslot: usize, subs: &HashMap<u32, Type>) -> bool {
    let new_depth = subs_depth(subs);
    let mut cur = state.drain_key.as_ref();
    while let Some(key) = cur {
        if let Some(info) = state.specs.get(key) {
            if info.generic_slot == gslot && subs_depth(&info.subs) < new_depth {
                return true;
            }
        }
        cur = state.spec_parent.get(key);
    }
    false
}

fn subs_depth(subs: &HashMap<u32, Type>) -> usize {
    subs.values().map(type_depth).sum()
}

/// Constructor nesting depth. A union is as deep as its deepest member: widening a binding to
/// `T | Null` is not growth.
fn type_depth(ty: &Type) -> usize {
    let children: Vec<&Type> = match ty {
        Type::Array(t) | Type::Iterator(t) | Type::Shared(t) | Type::Stream(t) | Type::Promise(t) => vec![t],
        Type::Opaque(_, ts) | Type::FixedArray(ts) => ts.iter().collect(),
        Type::Union(ts) => return ts.iter().map(type_depth).max().unwrap_or(0),
        Type::Map { key, value, .. } => vec![key, value],
        Type::Object { fields, .. } => fields.values().collect(),
        Type::Function { params, ret, .. } => params.iter().chain(std::iter::once(ret.as_ref())).collect(),
        _ => return 0,
    };
    1 + children.into_iter().map(type_depth).max().unwrap_or(0)
}

/// Seed bindings from the call's EXPECTED result type: only fills type parameters the arguments
/// left unbound, never overrides one (the result type is a hint, not evidence — letting it widen
/// or replace an argument's binding would corrupt `T`).
fn seed_subs(pattern: &Type, actual: &Type, subs: &mut HashMap<u32, Type>) {
    let mut fresh: HashMap<u32, Type> = HashMap::new();
    collect_subs(pattern, actual, &mut fresh);
    for (id, ty) in fresh {
        subs.entry(id).or_insert(ty);
    }
}

/// Unify one argument against its parameter and merge the bindings into `subs` with the checker's
/// precedence (ADR-017, #476): the SAME rule the checker applies across arguments
/// (`compat::keep_established_binding`, evaluated against the module's type env and `lenient_json`
/// flag, so `Named` aliases are compared structurally exactly as the checker does). An established
/// binding survives a later argument assignable to it; otherwise the later argument wins. So
/// `twoP(1, e)` with `e: Int32 | Error` binds `T = Int32 | Error`, and `twoP(1, 2.5)` binds
/// `T = Float64`. Plain first-wins specialised at `T = Int32` while the typed arguments carried the
/// wider type, reading a boxed union/Float64 as a raw `Int32` (garbage).
pub(crate) fn merge_arg_subs(
    pattern: &Type,
    actual: &Type,
    subs: &mut HashMap<u32, Type>,
    env: &lin_check::env::TypeEnv,
    lenient_json: bool,
) {
    let mut fresh: HashMap<u32, Type> = HashMap::new();
    collect_subs(pattern, actual, &mut fresh);
    for (id, ty) in fresh {
        let ty = lin_check::compat::record_param_instance(id, &ty, Some(env)).unwrap_or(ty);
        match subs.get(&id) {
            Some(prev) if *prev == ty => {}
            Some(prev) if lin_check::compat::keep_established_binding(prev, &ty, Some(env), lenient_json) => {}
            _ => {
                subs.insert(id, ty);
            }
        }
    }
}

/// ADR-017: a generic function named as a call ARGUMENT (`xs.filter(isBig)`, `apply(isBig, 3)`)
/// is instantiated at the use site. The callee's parameter type for that argument, with the type
/// parameters pinned by the other arguments (and the expected result) substituted, is the expected
/// function type; when its parameter types are concrete the argument is replaced by the lambda
/// `(p0, p1, ..) => g(p0, p1, ..)` over those types, and the inner call is specialised by the usual
/// call rewrite. When the expected type is not concrete (or has fewer parameters than `g`), the
/// argument is left untouched and the first-class-value diagnostic reports it: before this, such an
/// argument was eta-expanded over `g`'s own unbound type parameters and silently miscompiled.
fn instantiate_generic_value_args(
    func: &TypedExpr,
    args: &mut [TypedExpr],
    result_type: &Type,
    callee_generic_slot: Option<usize>,
    state: &mut MonoState<'_>,
) {
    let value_indices: Vec<usize> = args
        .iter()
        .enumerate()
        .filter(|(_, a)| has_generic_value_ref(a, state))
        .map(|(i, _)| i)
        .collect();
    for i in value_indices {
        // The expected type of argument `i`.
        let expected: Option<Type> = match callee_generic_slot {
            Some(cg) => {
                let Some(TypedExpr::Function { params, ret_type, .. }) =
                    state.generics.get(&cg).map(|g| &g.func)
                else {
                    continue;
                };
                let mut subs: HashMap<u32, Type> = HashMap::new();
                for (p, a) in params.iter().zip(args.iter()) {
                    if has_generic_value_ref(a, state) {
                        continue;
                    }
                    merge_arg_subs(&p.ty, &a.ty(), &mut subs, &state.bind_env, state.lenient_json);
                }
                seed_subs(ret_type, result_type, &mut subs);
                params.get(i).map(|p| subst_type(&p.ty, &subs))
            }
            None => match func.ty() {
                Type::Function { params, .. } => params.get(i).cloned(),
                _ => None,
            },
        };
        let Some(expected) = expected else { continue };
        instantiate_in_value(&mut args[i], &expected, state);
    }
}

/// Does `e` contain, in a value position that [`instantiate_in_value`] reaches, a bare reference to a
/// generic function (or an alias of one)?
fn has_generic_value_ref(e: &TypedExpr, state: &MonoState<'_>) -> bool {
    match e {
        TypedExpr::LocalGet { slot, .. } => state.generics.contains_key(slot) || state.aliases.contains_key(slot),
        TypedExpr::If { then_br, else_br, .. } => has_generic_value_ref(then_br, state) || has_generic_value_ref(else_br, state),
        TypedExpr::Block { expr, .. } => has_generic_value_ref(expr, state),
        TypedExpr::MakeArray { elements, .. } => elements.iter().any(|x| has_generic_value_ref(x, state)),
        _ => false,
    }
}

/// `F | Null` (a nullable function type) is the type of a value that, when present, is an `F`: the function type a
/// generic function reference placed there is instantiated at.
fn nullable_function_member(ty: &Type) -> Option<&Type> {
    let Type::Union(ms) = ty else { return None };
    let mut non_null = ms.iter().filter(|m| !matches!(m, Type::Null));
    match (non_null.next(), non_null.next()) {
        (Some(f @ Type::Function { .. }), None) if ms.iter().any(|m| matches!(m, Type::Null)) => Some(f),
        _ => None,
    }
}

/// Instantiate every generic function reference in the value positions of `e` (the value itself, the
/// branches of an `if`, a block's tail, the elements of an array literal) at the function type the
/// context `expected` requires. A position whose expected type is not concrete is left for the
/// first-class-value diagnostic.
fn instantiate_in_value(e: &mut TypedExpr, expected: &Type, state: &mut MonoState<'_>) {
    let expected = nullable_function_member(expected).unwrap_or(expected);
    match e {
        TypedExpr::LocalGet { slot, .. } => {
            let gslot = if state.generics.contains_key(slot) {
                *slot
            } else {
                match state.aliases.get(slot) {
                    Some(g) => *g,
                    None => return,
                }
            };
            instantiate_generic_ref_at(e, gslot, expected, state);
        }
        TypedExpr::If { then_br, else_br, result_type, .. } => {
            instantiate_in_value(then_br, expected, state);
            instantiate_in_value(else_br, expected, state);
            if !mentions_generic_tv(expected) && matches!(expected, Type::Function { .. }) {
                *result_type = expected.clone();
            }
        }
        TypedExpr::Block { expr, ty, .. } => {
            instantiate_in_value(expr, expected, state);
            if !mentions_generic_tv(expected) && matches!(expected, Type::Function { .. }) {
                *ty = expected.clone();
            }
        }
        TypedExpr::MakeArray { elements, ty, .. } => {
            if let Type::Array(elem) = expected {
                for x in elements.iter_mut() {
                    instantiate_in_value(x, elem, state);
                }
                if !mentions_generic_tv(expected) {
                    *ty = expected.clone();
                }
            }
        }
        _ => {}
    }
}

/// Rewrite the bare reference `expr` to the generic function `gslot` into the lambda
/// `(p0, p1, ..) => g(p0, ..)` over the parameter types of the expected function type, when those are
/// concrete (see [`instantiate_generic_value_args`]); otherwise leave it.
fn instantiate_generic_ref_at(expr: &mut TypedExpr, gslot: usize, expected: &Type, state: &mut MonoState<'_>) {
    {
        let Type::Function { params: exp_params, ret: exp_ret, .. } = expected else { return };
        let (g_params, g_ret, g_ty) = match state.generics.get(&gslot).map(|g| &g.func) {
            Some(f @ TypedExpr::Function { params, ret_type, .. }) => {
                (params.clone(), ret_type.clone(), f.ty())
            }
            _ => return,
        };
        if g_params.len() > exp_params.len()
            || exp_params.iter().take(g_params.len()).any(mentions_generic_tv)
        {
            return;
        }
        let mut gsubs: HashMap<u32, Type> = HashMap::new();
        for (gp, e) in g_params.iter().zip(exp_params.iter()) {
            collect_subs(&gp.ty, e, &mut gsubs);
        }
        let ret = subst_type(&g_ret, &gsubs);
        if mentions_generic_tv(&ret)
            || g_params.iter().any(|gp| mentions_generic_tv(&subst_type(&gp.ty, &gsubs)))
        {
            return;
        }
        // The wrapper must return the callee's EXPECTED return type, not just the generic's
        // substituted one: `id` passed where `(Int32) => Int32 | Null` is expected returns a boxed
        // union there, so a raw `Int32` would be misread. Coerce when the expected type is concrete
        // and the generic's result is assignable to it; leave the argument to the first-class-value
        // diagnostic when it is not.
        let exp_ret_concrete = !mentions_generic_tv(exp_ret);
        if exp_ret_concrete && **exp_ret != ret && !lin_check::compat::is_compatible(&ret, exp_ret) {
            return;
        }
        let span = expr.span();
        // The lambda takes EVERY expected parameter (the generic consumes the leading ones), so its
        // type is exactly the expected function type.
        let lam_params: Vec<TypedParam> = (0..exp_params.len())
            .map(|k| {
                let sl = state.next_slot;
                state.next_slot += 1;
                TypedParam { slot: sl, name: format!("__gv{}", k), ty: exp_params[k].clone(), default: None }
            })
            .collect();
        let call_args: Vec<TypedExpr> = lam_params
            .iter()
            .take(g_params.len())
            .map(|p| TypedExpr::LocalGet { slot: p.slot, ty: p.ty.clone(), span })
            .collect();
        let call = TypedExpr::Call {
            func: Box::new(TypedExpr::LocalGet { slot: gslot, ty: g_ty, span }),
            args: call_args,
            result_type: ret.clone(),
            is_tail: false,
            partial: false,
            span,
        };
        let (body, lam_ret) = if exp_ret_concrete && **exp_ret != ret {
            (
                TypedExpr::Coerce { span, from: ret.clone(), to: (**exp_ret).clone(), expr: Box::new(call) },
                (**exp_ret).clone(),
            )
        } else {
            (call, ret)
        };
        let mut lam = TypedExpr::Function {
            name: None,
            params: lam_params,
            body: Box::new(body),
            ret_type: lam_ret,
            captures: vec![],
            span,
            lambda_id: 0,
        };
        rewrite_expr(&mut lam, state);
        *expr = lam;
    }
}

/// Intrinsic combinators that invoke their callback argument once per element.
fn is_callback_intrinsic(name: &str) -> bool {
    matches!(
        name,
        "lin_map" | "lin_filter" | "lin_reduce" | "lin_for" | "lin_while" | "lin_find" | "lin_some" | "lin_every"
            | "lin_flat_map" | "lin_sort"
    )
}

/// A callback parameter of `params` whose argument is a bare reference to a top-level no-capture
/// function with the specialised parameter signature (or a shorter-arity prefix of it). `origin`
/// names the module `body` was written in.
fn find_callback_devirt(
    params: &[TypedParam],
    body: &TypedExpr,
    self_slot: usize,
    origin: Option<&str>,
    args: &[TypedExpr],
    subs: &HashMap<u32, Type>,
    state: &MonoState<'_>,
) -> Option<CallbackDevirt> {
    if expr_size(body) > CALLBACK_BODY_NODE_CAP {
        return None;
    }
    let own_slot = match origin {
        None => Some(self_slot),
        Some(path) => origin_fn_slot(state, path, self_slot),
    };
    match own_slot {
        Some(slot) if self_tail_calls_forward_callbacks(body, slot, params) => {}
        // An unresolvable (ambiguous) self slot is only safe when the body has no tail call to
        // misjudge.
        None if !has_tail_call(body) => {}
        _ => return None,
    }
    params.iter().enumerate().find_map(|(i, p)| {
        if !matches!(p.ty, Type::Function { .. }) || !callback_param_is_called(body, p.slot, origin, state) {
            return None;
        }
        let Some(TypedExpr::LocalGet { slot, .. }) = args.get(i) else { return None };
        let l_ty = state.no_capture_fn_slots.get(slot)?;
        let (Type::Function { params: lp, ret: lr, .. }, Type::Function { params: pp, ret: pr, .. }) =
            (l_ty, subst_type(&p.ty, subs))
        else {
            return None;
        };
        // A callback whose signature differs from the specialised parameter type is bridged by the
        // boxed closure ABI; a direct call would misread the differing representation.
        if lp.len() < pp.len() && !dropped_callback_args_pure(body, p.slot, lp.len()) {
            return None;
        }
        let same = |a: &Type, b: &Type| a.erase_lambda_sets() == b.erase_lambda_sets();
        if !same(lr, &pr) || lp.len() > pp.len() || lp.iter().zip(pp.iter()).any(|(a, b)| !same(a, b)) {
            return None;
        }
        Some(CallbackDevirt { param_index: i, l_slot: *slot, l_arity: lp.len() })
    })
}

/// True when the callback parameter `slot` is plausibly invoked many times: called from inside a
/// nested function (a loop body), handed to an intrinsic combinator or another callback-taking
/// function, or the callee is self-recursive. A single top-level `f(x)` is a cold one-shot call.
fn callback_called_repeatedly(
    body: &TypedExpr,
    slot: usize,
    gslot: usize,
    origin: Option<&str>,
    state: &MonoState<'_>,
) -> bool {
    let own_slot = match origin {
        None => Some(gslot),
        Some(path) => origin_fn_slot(state, path, gslot),
    };
    let origin_module = origin.and_then(|p| state.imports.get(p));
    fn walk(
        e: &TypedExpr,
        slot: usize,
        own: Option<usize>,
        nested: bool,
        origin_module: Option<&TypedModule>,
        state: &MonoState<'_>,
        found: &mut bool,
    ) {
        if *found {
            return;
        }
        if let TypedExpr::Call { func, args, .. } = e {
            if let TypedExpr::LocalGet { slot: f, .. } = func.as_ref() {
                let forwards = args.iter().any(|a| matches!(a, TypedExpr::LocalGet { slot: s, .. } if *s == slot));
                let intrinsic = match origin_module {
                    Some(m) => m.intrinsics.get(f),
                    None => state.local_intrinsics.get(f),
                };
                if Some(*f) == own
                    || (*f == slot && nested)
                    || (forwards && intrinsic.is_some_and(|n| is_callback_intrinsic(n)))
                    || (forwards && intrinsic.is_none() && *f != slot)
                {
                    *found = true;
                    return;
                }
            }
        }
        let is_fn = matches!(e, TypedExpr::Function { .. });
        for_each_child(e, &mut |c| walk(c, slot, own, nested || is_fn, origin_module, state, found));
    }
    let mut found = false;
    walk(body, slot, own_slot, false, origin_module, state, &mut found);
    found
}

/// True when every call through the callback parameter `slot` passes only side-effect-free
/// expressions beyond the first `arity` arguments, so truncating them cannot change behaviour.
fn dropped_callback_args_pure(body: &TypedExpr, slot: usize, arity: usize) -> bool {
    fn pure(e: &TypedExpr) -> bool {
        match e {
            TypedExpr::LocalGet { .. }
            | TypedExpr::IntLit(..)
            | TypedExpr::FloatLit(..)
            | TypedExpr::StringLit(..)
            | TypedExpr::BoolLit(..)
            | TypedExpr::NullLit(..) => true,
            TypedExpr::Coerce { expr, .. } => pure(expr),
            TypedExpr::UnaryOp { operand, .. } => pure(operand),
            TypedExpr::BinaryOp { left, op, right, .. } => {
                !matches!(op, lin_parse::ast::BinOp::Div | lin_parse::ast::BinOp::Mod) && pure(left) && pure(right)
            }
            _ => false,
        }
    }
    fn walk(e: &TypedExpr, slot: usize, arity: usize, ok: &mut bool) {
        if !*ok {
            return;
        }
        if let TypedExpr::Call { func, args, .. } = e {
            if matches!(func.as_ref(), TypedExpr::LocalGet { slot: s, .. } if *s == slot)
                && args.iter().skip(arity).any(|a| !pure(a))
            {
                *ok = false;
                return;
            }
        }
        for_each_child(e, &mut |c| walk(c, slot, arity, ok));
    }
    let mut ok = true;
    walk(body, slot, arity, &mut ok);
    ok
}

/// True when `body` (numbered in `origin`'s slot space, or the current module's when `None`) calls
/// the callback parameter `slot` directly, hands it to an intrinsic combinator, or forwards it to
/// another user function that takes a callback. A parameter only stored or passed to other runtime
/// intrinsics gains nothing from a direct callee.
fn callback_param_is_called(body: &TypedExpr, slot: usize, origin: Option<&str>, state: &MonoState<'_>) -> bool {
    let origin_module = origin.and_then(|p| state.imports.get(p));
    let is_target = |f: usize| -> bool {
        let intrinsic = match origin_module {
            Some(m) => m.intrinsics.get(&f),
            None => state.local_intrinsics.get(&f),
        };
        if let Some(name) = intrinsic {
            return is_callback_intrinsic(name);
        }
        match origin_module {
            Some(m) => module_fn_takes_callback(m, f),
            None => {
                state.generics.contains_key(&f) || state.hof_fns.contains_key(&f) || state.aliases.contains_key(&f)
            }
        }
    };
    fn walk(e: &TypedExpr, slot: usize, is_target: &dyn Fn(usize) -> bool, found: &mut bool) {
        if *found {
            return;
        }
        if let TypedExpr::Call { func, args, .. } = e {
            if let TypedExpr::LocalGet { slot: f, .. } = func.as_ref() {
                let forwards = args.iter().any(|a| matches!(a, TypedExpr::LocalGet { slot: s, .. } if *s == slot));
                if *f == slot || (forwards && is_target(*f)) {
                    *found = true;
                    return;
                }
            }
        }
        for_each_child(e, &mut |c| walk(c, slot, is_target, found));
    }
    let mut found = false;
    walk(body, slot, &is_target, &mut found);
    found
}

/// True when `slot` names a function of `module` (defined or imported) with a function-typed parameter.
fn module_fn_takes_callback(module: &TypedModule, slot: usize) -> bool {
    let takes = |ty: &Type| matches!(ty, Type::Function { params, .. } if params.iter().any(|p| matches!(p, Type::Function { .. })));
    module.statements.iter().any(|stmt| match stmt {
        TypedStmt::Val { slot: s, value, .. } => *s == slot && takes(&value.ty()),
        TypedStmt::Import { bindings, .. } => bindings.iter().any(|b| b.slot == slot && takes(&b.ty)),
        _ => false,
    })
}

/// A devirtualised spec drops the now-dead callback parameter, except for `find`/`some`/`every`/
/// `flatMap`, whose specs the lowerer recognises by name and redirects with the original
/// (array, callback) call-site arguments.
fn spec_drops_callback_param(callee: &str, origin: Option<&str>) -> bool {
    let base = callee.split('$').next().unwrap_or(callee);
    let base = base.rsplit('_').next().unwrap_or(base);
    let redirected = base == "flatMap" || (origin == Some("std/iter") && matches!(base, "find" | "some" | "every"));
    !redirected
}

/// Cap on distinct lifted-lambda specialisations per callee; these have their own allowance so
/// ordinary literal-lambda call sites never consume the type-instantiation budget.
const LAMBDA_SPEC_CAP: usize = 8;

/// Callees larger than this many expression nodes are not cloned per callback.
const CALLBACK_BODY_NODE_CAP: usize = 400;

/// Cap on callback-keyed clones per compiled module.
const CALLBACK_SPEC_TOTAL_CAP: usize = 256;

fn expr_size(expr: &TypedExpr) -> usize {
    let mut n = 1;
    for_each_child(expr, &mut |c| n += expr_size(c));
    n
}

/// Same allowance for specs keyed by a named top-level callback. Once spent, further callbacks reuse
/// the callee's type-only specialisation.
const NAMED_SPEC_CAP: usize = 32;

/// `cb` unchanged when its spec already exists or its allowance has room; `None` otherwise.
fn callback_within_allowance(
    state: &MonoState<'_>,
    gslot: usize,
    subs: &HashMap<u32, Type>,
    cb: Option<CallbackDevirt>,
) -> Option<CallbackDevirt> {
    let cb = cb?;
    if state.specs.contains_key(&instantiation_key(gslot, subs, &Some(cb.clone()))) {
        return Some(cb);
    }
    if state.total_callback_specs >= CALLBACK_SPEC_TOTAL_CAP {
        return None;
    }
    if state.lifted_slots.contains(&cb.l_slot) {
        return Some(cb);
    }
    (state.named_spec_count.get(&gslot).copied().unwrap_or(0) < NAMED_SPEC_CAP).then_some(cb)
}

/// std/iter and std/array combinators whose literal-lambda argument the lowerer splices into an
/// inline loop or fuses; lifting that lambda to a top-level function would hide it from them.
fn lowerer_inlines_literal_callback(name: &str, origin: Option<&str>) -> bool {
    matches!(origin, Some("std/iter") | Some("std/array"))
        && matches!(
            name,
            "map" | "filter" | "reduce" | "for" | "while" | "find" | "some" | "every" | "flatMap" | "sort"
        )
}

/// True when any type appearing in `expr` (including declared types of block bindings) still names
/// a quantified generic type variable.
fn expr_mentions_generic_tv(expr: &TypedExpr) -> bool {
    if mentions_generic_tv(&expr.ty()) {
        return true;
    }
    if let TypedExpr::Function { params, ret_type, .. } = expr {
        if params.iter().any(|p| mentions_generic_tv(&p.ty)) || mentions_generic_tv(ret_type) {
            return true;
        }
    }
    if let TypedExpr::Block { stmts, .. } = expr {
        let declared = stmts.iter().any(|st| match st {
            TypedStmt::Val { ty, .. } | TypedStmt::Var { ty, .. } => mentions_generic_tv(ty),
            _ => false,
        });
        if declared {
            return true;
        }
    }
    let mut found = false;
    for_each_child(expr, &mut |c| {
        if !found {
            found = expr_mentions_generic_tv(c);
        }
    });
    found
}

/// `find_callback_devirt`, extended to a capture-free literal lambda argument: the lambda is lifted
/// to a synthesised top-level function (registered as no-capture) and the argument becomes a bare
/// reference to it. The lambda is restored in place when no devirt results, when the callee is the
/// function whose specialisation is being materialised (a recursive callee would otherwise mint a
/// fresh spec per level), or when the callee's lambda allowance is spent.
fn lift_capture_free_callback(
    gslot: usize,
    params: &[TypedParam],
    body: &TypedExpr,
    origin: Option<&str>,
    args: &mut [TypedExpr],
    subs: &HashMap<u32, Type>,
    state: &mut MonoState<'_>,
) -> Option<CallbackDevirt> {
    if let Some(cb) = find_callback_devirt(params, body, gslot, origin, args, subs, state) {
        return Some(cb);
    }
    if state.current_source == Some(gslot)
        || state.total_callback_specs >= CALLBACK_SPEC_TOTAL_CAP
        || lowerer_inlines_literal_callback(&g_name(state, gslot), origin)
        || state.lambda_spec_count.get(&gslot).copied().unwrap_or(0) >= LAMBDA_SPEC_CAP
    {
        return None;
    }
    for (i, p) in params.iter().enumerate() {
        if !matches!(p.ty, Type::Function { .. }) {
            continue;
        }
        let Some(TypedExpr::Function { captures, params: lp, ret_type, span, .. }) = args.get(i) else { continue };
        let lam_ty = args[i].ty();
        if !captures.is_empty()
            || mentions_generic_tv(&lam_ty)
            || lp.iter().any(|q| q.default.is_some())
            || mentions_generic_tv(ret_type)
        {
            continue;
        }
        if expr_mentions_generic_tv(&args[i])
            || !callback_called_repeatedly(body, p.slot, gslot, origin, state)
        {
            continue;
        }
        let span = *span;
        let slot = state.next_slot;
        state.next_slot += 1;
        let mut lam = std::mem::replace(&mut args[i], TypedExpr::LocalGet { slot, ty: lam_ty.clone(), span });
        state.no_capture_fn_slots.insert(slot, lam_ty.clone());
        match find_callback_devirt(params, body, gslot, origin, args, subs, state) {
            Some(cb) if cb.param_index == i => {
                let lambda_id = match &lam {
                    TypedExpr::Function { lambda_id, .. } => *lambda_id,
                    _ => 0,
                };
                let cache_key = (state.current_origin.clone(), lambda_id, format!("{:?}", lam_ty));
                if lambda_id != 0 {
                    if let Some(&shared) = state.lifted_by_lambda.get(&cache_key) {
                        state.no_capture_fn_slots.remove(&slot);
                        args[i] = TypedExpr::LocalGet { slot: shared, ty: lam_ty, span };
                        return Some(CallbackDevirt { l_slot: shared, ..cb });
                    }
                    state.lifted_by_lambda.insert(cache_key, slot);
                }
                let name = format!("{}__cblam{}", g_name(state, gslot), state.lifted_counter);
                state.lifted_counter += 1;
                if let TypedExpr::Function { name: n, .. } = &mut lam {
                    *n = Some(name.clone());
                }
                state.lifted_slots.insert(slot);
                if let Some(path) = &state.current_origin {
                    state.lifted_origins.insert(slot, path.clone());
                }
                state.lifted_callbacks.push(TypedStmt::Val {
                    slot,
                    name: Some(name),
                    value: lam,
                    ty: lam_ty,
                    annotated: false,
                    span,
                });
                return Some(cb);
            }
            _ => {
                state.no_capture_fn_slots.remove(&slot);
                args[i] = lam;
            }
        }
    }
    None
}

/// Name of the generic function for slot `gslot`.
fn g_name(state: &MonoState<'_>, gslot: usize) -> String {
    state.generics.get(&gslot).unwrap_or_else(|| &state.hof_fns[&gslot]).name.clone()
}

/// The #508 diagnostic for a specialisation whose substituted body failed `mono_verify`: reported at
/// the outermost call in this module that (transitively) instantiated it, naming each
/// specialisation in the chain with its type arguments. For a generic defined in this module the
/// offending expression gets a note of its own (its span is in this file).
fn instantiation_error(state: &MonoState<'_>, key: &SpecKey, local: bool, v: crate::mono_verify::Violation) -> Diagnostic {
    let describe = |info: &SpecInfo| {
        let base = g_name(state, info.generic_slot);
        let mut args: Vec<(u32, String)> = info.subs.iter().map(|(id, t)| (*id, t.to_string())).collect();
        args.sort();
        let args: Vec<String> = args.into_iter().map(|(_, t)| t).collect();
        format!("`{}` with type arguments [{}]", base, args.join(", "))
    };
    // Innermost (the failing specialisation) first while walking up to the module's own call ...
    let mut chain = Vec::new();
    let mut cur = Some(key.clone());
    let mut site = v.span;
    while let Some(k) = cur {
        let Some(info) = state.specs.get(&k) else { break };
        chain.push(describe(info));
        site = info.site;
        cur = info.parent.clone();
    }
    // ... and reported outermost first, in call order: `h` instantiates `g`, which instantiates `f`.
    chain.reverse();
    let message = lin_check::compat::render_type_vars(&v.message);
    let mut d = Diagnostic::error(
        site,
        format!(
            "This call instantiates {} into a body that does not type-check: {}",
            chain.join(", which instantiates "),
            message
        ),
    )
    .with_help(v.help.clone().unwrap_or_else(|| {
        "a generic body must be valid for every type it is called with; add a bound (`Number` for arithmetic) or make the parameter concrete"
            .to_string()
    }));
    // The offending expression, when it is in this file (a generic defined in this module): also
    // for a nested chain, whose root call is elsewhere.
    if local && v.span != site {
        d = d.with_note(v.span, format!("here: {message}"));
    }
    d
}

/// Mint (or look up) a native specialization for `gslot` at `subs`, returning its slot. New specs
/// bump the per-generic budget counter and are pushed onto the worklist for materialization.
fn native_spec_slot(
    state: &mut MonoState<'_>,
    gslot: usize,
    base_name: &str,
    key: SpecKey,
    subs: HashMap<u32, Type>,
    callback_devirt: Option<CallbackDevirt>,
    site: Span,
) -> usize {
    if let Some(info) = state.specs.get(&key) {
        return info.slot;
    }
    let s = state.next_slot;
    state.next_slot += 1;
    // Suffix the symbol name with the devirted callback's slot so two callback-distinct specs of the
    // same type instantiation get distinct names (the type-only `specialization_name` would collide).
    let mut name = match &callback_devirt {
        Some(cb) => format!("{}__cb{}", specialization_name(base_name, &subs), cb.l_slot),
        None => specialization_name(base_name, &subs),
    };
    // OVERLOADED generics share a base name (e.g. std/object's two `entries` overloads, ADR-014)
    // and can be instantiated at the SAME type args (`{ K: V }` → `$UInt8_Float64` for both), so the
    // type-only name would collide and codegen would bind one overload's call to the other's body.
    // Specialization names are the source name plus the type args, so two DIFFERENT generics with
    // the same source name — same-module overloads (ADR-014), or an import (`values as ov`) next to
    // a local `values` — specialized at the same types would mint the same symbol. Disambiguate only
    // on an ACTUAL collision (the name is already taken by another generic's spec), so ordinary
    // symbols stay stable and independent of slot numbering.
    if state.specs.values().any(|info| info.name == name && info.generic_slot != gslot) {
        name = format!("{}__g{}", name, gslot);
    }
    let lambda_keyed = callback_devirt.as_ref().is_some_and(|cb| state.lifted_slots.contains(&cb.l_slot));
    let callback_keyed = callback_devirt.is_some();
    if callback_keyed {
        state.total_callback_specs += 1;
    }
    if let Some(parent) = &state.drain_key {
        state.spec_parent.insert(key.clone(), parent.clone());
    }
    state.specs.insert(
        key.clone(),
        SpecInfo { generic_slot: gslot, slot: s, name, subs, site, parent: state.current_spec.clone(), callback_devirt },
    );
    if lambda_keyed {
        *state.lambda_spec_count.entry(gslot).or_insert(0) += 1;
    } else if callback_keyed {
        *state.named_spec_count.entry(gslot).or_insert(0) += 1;
    } else {
        *state.per_generic_count.entry(gslot).or_insert(0) += 1;
    }
    state.worklist.push(key);
    s
}

/// Intrinsic-combinator wrappers whose callback body the IR lowering can inline (PERFORMANCE.md § Combinator inlining and fusion). Each is
/// `lin_X(params…)` forwarding its parameters 1:1, so a call's existing args are already in the
/// intrinsic's argument order and need no reordering when we repoint the callee.
///
/// `lin_for`/`lin_while` are included so a `.for(body)` / `.while(pred)` call is rewritten to the
/// intrinsic at the call site — exposing the literal lambda to `lower_for`/`lower_while`'s inline
/// loop — INSTEAD of being native-specialized into a `for$Int32`/`while$Int32` wrapper that takes
/// the callback as an opaque closure parameter and dispatches it indirectly per element. (`for`/
/// `while` became generic in commit 9d6d2970, which incidentally routed them onto that slow
/// specialization path; this restores their inline dispatch.)
fn combinator_intrinsic(name: &str) -> bool {
    matches!(name, "lin_map" | "lin_filter" | "lin_reduce" | "lin_for" | "lin_while")
}

/// If `arg` is a bare reference to a direct-callable module function (see
/// `MonoState::direct_callable_fn_slots`) with a known `Function` type, eta-expand it IN PLACE into
/// the capture-less lambda `(p0, p1, …) => f(p0, p1, …)`. This is the rewrite that lets a bare-fn
/// combinator callback (`.map(square)`) take the same inline-intrinsic path as a literal lambda
/// (`.map(x => square(x))`): the resulting `Function` has no captures (its only free name is the
/// module symbol `f`), so `try_inline_combinator_wrapper`'s capture-less-lambda gate accepts it and
/// the call is routed through `lin_map`/… to `lower_*`, which inlines the body with a DIRECT call to
/// `f` — no closure alloc, no per-element indirect dispatch. Returns true if it rewrote `arg`.
///
/// Fresh param slots come from `state.next_slot` (the same allocator used for re-homing), so they
/// cannot collide with any real or re-homed slot. Fails safe (returns false, leaves `arg` untouched)
/// for anything that is not a bare direct-callable fn reference — an opaque `Function` parameter, a
/// stored closure, or a non-function value all keep the existing closure-call specialization path.
///
/// `supplied` gives the type the combinator actually passes for each leading callback parameter
/// (`None` when unknown). A parameter the function declares as an anonymous structural record takes
/// the supplied sealed record type instead, so the inner call is specialised at (or coerces from) the
/// layout that really arrives; typing the lambda parameter with the open declared shape would hand the
/// callee a sealed record where it reads a map.
fn eta_expand_named_arg(arg: &mut TypedExpr, supplied: &[Option<Type>], state: &mut MonoState<'_>) -> bool {
    let (slot, fn_ty, span) = match arg {
        TypedExpr::LocalGet { slot, ty, span } if state.direct_callable_fn_slots.contains(slot) => {
            (*slot, ty.clone(), *span)
        }
        _ => return false,
    };
    let (param_tys, ret) = match &fn_ty {
        Type::Function { params, ret, .. } => (params.clone(), (**ret).clone()),
        _ => return false,
    };
    let mut specialised_params = false;
    let params: Vec<TypedParam> = param_tys
        .iter()
        .enumerate()
        .map(|(i, ty)| {
            let s = state.next_slot;
            state.next_slot += 1;
            let ty = match supplied.get(i) {
                Some(Some(sup)) if anon_layout_needs_spec(ty, sup) => {
                    specialised_params = true;
                    sup.clone()
                }
                _ => ty.clone(),
            };
            TypedParam { slot: s, name: format!("__eta{}", i), ty, default: None }
        })
        .collect();
    let call_args: Vec<TypedExpr> = params
        .iter()
        .map(|p| TypedExpr::LocalGet { slot: p.slot, ty: p.ty.clone(), span })
        .collect();
    let body = TypedExpr::Call {
        func: Box::new(TypedExpr::LocalGet { slot, ty: fn_ty, span }),
        args: call_args,
        result_type: ret.clone(),
        is_tail: false,
        partial: false,
        span,
    };
    *arg = TypedExpr::Function {
        name: None,
        params,
        body: Box::new(body),
        ret_type: ret,
        captures: vec![],
        span,
        // Synthesized eta-expansion wrapper — runs AFTER checking, so it has no checker-assigned
        // lambda identity; `0` => `Top` (lambda-set inference never sees this node).
        lambda_id: 0,
    };
    if specialised_params {
        rewrite_expr(arg, state);
    }
    true
}

/// Point every use of a top-level `val h = f` (`f` an anonymous-record-parameter function) at `f`
/// itself, so a call through `h` specialises at the caller's layout like a call through `f`.
fn resolve_anon_fn_aliases(module: &mut TypedModule, anon_fns: &HashMap<usize, AnonFn>) {
    if anon_fns.is_empty() {
        return;
    }
    let mut targets: HashMap<usize, usize> = HashMap::new();
    for stmt in &module.statements {
        if let TypedStmt::Val { slot, value: TypedExpr::LocalGet { slot: src, ty: Type::Function { .. }, .. }, .. } = stmt {
            let root = targets.get(src).copied().unwrap_or(*src);
            if anon_fns.contains_key(&root) {
                targets.insert(*slot, root);
            }
        }
    }
    if targets.is_empty() {
        return;
    }
    fn walk(e: &mut TypedExpr, targets: &HashMap<usize, usize>) {
        if let TypedExpr::LocalGet { slot, .. } = e {
            if let Some(t) = targets.get(slot) {
                *slot = *t;
            }
        }
        for_each_child_mut(e, &mut |c| walk(c, targets));
    }
    for stmt in module.statements.iter_mut() {
        if matches!(stmt, TypedStmt::Val { slot, value: TypedExpr::LocalGet { .. }, .. } if targets.contains_key(slot)) {
            continue;
        }
        for_each_child_stmt_mut(stmt, &mut |c| walk(c, &targets));
    }
}

/// The parameter types the callee will call its function-typed argument `i` with, as far as the
/// call fixes them (a generic callee's type parameters are bound from its other arguments).
fn expected_callback_params(
    func: &TypedExpr,
    args: &[TypedExpr],
    i: usize,
    result_type: &Type,
    callee_generic_slot: Option<usize>,
    state: &MonoState<'_>,
) -> Vec<Option<Type>> {
    let expected = match callee_generic_slot {
        Some(cg) => {
            let Some(TypedExpr::Function { params, ret_type, .. }) = state.generics.get(&cg).map(|g| &g.func) else {
                return vec![];
            };
            let mut subs: HashMap<u32, Type> = HashMap::new();
            for (p, a) in params.iter().zip(args.iter()) {
                if matches!(a, TypedExpr::LocalGet { ty: Type::Function { .. }, .. }) {
                    continue;
                }
                merge_arg_subs(&p.ty, &a.ty(), &mut subs, &state.bind_env, state.lenient_json);
            }
            seed_subs(ret_type, result_type, &mut subs);
            params.get(i).map(|p| subst_type(&p.ty, &subs))
        }
        None => match func.ty() {
            Type::Function { params, .. } => params.get(i).cloned(),
            _ => None,
        },
    };
    match expected {
        Some(Type::Function { params, .. }) => params.into_iter().map(Some).collect(),
        _ => vec![],
    }
}

/// Try to inline a thin intrinsic-combinator wrapper call (`map`/`filter`/`reduce`) at the call
/// site when its callback argument is a LITERAL lambda — CAPTURING or capture-less. On success,
/// repoints the call's `func` at a (re-homed) intrinsic slot for `lin_map`/`lin_filter`/`lin_reduce`
/// so the call lowers straight through the intrinsic — exposing the literal lambda to `lower_map`/…
/// which inlines its body into the loop (zero per-element box/unbox/closure-call). Returns true if
/// it rewrote the call.
///
/// A bare direct-callable function callback (`.map(square)`) is first eta-expanded to the equivalent
/// capture-less lambda by `eta_expand_named_arg`, so it qualifies for this same inline path.
///
/// GATE-DIVERGENCE FIX: this Layer-1 gate previously rejected a CAPTURING literal lambda, forcing it
/// onto the ~10× slower boxed-callback specialization (`map$T`) even though the lowerer's Layer-2
/// gate (`inlinable_capturing_lambda`) would have inlined it. This gate now ADMITS capturing literal
/// lambdas conservatively (it has no `builder`/`ctx` to prove a capture resolvable) and lets Layer 2
/// be the final arbiter: a resolvable capture inlines; an unresolvable one falls through to the SAME
/// boxed closure-call path `lower_*` always provided — byte-identical to the old behaviour. See the
/// inline comment at the lambda-count loop for the full soundness argument.
///
/// Conditions (all required):
///   - the generic is a thin intrinsic wrapper for a combinator intrinsic (`thin_intrinsic_wrapper`);
///   - exactly one argument is a `TypedExpr::Function` (a literal lambda, capturing or not — a
///     stored/passed `Function` VALUE is NOT a `Function` node and keeps the closure path);
///   - the intrinsic's origin module is known (so its name is resolvable).
/// The wrapper forwards its params 1:1, so the call args map directly to the intrinsic args.
fn try_inline_combinator_wrapper(
    expr: &mut TypedExpr,
    gslot: usize,
    state: &mut MonoState<'_>,
) -> bool {
    let g = &state.generics[&gslot];
    // Resolve the intrinsic this wrapper forwards to. The wrapper's body is type-checked in its
    // ORIGIN module, so classify the intrinsic against that module's intrinsic map.
    let origin_module: Option<&TypedModule> = match &g.origin {
        Some(path) => state.imports.get(path),
        None => None,
    };
    let intrinsic = match origin_module {
        Some(m) => match thin_intrinsic_wrapper(m, &g.func) {
            Some(intr) if combinator_intrinsic(&intr) => intr,
            _ => return false,
        },
        // A locally-defined generic combinator (not the stdlib import case) — not inlined here.
        None => return false,
    };

    let TypedExpr::Call { args, .. } = expr else { return false };
    // A STREAM receiver (arg0) must NOT inline to `lin_map`/… (the eager array loop). Stream
    // combinator dispatch happens at the call site (`lower_call`), redirecting to the lazy
    // `lin_stream_*` backend. Bail so the call stays a Named import call the lowerer intercepts.
    if args.first().map(|a| matches!(a.ty(), Type::Stream(_))).unwrap_or(false) {
        return false;
    }
    // SEALED-RECORD ARRAY RECEIVER (Problem A / Stage 3b): `lin_filter` over a packed sealed-record
    // array (elem_tag 0xFE) PUSHES whole elements through `emit_index_loop`/`push_output` — which
    // read/store them via the boxed `Object[]` machinery (`lin_array_get_tagged`/per-element retain),
    // a misaligned read + garbage push for a packed struct (observed: a filtered `Pt[]` element's
    // fields came back as garbage). Bail `lin_filter` to the type-erased boxed-fallback path, which
    // materializes the array to its boxed view first (§3). `lin_map`/`lin_reduce` PROJECT each element
    // through the callback to a derived (typically scalar) value rather than passing the whole struct
    // to the output, so their inline element-field reads are sound over the packed representation and
    // keep the zero-box win; they are NOT bailed.
    if intrinsic == "lin_filter"
        && args.first().map(|a| mentions_sealed(&a.ty())).unwrap_or(false)
    {
        return false;
    }
    // ETA-EXPAND a bare direct-callable function callback (`.map(square)`) into the equivalent
    // capture-less lambda `(p…) => square(p…)`, so the capture-less-lambda gate below accepts it and
    // the call routes through `lin_map`/… → `lower_*` (inline body + DIRECT call to `square`), the
    // same fast path a literal lambda takes. The combinator wrapper forwards its params 1:1, so the
    // callback is always the LAST argument (`map(arr,f)`/`filter(arr,p)`/`reduce(arr,init,f)`). A
    // no-op for a literal lambda (already a `Function`) or an opaque fn-value (not direct-callable).
    if let Some(last) = args.last_mut() {
        eta_expand_named_arg(last, &[], state);
    }
    // Exactly one literal-lambda argument qualifies — CAPTURING or not (gate-divergence fix). Layer 1
    // here runs in the monomorphizer with no `builder`/`ctx`, so it CANNOT prove a capture resolvable
    // (that needs the enclosing builder's slot/cell/global tables). It therefore admits a capturing
    // literal lambda CONSERVATIVELY and repoints the call onto `lin_map`/… anyway; the LOWERER's
    // `inlinable_capturing_lambda` (Layer 2) is the FINAL arbiter. When Layer 2 proves every capture
    // resolvable it splices the body inline (the zero-box win the existing `for`/`while` inline path
    // already relies on); when a capture is NOT resolvable, `lower_map`/… falls through to its boxed
    // closure-call path (`lower_callback_in_safe_ctx` builds the closure from this same `Function`
    // arg) — byte-identical to the pre-relaxation specialized boxed-callback path. Either way the
    // repointed call is correctly lowered, so admitting capturing lambdas here never miscompiles.
    //
    // A stored/passed `Function` VALUE (the ⊤ callee — not a `TypedExpr::Function` node) still does
    // NOT match this arm and keeps the closure specialization path, exactly as before.
    //
    // Additionally: a BARE fn-typed reference (`xs.map(square)` — a `LocalGet` whose type is a
    // `Function`) is also inlinable. Routing through `lin_map` lets `lower_map`'s path-8-B
    // devirtualization (`bare_fn_call_target`) emit a DIRECT call per element instead of the
    // heap-closure + boxed-ABI indirect dispatch the separate `map$T_U` specialization emits.
    // If the ref turns out to be a runtime closure value (a param/local, not a known fn),
    // `lower_map` simply takes its closure fallback — identical correctness to the specialization,
    // so this relaxation never miscompiles.
    let mut callback_args = 0;
    for a in args.iter() {
        match a {
            TypedExpr::Function { .. } => {
                callback_args += 1;
            }
            TypedExpr::LocalGet { .. } if matches!(a.ty(), Type::Function { .. }) => {
                callback_args += 1;
            }
            _ => {}
        }
    }
    if callback_args != 1 {
        return false;
    }

    // Mint (deduped by name) a fresh importer intrinsic slot for `lin_*` and repoint the callee.
    let key = (String::new(), intrinsic.clone());
    let slot = if let Some(&s) = state.rehome_intrinsic_cache.get(&key) {
        s
    } else {
        let fresh = state.next_slot;
        state.next_slot += 1;
        state.rehome_intrinsic_cache.insert(key, fresh);
        state.rehomed_intrinsics.insert(fresh, intrinsic.clone());
        fresh
    };

    if let TypedExpr::Call { func, .. } = expr {
        if let TypedExpr::LocalGet { slot: fslot, .. } = func.as_mut() {
            *fslot = slot;
        }
    }
    true
}

/// Try to redirect a `sort(arr, cmp)` call to the inline scalar-sort intrinsic (`lin_sort`). On
/// success, repoints the call's `func` at a (re-homed) `lin_sort` intrinsic slot so the call lowers
/// through `lower_sort`, which emits an inline stable merge sort over the flat unboxed buffer with
/// the comparator body spliced in. Returns true if it rewrote the call.
///
/// Conditions (all required — gated TIGHTLY, fails safe to the generic boxed merge-sort path):
///   - the generic is the `std/array` export named `sort`;
///   - exactly two args: `arr` whose static element type is a flat NUMERIC scalar (Int*/UInt*/Float*),
///     and a CAPTURE-LESS literal lambda comparator (`(T, T) => Int32`). A capturing/stored comparator
///     or a non-scalar (object/string/union/AnyVal) array is NOT eligible and keeps the boxed path.
///
/// Soundness note: the buffers `lower_sort` allocates are FLAT scalar arrays (sound for a numeric
/// scalar `T`), and the comparator reads them flat — identical to the element representation the
/// existing `sort$T` specialization already assumes for a scalar `T`. The copy-IN from `arr` uses the
/// representation-agnostic tagged read (sound even for a `[]`+push array mistyped as flat).
fn try_inline_scalar_sort(
    expr: &mut TypedExpr,
    gslot: usize,
    state: &mut MonoState<'_>,
) -> bool {
    let g = &state.generics[&gslot];
    // Must be the std/array `sort` export (origin is an imported stdlib module).
    if g.name != "sort" || g.origin.is_none() {
        return false;
    }
    let TypedExpr::Call { args, .. } = expr else { return false };
    if args.len() != 2 {
        return false;
    }
    // arg0: a statically-known flat NUMERIC scalar array OR sealed-record array element type.
    // Sealed-record elements are stored as struct pointers; `lower_sort` handles both paths.
    let elem_ok = match args[0].ty() {
        Type::Array(t) | Type::Iterator(t) => t.is_flat_scalar() || Type::sealed_fields(&t).is_some(),
        _ => false,
    };
    if !elem_ok {
        return false;
    }
    // arg1: a capture-less literal lambda comparator (a capturing/stored comparator is NOT inlinable
    // here — the merge loop would need its captured environment, which the closure path provides).
    match &args[1] {
        TypedExpr::Function { captures, .. } if captures.is_empty() => {}
        _ => return false,
    }

    // Mint (deduped by name) a fresh importer intrinsic slot for `lin_sort` and repoint the callee.
    let key = (String::new(), "lin_sort".to_string());
    let slot = if let Some(&s) = state.rehome_intrinsic_cache.get(&key) {
        s
    } else {
        let fresh = state.next_slot;
        state.next_slot += 1;
        state.rehome_intrinsic_cache.insert(key, fresh);
        state.rehomed_intrinsics.insert(fresh, "lin_sort".to_string());
        fresh
    };

    if let TypedExpr::Call { func, .. } = expr {
        if let TypedExpr::LocalGet { slot: fslot, .. } = func.as_mut() {
            *fslot = slot;
        }
    }
    true
}

/// Repoint a generic Call at the native specialization slot, giving its `func` LocalGet the
/// concrete specialized function type so lowering resolves the unboxed ABI.
///
/// The specialization returns the CONCRETE return type (e.g. `reduce$Union_Int32` returns a native
/// `i32`). The checker, however, may have left the Call's `result_type` as the boxed/erased generic
/// return (the `U` TypeVar surfaced as `AnyVal` in the surrounding context — e.g. `total = s` where
/// `total: AnyVal`), and the surrounding lowering relies on the result having THAT representation. If
/// the concrete return and the original `result_type` differ in representation (scalar vs boxed
/// ptr), we set the Call's own `result_type` to the concrete type and wrap the whole Call in a
/// `Coerce { from: concrete, to: original }` so the boxed/unboxed handoff to the surrounding context
/// is explicit — mirroring `boxed_fallback_call`'s Coerce, but in the native (unboxed) direction.
/// Without this the closure/global that consumes the result would emit `ret i32`/`store i32` against
/// a `ptr` slot (a hard codegen type mismatch).
fn repoint_call_native(
    expr: &mut TypedExpr,
    params: &[TypedParam],
    ret_type: &Type,
    body: &TypedExpr,
    subs: &HashMap<u32, Type>,
    spec_slot: usize,
    is_partial_app: bool,
) {
    let concrete_params: Vec<Type> = params.iter().map(|p| subst_type(&p.ty, subs)).collect();
    let mut concrete_ret = subst_type(ret_type, subs);
    // ADR-008 (reversed) mixed-family fix: a bare `Number` return whose value comes from arithmetic
    // over two DISTINCT bounded vars (`(a:Number,b:Number)=>a+b`) had `ret_type` recorded as ONE of
    // those vars, so `subst_type` freezes it to the first family. The materialized spec actually
    // returns the WIDENED family (`function_tail_type` over the substituted body — same as the spec
    // function's own re-synced `ret_type`). Re-derive it here so the Call's recorded result type and
    // the spec's signature agree (otherwise the caller reads an `i32` slot the spec fills with a
    // `double`). Fires when the substituted return is numeric, OR (ADR-008 §Json) when it is the
    // AnyVal wildcard: an `AnyVal` argument binds the `Number` var to `u32::MAX`, so `subst_type` makes
    // `concrete_ret = AnyVal` (a `ptr`) while the spec body's arithmetic re-widens to a native scalar.
    // Mirrors the spec function's own ret-type re-sync in `subst_expr`; the `repr_differs` Coerce
    // below then boxes the native result back to the AnyVal the surrounding context expects.
    let ret_is_any_val_wildcard = matches!(concrete_ret, Type::TypeVar(id) if id == u32::MAX);
    // A CONCRETELY declared return (`(x: Number, y: Number): Int32 => x - y`) is the spec's
    // signature as written: its body is widened into it (ADR-019), never the other way round, so
    // the call reports the declared type (#525 review: re-deriving it from the un-widened body
    // gave the call a different integer type than the spec returns, and `print(d(one, five))`
    // printed `4294967292` where `val r = d(one, five)` held `-4`).
    if ret_type.contains_type_var() && (concrete_ret.is_numeric() || ret_is_any_val_wildcard) {
        let mut sb = body.clone();
        subst_expr(&mut sb, subs);
        let body_ty = function_tail_type(&sb);
        if body_ty.is_numeric() {
            concrete_ret = body_ty;
        }
    }
    let required = params.iter().filter(|p| p.default.is_none()).count();
    let fn_ty = Type::Function {
        params: concrete_params,
        ret: Box::new(concrete_ret.clone()),
        required,
        lset: lin_check::types::LambdaSet::Top,
        opaque: false,
    };
    let TypedExpr::Call { func, result_type, .. } = expr else { return };
    if let TypedExpr::LocalGet { slot: fslot, ty, .. } = func.as_mut() {
        *fslot = spec_slot;
        *ty = fn_ty;
    }
    // For partial application (`f(x,)`), the Call's result_type is the checker-produced partial
    // application closure type (a Function type awaiting the remaining arguments). Do NOT overwrite
    // it with the callee's concrete return type — codegen's partial_app closure checks result_type
    // and only builds the closure wrapper when it is a Function type. Also skip the Coerce: the
    // surrounding context consumes the closure value, not the underlying return type.
    if is_partial_app {
        return;
    }
    let original_result = result_type.clone();
    // The native spec produces `concrete_ret`. Make the Call node report that.
    *result_type = concrete_ret.clone();
    // If the surrounding context expected a different representation (the checker's erased result),
    // re-coerce the native result back to it.
    if repr_differs(&concrete_ret, &original_result) {
        let span = expr.span();
        let inner = std::mem::replace(expr, TypedExpr::NullLit(span));
        *expr = TypedExpr::Coerce {
            expr: Box::new(inner),
            from: concrete_ret,
            to: original_result,
            span,
        };
    }
}

/// True when two types differ in runtime representation such that a value of one must be
/// boxed/unboxed to be used as the other: one is a union/AnyVal (boxed `TaggedVal*` / `u32::MAX`
/// wildcard or a `Union`), the other a concrete non-union type. (Mirrors `lin-ir`'s
/// `type_repr_differs`; kept local to avoid a cross-module dependency.)
fn repr_differs(a: &Type, b: &Type) -> bool {
    fn is_boxed(t: &Type) -> bool {
        matches!(t, Type::Union(_)) || matches!(t, Type::TypeVar(id) if *id == u32::MAX)
    }
    is_boxed(a) != is_boxed(b)
}

/// Rewrite `expr` (a generic Call) into a boxed/type-erased call to the kept generic original.
///
/// The call's `func` is repointed at the generic original's slot with the *generic* (TypeVar)
/// signature, so lowering boxes each concrete argument into the uniform boxed-ptr ABI the original
/// (with TypeVar params) expects, and the Direct call returns a boxed ptr. The whole call is then
/// wrapped in a `Coerce { from: <generic ret TypeVar>, to: <concrete result> }` so the boxed
/// result is unboxed back to the type the surrounding context expects. Correct, just not unboxed.
fn boxed_fallback_call(
    expr: &mut TypedExpr,
    gslot: usize,
    params: &[TypedParam],
    ret_type: &Type,
    _state: &mut MonoState<'_>,
    is_partial_app: bool,
) {
    let TypedExpr::Call { func, result_type, .. } = expr else { return };
    let concrete_result = result_type.clone();
    let required = params.iter().filter(|p| p.default.is_none()).count();
    // Give the func LocalGet the generic original's slot + generic signature so lowering uses the
    // boxed (TypeVar ⇒ ptr) ABI and boxes the args.
    let generic_fn_ty = Type::Function {
        params: params.iter().map(|p| p.ty.clone()).collect(),
        ret: Box::new(ret_type.clone()),
        required,
        lset: lin_check::types::LambdaSet::Top,
        opaque: false,
    };
    if let TypedExpr::LocalGet { slot: fslot, ty, .. } = func.as_mut() {
        *fslot = gslot;
        *ty = generic_fn_ty;
    }
    // For partial application (`f(x,)`), preserve the checker's partial-application result type
    // (a Function type awaiting the remaining arguments). Do not rewrite result_type or wrap in
    // Coerce — codegen's partial_app closure checks result_type and builds the wrapper when it is
    // a Function type.
    if is_partial_app {
        return;
    }
    // The Direct call now yields the generic return type (a boxed ptr for a TypeVar). Make the
    // Call's own result_type match that so lowering reads a ptr, then unbox via Coerce.
    *result_type = ret_type.clone();
    let span = expr.span();
    let inner = std::mem::replace(expr, TypedExpr::NullLit(span));
    *expr = TypedExpr::Coerce {
        expr: Box::new(inner),
        from: ret_type.clone(),
        to: concrete_result,
        span,
    };
}

/// True if any of the generic function's type parameters (the quantified ids appearing in its
/// params/ret) is left unconstrained or unresolved by `subs` (no binding, or a binding that still
/// mentions a generic TypeVar). Such an instantiation cannot be made concrete.
fn mentions_unconstrained(
    subs: &HashMap<u32, Type>,
    params: &[TypedParam],
    ret_type: &Type,
) -> bool {
    let mut ids = std::collections::HashSet::new();
    for p in params {
        collect_quantified_ids(&p.ty, &mut ids);
    }
    collect_quantified_ids(ret_type, &mut ids);
    ids.iter().any(|id| match subs.get(id) {
        None => true,
        Some(t) => mentions_generic_tv(t),
    })
}

/// Collect the quantified generic TypeVar ids (≥ base, excluding the AnyVal wildcard) that appear in
/// the RETURN position of any function-typed parameter — i.e. the `U` in an `f: (T) => U` param.
/// Such an id is determined by the body of the LAMBDA passed for that param, so an `AnyVal`-bodied
/// lambda can legitimately leave it self-bound (see the call site for why).
fn function_param_return_tv_ids(params: &[TypedParam]) -> std::collections::HashSet<u32> {
    let mut out = std::collections::HashSet::new();
    for p in params {
        if let Type::Function { ret, .. } = &p.ty {
            collect_quantified_ids(ret, &mut out);
        }
    }
    out
}

/// Quantified generic ids that are PHANTOM return parameters: they appear EXCLUSIVELY nested inside
/// the return type (inside a union member / object field / container element) and NEVER as a bare
/// top-level return position NOR anywhere in a parameter type. Such an id is determined by nothing
/// at a call — no argument carries it, and the constructed value does not inhabit the arm it lives
/// in — so it can be soundly erased to the `$AnyVal` wildcard rather than producing a spurious
/// "cannot infer" error (e.g. the `E` of `ok = <T,E>(v: T): Result<T,E>`).
///
/// The exclusions are what keep the genuinely-uninferrable case erroring: `mk = <T>(): T => 0` has
/// `T` as the BARE top-level return (caught by `ret_bare_top`), and `<T>(x: Int32): Int32 => …` with
/// an unused `T` never reaches here because `T` would not be nested in the return at all.
fn phantom_return_param_ids(
    params: &[TypedParam],
    ret_type: &Type,
) -> std::collections::HashSet<u32> {
    // Ids that appear ANYWHERE in a parameter type are determined by (or constrained against) an
    // argument — never phantom.
    let mut param_ids = std::collections::HashSet::new();
    for p in params {
        collect_quantified_ids(&p.ty, &mut param_ids);
    }
    // A bare top-level return TypeVar (the `T` of `(): T`) directly determines the result's runtime
    // representation, so it is NOT a phantom — keep it erroring when unconstrained.
    let mut ret_bare_top = std::collections::HashSet::new();
    if let Type::TypeVar(id) = ret_type {
        if *id >= GENERIC_TV_BASE && *id != u32::MAX {
            ret_bare_top.insert(*id);
        }
    }
    // Ids appearing nested anywhere in the return type.
    let mut ret_ids = std::collections::HashSet::new();
    collect_quantified_ids(ret_type, &mut ret_ids);

    ret_ids
        .into_iter()
        .filter(|id| !param_ids.contains(id) && !ret_bare_top.contains(id))
        .collect()
}

/// Collect every quantified generic TypeVar id (≥ base, excluding the AnyVal wildcard) in `ty`.
fn collect_quantified_ids(ty: &Type, out: &mut std::collections::HashSet<u32>) {
    match ty {
        Type::TypeVar(id) if *id >= GENERIC_TV_BASE && *id != u32::MAX => {
            out.insert(*id);
        }
        Type::Array(t) | Type::Iterator(t) | Type::Shared(t) | Type::Stream(t) | Type::Promise(t) => collect_quantified_ids(t, out),
        Type::FixedArray(ts) | Type::Union(ts) | Type::Opaque(_, ts) => {
            ts.iter().for_each(|t| collect_quantified_ids(t, out))
        }
        Type::Object { fields, .. } => fields.values().for_each(|t| collect_quantified_ids(t, out)),
        Type::Function { params, ret, .. } => {
            params.iter().for_each(|t| collect_quantified_ids(t, out));
            collect_quantified_ids(ret, out);
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Type substitution over a TypedExpr tree (used to build specialized bodies)
// ---------------------------------------------------------------------------

/// Substitute the quantified TypeVars in a `match`-arm pattern (`is T` / `has T`). Only the
/// type-bearing variants matter: `TypeCheck`/`TypeCheckDeep` carry the `is`-target type, which is
/// the one that was being dropped. The nested patterns (Object/Array/Binding) also carry types and
/// are recursed for completeness — a generic destructuring `match` arm would otherwise keep a stale
/// TypeVar on its bound slots.
fn subst_match_pattern(pat: &mut TypedMatchPattern, subs: &HashMap<u32, Type>) {
    match pat {
        TypedMatchPattern::Is(p) | TypedMatchPattern::Has(p) => subst_pattern(p, subs),
        TypedMatchPattern::Else => {}
    }
}

fn subst_pattern(pat: &mut TypedPattern, subs: &HashMap<u32, Type>) {
    match pat {
        TypedPattern::TypeCheck(ty, _) => *ty = subst_type(ty, subs),
        TypedPattern::TypeCheckDeep(ty, named_defs, _) => {
            *ty = subst_type(ty, subs);
            for (_, t) in named_defs.iter_mut() {
                *t = subst_type(t, subs);
            }
        }
        TypedPattern::Literal(e) => subst_expr(e, subs),
        TypedPattern::Object { fields, .. } => {
            for f in fields.iter_mut() {
                f.ty = subst_type(&f.ty, subs);
                if let Some(vp) = f.value_pattern.as_mut() {
                    subst_expr(vp, subs);
                }
                if let Some(tt) = f.type_test.as_mut() {
                    subst_pattern(tt, subs);
                }
            }
        }
        TypedPattern::Array { elements, rest_ty, .. } => {
            *rest_ty = subst_type(rest_ty, subs);
            for e in elements.iter_mut() {
                subst_pattern(e, subs);
            }
        }
        TypedPattern::Binding(_, ty, _) => *ty = subst_type(ty, subs),
        TypedPattern::Wildcard(_) => {}
    }
}

/// ADR-019: re-widen `v` against the (concrete) declared `target`: an integer target recomputes
/// integer arithmetic in it; a record/array literal is descended so each field/element is widened
/// against its declared field/element type.
fn widen_value_to_type(v: &mut TypedExpr, target: &Type) {
    if target.is_integer() {
        if v.ty().is_integer() {
            let span = v.span();
            let taken = std::mem::replace(v, TypedExpr::NullLit(span));
            *v = lin_check::Checker::widen_arith_to(taken, target);
        }
        return;
    }
    match (v, target) {
        (TypedExpr::MakeObject { fields, .. }, Type::Object { fields: tf, .. }) => {
            for (name, fv) in fields.iter_mut() {
                if let Some(t) = tf.get(name) { widen_value_to_type(fv, t); }
            }
        }
        (TypedExpr::MakeArray { elements, .. }, Type::Array(te)) => {
            for ev in elements.iter_mut() { widen_value_to_type(ev, te); }
        }
        _ => {}
    }
}

fn subst_expr(expr: &mut TypedExpr, subs: &HashMap<u32, Type>) {
    let mut view: Option<(Type, Type)> = None;
    if let TypedExpr::Index { object, key, result_type, .. } = &*expr {
        if let TypedExpr::StringLit(k, ..) = key.as_ref() {
            let oty = object.ty();
            let hidden = match &oty {
                Type::TypeVar(id) => lin_check::compat::record_bound(*id).is_some(),
                Type::Union(ms) => ms.iter().any(|m| lin_check::compat::record_bound_of(m).is_some()),
                _ => false,
            };
            if hidden {
                if let Some(n) = natural_field_type(&subst_type(&oty, subs), k) {
                    if n != *result_type {
                        view = Some((n, result_type.clone()));
                    }
                }
            }
        }
    }
    subst_expr_inner(expr, subs);
    if let Some((natural, declared)) = view {
        if let TypedExpr::Index { result_type, .. } = expr { *result_type = natural.clone(); }
        let span = expr.span();
        let inner = std::mem::replace(expr, TypedExpr::NullLit(span));
        *expr = TypedExpr::Coerce { expr: Box::new(inner), from: natural, to: declared, span };
    }
}

/// The type field `k` has on a value of type `t` (every member of a union must have it).
fn natural_field_type(t: &Type, k: &str) -> Option<Type> {
    match t {
        Type::Object { fields, .. } => fields.get(k).cloned(),
        Type::Named(n) => Type::named_record_fields(n).and_then(|f| f.get(k).cloned()),
        Type::Union(ms) => {
            let mut out: Vec<Type> = Vec::new();
            for m in ms {
                let f = natural_field_type(m, k)?;
                if !out.contains(&f) {
                    out.push(f);
                }
            }
            Some(if out.len() == 1 { out.pop().unwrap() } else { Type::Union(out) })
        }
        _ => None,
    }
}

fn subst_expr_inner(expr: &mut TypedExpr, subs: &HashMap<u32, Type>) {
    // An integer literal typed as a `Number` parameter instantiated at `Float64` is the float literal;
    // at `Float32` it stays an `Int32` literal, which the arithmetic widens as the concrete program's does.
    if let TypedExpr::IntLit(v, ty @ Type::TypeVar(_), span) = &*expr {
        let inst = subst_type(ty, subs);
        if inst == Type::Float64 {
            *expr = TypedExpr::FloatLit(*v as f64, inst, *span);
            return;
        }
    }
    // A Function whose WRITTEN/expected return was a concrete type (not a generic var) keeps that
    // return after substitution; its body is then re-widened to it below (ADR-019). A generic-var
    // return is instead re-synced from the body by the `Number` fix further down.
    let ret_was_generic = matches!(
        expr,
        TypedExpr::Function { ret_type: Type::TypeVar(_), .. }
    ) || matches!(expr, TypedExpr::Function { ret_type: Type::Union(ms), .. } if ms.iter().all(|m| matches!(m, Type::TypeVar(_))));
    let set_was_generic = matches!(expr, TypedExpr::LocalSet { ty: Type::TypeVar(_), .. });
    let array_of_type_var = matches!(expr, TypedExpr::MakeArray { ty: Type::Array(e), .. } if e.contains_type_var());
    match expr {
        TypedExpr::IntLit(v, ty, _) => {
            let was_var = matches!(ty, Type::TypeVar(_));
            *ty = subst_type(ty, subs);
            // A literal typed as a `Number` parameter adopts an instantiated integer type that holds
            // it; any other instantiation keeps the default literal type.
            if was_var && !lin_check::integer_range(ty).is_some_and(|(lo, hi)| (*v as i128) >= lo && (*v as i128) <= hi) {
                *ty = if i32::try_from(*v).is_ok() { Type::Int32 } else { Type::Int64 };
            }
        }
        TypedExpr::FloatLit(_, ty, _) | TypedExpr::StringLit(_, ty, _) => *ty = subst_type(ty, subs),
        TypedExpr::BoolLit(..) | TypedExpr::NullLit(..) => {}
        TypedExpr::LocalGet { ty, .. } | TypedExpr::LocalSet { ty, .. } => {
            *ty = subst_type(ty, subs);
        }
        TypedExpr::BinaryOp { result_type, .. } | TypedExpr::UnaryOp { result_type, .. } => {
            *result_type = subst_type(result_type, subs);
        }
        TypedExpr::Coerce { from, to, .. } => {
            *from = subst_type(from, subs);
            *to = subst_type(to, subs);
        }
        TypedExpr::Call { result_type, .. } => *result_type = subst_type(result_type, subs),
        TypedExpr::If { result_type, .. } => *result_type = subst_type(result_type, subs),
        TypedExpr::FromJson { target, result_type, .. } => {
            *target = subst_type(target, subs);
            *result_type = subst_type(result_type, subs);
        }
        TypedExpr::Match { result_type, arms, .. } => {
            *result_type = subst_type(result_type, subs);
            // The arm PATTERNS carry their own target types (e.g. `is T` → `TypeCheck(TypeVar(T))`).
            // `for_each_child_mut` only descends into arm guards/bodies, never the pattern type — so
            // without this an `is T` test inside a generic body keeps its TypeVar after specialization
            // and codegen's `type_tag_const` maps it to the 0xFF sentinel → the arm is silently dead.
            for arm in arms.iter_mut() {
                subst_match_pattern(&mut arm.pattern, subs);
            }
        }
        TypedExpr::Block { ty, .. } => *ty = subst_type(ty, subs),
        TypedExpr::Function { params, ret_type, captures, .. } => {
            for p in params.iter_mut() {
                p.ty = subst_type(&p.ty, subs);
                if let Some(d) = p.default.as_mut() { subst_expr(d, subs); }
            }
            *ret_type = subst_type(ret_type, subs);
            for c in captures.iter_mut() { c.ty = subst_type(&c.ty, subs); }
        }
        TypedExpr::MakeObject { ty, .. } => {
            *ty = subst_type(ty, subs);
        }
        TypedExpr::MakeArray { ty, .. } => {
            *ty = subst_type(ty, subs);
        }
        TypedExpr::Index { result_type, .. } | TypedExpr::FieldGet { result_type, .. } => {
            *result_type = subst_type(result_type, subs);
        }
        TypedExpr::IndexSet { obj_ty, .. } => *obj_ty = subst_type(obj_ty, subs),
        TypedExpr::Is { pattern, .. } | TypedExpr::Has { pattern, .. } => {
            // `if v is T then …` (the standalone form). Same reason as the `Match` arms above:
            // the pattern's target type must be specialized or the `is T` tag check stays a dead
            // 0xFF comparison.
            subst_pattern(pattern, subs);
        }
        TypedExpr::Return { .. } => {}
        TypedExpr::StringInterp { .. } => {}
    }
    // Substitute the type fields carried on STATEMENTS inside a block. `for_each_child_mut` only
    // descends into a statement's value EXPRESSION, never its declared-type field — so without this
    // a `var acc: U = …` inside a generic body keeps its `ty: TypeVar(U)` after substitution. That
    // would make the lowered cell a boxed union while the (substituted) closure that captures it
    // reads it as the concrete type → a representation mismatch and a misaligned-pointer crash.
    // ADR-019: remember which annotated bindings had a CONCRETE (non-generic-var) written type, so
    // their value can be re-widened to it once the value's operand types are concrete (below).
    // Compound targets (record/array literals, indexed stores): snapshot the pre-substitution type so
    // only slots whose written type was concrete are re-widened.
    let pre_ty: Option<Type> = match &*expr {
        TypedExpr::MakeObject { ty, .. } | TypedExpr::MakeArray { ty, .. } => Some(ty.clone()),
        TypedExpr::IndexSet { obj_ty, .. } => Some(obj_ty.clone()),
        _ => None,
    };
    if let TypedExpr::Block { stmts, .. } = expr {
        for s in stmts.iter_mut() {
            subst_stmt_types(s, subs);
        }
    }
    // Recurse into children to substitute nested types.
    for_each_child_mut(expr, &mut |c| subst_expr(c, subs));

    // ADR-019: record/array literal entries and indexed stores checked against a concrete integer
    // slot type (`val r: { "d": Int64 } = { "d": x - y }`, `arr[i] = x - y` with `arr: Int64[]`).
    if let Some(pre) = &pre_ty {
        fn widen_into(v: &mut TypedExpr, target: &Type) {
            if target.is_integer() && v.ty().is_integer() {
                let span = v.span();
                let taken = std::mem::replace(v, TypedExpr::NullLit(span));
                *v = lin_check::Checker::widen_arith_to(taken, target);
            }
        }
        match expr {
            TypedExpr::MakeObject { fields, computed_fields, ty, .. } => match (pre, &*ty) {
                (Type::Object { fields: pf, .. }, Type::Object { fields: tf, .. }) => {
                    for (name, v) in fields.iter_mut() {
                        if let (Some(p), Some(t)) = (pf.get(name), tf.get(name)) {
                            if !p.contains_type_var() { widen_into(v, t); }
                        }
                    }
                }
                (Type::Map { value: pv, .. }, Type::Map { value: tv, .. }) if !pv.contains_type_var() => {
                    for (_, v) in fields.iter_mut() { widen_into(v, tv); }
                    for (_, v) in computed_fields.iter_mut() { widen_into(v, tv); }
                }
                _ => {}
            },
            TypedExpr::MakeArray { elements, ty, .. } => {
                if let (Type::Array(pe), Type::Array(te)) = (pre, &*ty) {
                    if !pe.contains_type_var() {
                        for v in elements.iter_mut() { widen_into(v, te); }
                    }
                    // `[x, 0]` with `x: Number` instantiated at a float: the concrete array unifies
                    // `Float64` with the integer literal to `Float64[]`, where the generic body
                    // typed the elements `T | Int32`.
                    if array_of_type_var && !te.is_numeric() {
                        let float = elements.iter().map(|e| e.ty()).find(|t| t.is_float());
                        let only_literals_else = elements.iter().all(|e| e.ty().is_float() && Some(e.ty()) == float || matches!(e, TypedExpr::IntLit(..)));
                        if let (Some(elem), true) = (float, only_literals_else) {
                            *ty = Type::Array(Box::new(elem.clone()));
                            for v in elements.iter_mut() {
                                if let TypedExpr::IntLit(n, _, sp) = v {
                                    *v = TypedExpr::FloatLit(*n as f64, elem.clone(), *sp);
                                }
                            }
                        }
                    }
                }
            }
            TypedExpr::IndexSet { value, obj_ty, .. } => match (pre, &*obj_ty) {
                (Type::Array(pe), Type::Array(te)) if !pe.contains_type_var() => widen_into(value, te),
                (Type::Map { value: pv, .. }, Type::Map { value: tv, .. }) if !pv.contains_type_var() => widen_into(value, tv),
                _ => {}
            },
            _ => {}
        }
    }

    // ADR-019: reassignment of a var whose written type was concrete (`e = x - y`, `e: Int64`).
    if let TypedExpr::LocalSet { value, ty, .. } = expr {
        if !set_was_generic && ty.is_integer() && value.ty().is_integer() {
            let span = value.span();
            let taken = std::mem::replace(&mut **value, TypedExpr::NullLit(span));
            **value = lin_check::Checker::widen_arith_to(taken, ty);
        }
    }

    // ADR-019 for annotated `val`/`var` in generic bodies: `val d: Int64 = x - y` with `x, y: Number`
    // had a TypeVar-typed value at check time so it could not be widened. Now the operands are
    // concrete; re-apply the rewrite. Unannotated bindings are skipped (their type is re-synced from
    // the body); std/number cast args stay narrow (they are Calls, whose args are pinned).
    if let TypedExpr::Block { stmts, .. } = expr {
        for s in stmts.iter_mut() {
            if let TypedStmt::Val { ty, value, annotated: true, .. }
                | TypedStmt::Var { ty, value, annotated: true, .. } = s
            {
                widen_value_to_type(value, ty);
            }
        }
    }

    // ADR-008 (reversed) mixed-family fix: a `Number` arithmetic op's result type was recorded by
    // the checker as ONE of its bounded operand vars (e.g. `a + b` with `a: TypeVar(9001)`,
    // `b: TypeVar(9002)` stored `result_type = TypeVar(9001)`). Plain `subst_type` then freezes it
    // to the FIRST family (Int32) — but when the two vars bind to DIFFERENT families (`add(10,2.5)`
    // ⇒ {9001→Int32, 9002→Float64}) the value actually WIDENS to Float64, so the slot type must be
    // re-derived from the now-concrete operands via `widen_numeric` (exactly what a concrete
    // `(a:Int32,b:Float64)` param pair produces). Without this the result slot is `Int32` while
    // codegen emits a `double` → `lin_box_int32(double)` / `ret double` ABI mismatch (the historical
    // crash). Re-widen AFTER children are substituted so operand `.ty()` is concrete. Only touches
    // arithmetic ops with two concrete numeric operands; comparisons (Bool) and boxed/union operands
    // are left as substituted.
    if let TypedExpr::BinaryOp { op, left, right, result_type, .. } = expr {
        use lin_parse::ast::BinOp;
        if matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod) {
            let lt = left.ty();
            let rt = right.ty();
            if lt.is_numeric() && rt.is_numeric() {
                if let Some(widened) = lin_check::widen::widen_numeric(&lt, &rt) {
                    *result_type = widened;
                }
            } else if lt.is_numeric() && rt.is_any_val() {
                // ADR-008 (reversed) §AnyVal: a `Number` operand bound to the AnyVal wildcard. The IR
                // (`lower_expr` BinaryOp) unboxes the wildcard side to the CONCRETE operand's family
                // and emits a native scalar op — so the result is that concrete numeric family, not
                // the boxed `result_type` the checker recorded (the bounded var → AnyVal). Mirror that
                // here so the slot type matches the value codegen produces (else `ret i32` vs a
                // declared `ptr`/boxed slot — the `triple$AnyVal` mismatch).
                *result_type = lt;
            } else if rt.is_numeric() && lt.is_any_val() {
                *result_type = rt;
            }
        }
    }

    // ADR-019 (contextual integer widening) for GENERIC bodies: at check time an argument like
    // `x - y` with `x, y: T` had a `TypeVar` type, so it could not be widened to an integer param
    // (`takesInt64(x - y)`). Now that the operand types are concrete, apply the same rewrite, with
    // the same exception as the checker: arguments of std/number casts (pinned by the checker with an
    // identity `Coerce`) are left alone.
    if let TypedExpr::Call { func, args, result_type, .. } = expr {
        if let Type::Function { params, .. } = func.ty() {
            let _ = &result_type;
            for (a, p) in args.iter_mut().zip(params.iter()) {
                // An identity `Coerce` (from == to) was pinned by the checker on an argument of a
                // std/number cast, which must keep the argument's own (narrow) semantics.
                let pinned = matches!(a, TypedExpr::Coerce { from, to, .. } if from == to);
                if p.is_integer() && !pinned && a.ty().is_integer() {
                    let span = a.span();
                    let taken = std::mem::replace(a, TypedExpr::NullLit(span));
                    *a = lin_check::Checker::widen_arith_to(taken, p);
                }
            }
        }
    }

    // Same mixed-family fix, one level up: a function whose declared return is a `Number` var
    // (e.g. `(a:Number,b:Number)=>a+b`, `ret_type = TypeVar(9001)`) had `ret_type` frozen to the
    // first family by `subst_type`. After the body is substituted (and its tail arithmetic
    // re-widened above), the function's actual return is the body's tail type — re-sync `ret_type`
    // to it so the emitted function signature matches the value the body returns (no `ret double`
    // vs declared-`i32` mismatch). Fires when `subst_type` left the return either numeric (the
    // mixed-family case) OR as the AnyVal wildcard (the ADR-008 §Json case below) AND the re-derived
    // body type is numeric — a structural or already-concrete-non-wildcard return is left exactly as
    // `subst_type` produced it.
    //
    // ADR-008 (reversed) §Json: an `AnyVal` argument binds the `Number` param's bounded var to the AnyVal
    // wildcard (`u32::MAX`), so `subst_type` makes the spec's `ret_type = AnyVal` (a `ptr`). But the
    // body's arithmetic over the (Int32-unboxed) operand re-widens to a NATIVE scalar (e.g. `x*3` ⇒
    // `i32`) — so the function returns `i32` against a declared `ptr` (the `triple$AnyVal` mismatch).
    // Re-syncing `ret_type` to the concrete body tail makes the signature honest; the call site's
    // `repoint_call_native` then sees the differing representation and re-coerces (boxes) the scalar
    // back to the AnyVal the surrounding context expects.
    if let TypedExpr::Function { ret_type, body, .. } = expr {
        if !ret_was_generic && ret_type.is_integer() && body.ty().is_integer() {
            let span = body.span();
            let taken = std::mem::replace(&mut **body, TypedExpr::NullLit(span));
            **body = lin_check::Checker::widen_arith_to(taken, ret_type);
        }
        if !ret_was_generic && ret_type.is_integer() {
            let ret = ret_type.clone();
            for_each_return_mut(body, &mut |v| {
                let span = v.span();
                let taken = std::mem::replace(v, TypedExpr::NullLit(span));
                *v = lin_check::Checker::widen_arith_to(taken, &ret);
            });
        }
    }
    // The same for a function returning a closure whose own return widened (`() => h(n) + 1` at `Float32`).
    if let TypedExpr::Function { ret_type, body, .. } = expr {
        if let Type::Function { ret: r1, .. } = ret_type {
            if r1.is_numeric() {
                let tail = function_tail_type(body);
                if matches!(&tail, Type::Function { ret: r2, .. } if r2.is_numeric() && r2 != r1) {
                    *ret_type = tail;
                }
            }
        }
    }
    if let TypedExpr::Function { ret_type, body, .. } = expr {
        let ret_is_any_val_wildcard = matches!(ret_type, Type::TypeVar(id) if *id == u32::MAX);
        // Only a return that was a type variable is re-synced: a concrete declared numeric return
        // (`(x: Number): Float64 => x`) stays as written and the body converts into it (lowering's
        // return coercion); re-syncing made `g(b)` at `Int32` return an `Int32` (#525 review).
        if ret_was_generic && (ret_type.is_numeric() || ret_is_any_val_wildcard) {
            let body_ty = function_tail_type(body);
            if body_ty.is_numeric() && body_ty != *ret_type {
                *ret_type = body_ty;
            }
        }
    }
}

pub(crate) use lin_check::typed_ir::for_each_return_mut;

/// The type a function body ultimately evaluates to: the trailing expression of a Block (skipping
/// statements), peeking through a transparent Coerce, otherwise the expression's own type. Used to
/// re-sync a `Number` function's return type to its (re-widened) body after substitution.
///
/// A Coerce normally reports its `to` type. But a `from == to` Coerce is a REPRESENTATION NO-OP that
/// codegen elides — passing the inner value through unchanged. After substitution this arises for a
/// `Number` body whose value flows through a `Coerce { from: numvar, to: numvar }` that both
/// substituted to the SAME type (e.g. the AnyVal wildcard, ADR-008 §Json): codegen returns the inner
/// (re-widened) scalar, so the tail type must be the INNER expression's type, not the elided `to`.
fn function_tail_type(body: &TypedExpr) -> Type {
    match body {
        TypedExpr::Block { expr, .. } => function_tail_type(expr),
        TypedExpr::Coerce { expr, from, to, .. } if from == to => function_tail_type(expr),
        TypedExpr::Coerce { to, .. } => to.clone(),
        other => other.ty(),
    }
}

/// Substitute generic TypeVars in the declared-type fields of a statement (the value expression's
/// own types are handled by `subst_expr` recursing into it via `for_each_child_mut`).
fn subst_stmt_types(stmt: &mut TypedStmt, subs: &HashMap<u32, Type>) {
    match stmt {
        TypedStmt::Val { ty, .. } | TypedStmt::Var { ty, .. } => {
            *ty = subst_type(ty, subs);
        }
        TypedStmt::Destructure { obj_ty, fields, .. } => {
            *obj_ty = subst_type(obj_ty, subs);
            for (_, _, fty) in fields.iter_mut() {
                *fty = subst_type(fty, subs);
            }
        }
        TypedStmt::ArrayDestructure { elem_ty, elements, rest, .. } => {
            *elem_ty = subst_type(elem_ty, subs);
            for (_, _, ety) in elements.iter_mut() {
                *ety = subst_type(ety, subs);
            }
            if let Some((_, rty)) = rest {
                *rty = subst_type(rty, subs);
            }
        }
        TypedStmt::Expr(_) | TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => {}
    }
}

// ---------------------------------------------------------------------------
// Generic child traversal
// ---------------------------------------------------------------------------

pub(crate) fn for_each_child(expr: &TypedExpr, f: &mut dyn FnMut(&TypedExpr)) {
    match expr {
        TypedExpr::BinaryOp { left, right, .. } => { f(left); f(right); }
        TypedExpr::UnaryOp { operand, .. } => f(operand),
        TypedExpr::Coerce { expr, .. } => f(expr),
        TypedExpr::LocalSet { value, .. } => f(value),
        TypedExpr::Call { func, args, .. } => { f(func); for a in args { f(a); } }
        TypedExpr::If { cond, then_br, else_br, .. } => { f(cond); f(then_br); f(else_br); }
        TypedExpr::FromJson { value, .. } => f(value),
        TypedExpr::Match { scrutinee, arms, .. } => {
            f(scrutinee);
            for arm in arms {
                if let Some(g) = &arm.guard { f(g); }
                f(&arm.body);
            }
        }
        TypedExpr::Block { stmts, expr, .. } => {
            for s in stmts { for_each_child_stmt(s, f); }
            f(expr);
        }
        TypedExpr::Function { body, .. } => f(body),
        TypedExpr::MakeObject { fields, spreads, computed_fields, .. } => {
            for (_, v) in fields { f(v); }
            for s in spreads { f(s); }
            for (k, v) in computed_fields { f(k); f(v); }
        }
        TypedExpr::MakeArray { elements, spreads, .. } => {
            for e in elements { f(e); }
            for (_, s) in spreads { f(s); }
        }
        TypedExpr::Index { object, key, .. } => { f(object); f(key); }
        TypedExpr::FieldGet { object, .. } => f(object),
        TypedExpr::IndexSet { object, key, value, .. } => { f(object); f(key); f(value); }
        TypedExpr::StringInterp { parts, .. } => {
            for p in parts { if let TypedStringPart::Expr(e) = p { f(e); } }
        }
        TypedExpr::Is { expr, .. } | TypedExpr::Has { expr, .. } => f(expr),
        TypedExpr::Return { value, .. } => f(value),
        _ => {}
    }
}

pub(crate) fn for_each_child_stmt(stmt: &TypedStmt, f: &mut dyn FnMut(&TypedExpr)) {
    match stmt {
        TypedStmt::Val { value, .. } | TypedStmt::Var { value, .. } => f(value),
        TypedStmt::Destructure { value, .. } | TypedStmt::ArrayDestructure { value, .. } => f(value),
        TypedStmt::Expr(e) => f(e),
        _ => {}
    }
}

/// Sites in a generic body, before substitution, whose operand type is a type variable (a type
/// parameter or `Number` var; not the `AnyVal` wildcard): binary and unary operators, keyed by
/// their span, and `if` conditions, keyed by the condition's span. Only these sites get the
/// verifier's operand checks (numeric/integer/boolean operands, orderings). An operator the
/// checker typed between concrete operands was accepted by its own rules (`&&` on a nullable,
/// `+` on strings, a truthy `if` condition …) and must stay accepted (#525 re-review).
fn collect_generic_operand_sites(expr: &TypedExpr) -> std::collections::HashSet<(u32, u32, u32)> {
    fn walk(e: &TypedExpr, out: &mut std::collections::HashSet<(u32, u32, u32)>) {
        let generic = |t: &Type| matches!(t, Type::TypeVar(id) if *id != u32::MAX);
        let key = |s: lin_common::Span| (s.file_id, s.start, s.end);
        match e {
            TypedExpr::BinaryOp { left, right, span, .. } if generic(&left.ty()) || generic(&right.ty()) => {
                out.insert(key(*span));
            }
            TypedExpr::UnaryOp { operand, span, .. } if generic(&operand.ty()) => {
                out.insert(key(*span));
            }
            TypedExpr::If { cond, .. } if generic(&cond.ty()) => {
                out.insert(key(cond.span()));
            }
            _ => {}
        }
        for_each_child(e, &mut |c| walk(c, out));
    }
    let mut out = std::collections::HashSet::new();
    walk(expr, &mut out);
    out
}

/// The coarse runtime kind of a concrete type, for `prune_dead_type_arms`. `None`: not a single
/// known kind (a union, a type variable, `AnyVal`, a named or opaque type).
fn coarse_kind(t: &Type) -> Option<u8> {
    match t {
        _ if t.is_numeric() => Some(0),
        Type::Bool => Some(1),
        Type::Str | Type::StrLit(_) => Some(2),
        Type::Null => Some(3),
        Type::Array(_) | Type::FixedArray(_) => Some(4),
        Type::Object { .. } | Type::Map { .. } => Some(5),
        Type::Function { .. } => Some(6),
        _ => None,
    }
}

/// A specialised `match` on a value of one concrete kind drops `is K` arms of another kind (#508
/// review): `<T>(x: T) => match x  is Int32 => x + 1  else => 0` at `T = String` would otherwise
/// compile the `x + 1` arm with `x` a `String`, which codegen cannot (the arm can never run). Only
/// arms whose kind provably differs are dropped, and only while another arm remains.
fn prune_dead_type_arms(expr: &mut TypedExpr) {
    for_each_child_mut(expr, &mut |c| prune_dead_type_arms(c));
    if let TypedExpr::Match { scrutinee, arms, .. } = expr {
        let sty = scrutinee.ty();
        let Some(sk) = coarse_kind(&sty) else { return };
        // All numeric types share one coarse kind, but `is Int32` on an `Int64` / `Float64` scrutinee is just as dead.
        let dead = |arm: &TypedMatchArm| match &arm.pattern {
            TypedMatchPattern::Is(TypedPattern::TypeCheck(pt, _)) => {
                coarse_kind(pt).is_some_and(|pk| pk != sk) || (pt.is_numeric() && sty.is_numeric() && *pt != sty)
            }
            _ => false,
        };
        while arms.len() > 1 {
            let Some(i) = arms.iter().position(|a| dead(a)) else { break };
            arms.remove(i);
        }
    }
}

pub(crate) use lin_check::typed_ir::for_each_child_mut;

pub(crate) use lin_check::typed_ir::for_each_child_stmt_mut;

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;

    fn fields(pairs: &[(&str, Type)]) -> IndexMap<String, Type> {
        pairs.iter().map(|(k, t)| (k.to_string(), t.clone())).collect()
    }

    // #714: the first `Named` member's fields must not be applied to a second one.
    #[test]
    fn unroll_named_nullable_binding_needs_exactly_one_named_member() {
        let reg = |n: &str, f: &[(&str, Type)]| {
            assert!(Type::register_record_alias(n, &Type::sealed_object(fields(f))));
        };
        reg("UnrollA", &[("x", Type::Int32), ("next", Type::Union(vec![Type::Named("UnrollA".into()), Type::Null]))]);
        reg("UnrollB", &[("y", Type::Str)]);
        let one = Type::Union(vec![Type::Named("UnrollA".into()), Type::Null]);
        assert_ne!(unroll_named_nullable_binding(&one), one);
        let two = Type::Union(vec![Type::Named("UnrollA".into()), Type::Named("UnrollB".into()), Type::Null]);
        assert_eq!(unroll_named_nullable_binding(&two), two);
    }

    // F1 invariant: whenever two instantiations have DISTINCT `instantiation_key`s, they must get
    // DISTINCT `specialization_name`s — otherwise the monomorphizer mints two bodies under one
    // symbol (the second unreachable; the survivor reads the other layout → misaligned crash).
    // The historically-leaky axis is `sealed`, which the key includes (derived Debug) but the name
    // used to drop. This asserts key-distinct ⇒ name-distinct over a panel that includes a
    // sealed-vs-unsealed SAME-SHAPE pair.
    #[test]
    fn distinct_instantiation_key_implies_distinct_name() {
        let shape = [("x", Type::Int32), ("y", Type::Str)];
        let cases: Vec<Type> = vec![
            Type::object(fields(&shape)),         // unsealed {x: Int32, y: String}
            Type::sealed_object(fields(&shape)),  // sealed, SAME shape — the F1 collision pair
            Type::Int32,
            Type::object(fields(&[("x", Type::Int32)])),
            Type::sealed_object(fields(&[("x", Type::Int32)])),
        ];

        for (i, a) in cases.iter().enumerate() {
            for (j, b) in cases.iter().enumerate() {
                if i == j {
                    continue;
                }
                let subs_a: HashMap<u32, Type> = [(0u32, a.clone())].into_iter().collect();
                let subs_b: HashMap<u32, Type> = [(0u32, b.clone())].into_iter().collect();
                let key_a = instantiation_key(0, &subs_a, &None);
                let key_b = instantiation_key(0, &subs_b, &None);
                if key_a != key_b {
                    let name_a = specialization_name("f", &subs_a);
                    let name_b = specialization_name("f", &subs_b);
                    assert_ne!(
                        name_a, name_b,
                        "distinct instantiation_key for {a:?} vs {b:?} produced colliding symbol name {name_a}"
                    );
                }
            }
        }
    }

    // Conversely, the sealed-vs-unsealed same-shape pair must actually BE key-distinct (so the
    // mint-two-specs branch is exercised) — the whole point of F1 is that they are two layouts.
    #[test]
    fn sealed_and_unsealed_same_shape_are_key_distinct_and_name_distinct() {
        let shape = [("x", Type::Int32), ("y", Type::Str)];
        let unsealed: HashMap<u32, Type> =
            [(0u32, Type::object(fields(&shape)))].into_iter().collect();
        let sealed: HashMap<u32, Type> =
            [(0u32, Type::sealed_object(fields(&shape)))].into_iter().collect();
        assert_ne!(
            instantiation_key(0, &unsealed, &None),
            instantiation_key(0, &sealed, &None),
            "sealed differs in Debug so keys must differ"
        );
        assert_ne!(
            specialization_name("f", &unsealed),
            specialization_name("f", &sealed),
            "sealed-distinct instantiations must get distinct symbol names"
        );
    }
}
