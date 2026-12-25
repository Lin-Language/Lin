use indexmap::IndexMap;
use std::cell::RefCell;
use std::collections::HashSet;
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use serde::{Deserialize, Serialize};

/// The set of syntactic lambda identities that can inhabit a `Type::Function` (Path-11 Leg 2,
/// "lambda-set specialization", PLDI'23 / the Roc model). This is **inert metadata**: it rides
/// along on a function type but is deliberately invisible to `Type` equality (`PartialEq` below),
/// structural compatibility (`compat.rs` ignores it via `..`), `Display`, and the monomorphization
/// instantiation key (which erases it — see `Type::erase_lambda_sets`). Adding it therefore cannot
/// perturb any equality/compat/codegen-driven behaviour — exactly the discipline the `sealed` flag
/// (PERFORMANCE.md § Packed records) and `StrLit` (ADR-010) established for representation/metadata markers.
///
/// Each syntactic lambda (and named function) is assigned a unique `u32` id by the checker
/// (`Checker::next_lambda_id`). A bare lambda value's function type carries `Known([id])`
/// (a singleton). When two function values merge at a union join (`if`/`match` branches selecting
/// among lambdas), their sets union (`LambdaSet::join`). `Top` is the ⊤ element — an unknown /
/// unbounded inhabitant set: it is the DEFAULT for every function type the checker does not
/// populate (annotations, intrinsic signatures, FFI, function values read out of `AnyVal` or
/// returned from opaque/recursive positions), and it is absorbing under join.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum LambdaSet {
    /// ⊤ — unknown / unbounded set of inhabitants. The default and the absorbing join element.
    Top,
    /// A known, finite, sorted-deduped set of syntactic lambda identities. An empty `Known` is
    /// never produced (a function type with no known inhabitant stays `Top`).
    Known(Vec<u32>),
}

impl LambdaSet {
    /// Storage cap: a set wider than this collapses to `Top` to bound blow-up (Roc's small-set
    /// threshold is ~8; we keep a little headroom for measurement, then give up). Classification
    /// (`crate::lambda_set_stats`) treats anything past the small-set threshold as ⊤ anyway.
    pub const MAX_KNOWN: usize = 16;

    /// `LambdaSet::Top` as a fn pointer for `#[serde(default = ...)]`.
    pub fn top() -> LambdaSet {
        LambdaSet::Top
    }

    /// A singleton set — one syntactic lambda identity.
    pub fn singleton(id: u32) -> LambdaSet {
        LambdaSet::Known(vec![id])
    }

    /// Join two sets (the union-merge that runs when two function values merge at a control-flow
    /// join). `Top` is absorbing; two `Known` sets union (sorted-deduped); overflow past
    /// `MAX_KNOWN` collapses to `Top`.
    pub fn join(&self, other: &LambdaSet) -> LambdaSet {
        match (self, other) {
            (LambdaSet::Top, _) | (_, LambdaSet::Top) => LambdaSet::Top,
            (LambdaSet::Known(a), LambdaSet::Known(b)) => {
                let mut merged = a.clone();
                for id in b {
                    if !merged.contains(id) {
                        merged.push(*id);
                    }
                }
                if merged.len() > LambdaSet::MAX_KNOWN {
                    return LambdaSet::Top;
                }
                merged.sort_unstable();
                LambdaSet::Known(merged)
            }
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum Type {
    Null,
    Bool,
    Int8,
    Int16,
    Int32,
    Int64,
    UInt8,
    UInt16,
    UInt32,
    UInt64,
    Float32,
    Float64,
    Str,
    /// A singleton string-literal type, e.g. `"success"`. At runtime a `StrLit`
    /// value is represented identically to a `Str` (TAG_STR, same boxing/RC/toString);
    /// the literal only constrains type-checking (compat, bidirectional refinement,
    /// exhaustiveness). See ADR-034.
    StrLit(String),
    /// A singleton integer-literal type, e.g. `3` or `-1` in type position. At runtime an
    /// `IntLit` value is represented identically to an `Int32` (plain integer, no boxing, no RC);
    /// the literal only constrains type-checking (compat, bidirectional refinement,
    /// exhaustiveness). Mirrors `StrLit` for the integer domain.
    IntLit(i64),
    Array(Box<Type>),
    FixedArray(Vec<Type>),
    /// A structural object type. `sealed` is an INERT representation marker (Stage 0.5 of the
    /// sealed-records design, PERFORMANCE.md § Packed records): it is `true` ONLY when this
    /// object originates from resolving a NAMED record-type declaration (`type T = { … }`) in
    /// `resolve.rs`, and `false` for every anonymous object literal type, inferred structural
    /// type, and built-in structural alias (e.g. `Error`).
    ///
    /// CRITICAL: the flag is invisible to structural compatibility (`compat.rs` ignores it) AND
    /// to `Type` equality — `PartialEq` for `Type` is implemented manually below to ignore
    /// `sealed`, so `Object(f, true) == Object(f, false)`. This keeps union dedup/flatten,
    /// narrowing, exhaustiveness, zonk, and cache identity behaving exactly as before the flag
    /// existed. Codegen ignores it entirely (no representation change). Stage 1 will be the first
    /// consumer. Construct via `Type::object(fields)` (unsealed) / `Type::sealed_object(fields)`.
    ///
    /// `name` is a DISPLAY-ONLY inert alias name. `Some(n)` iff this object resolved from a
    /// NON-GENERIC named record decl `type n = { … }` (set in resolve.rs). Invisible to
    /// `PartialEq` (manual impl below already ignores everything but `fields`), to `compat.rs`,
    /// and to the monomorphization key (erased by `erase_lambda_sets`). Renders as the bare name
    /// in `Display`. `#[serde(default)]` so old caches decode as `None`.
    Object {
        fields: Fields,
        sealed: bool,
        /// DISPLAY-ONLY inert alias name. See variant docs above.
        #[serde(default)]
        name: Option<String>,
    },
    /// A typed index-signature object type `{ K: V }` (ADR-026): an object used as a
    /// dictionary — arbitrary keys all mapping to value type `V`. Distinct from a fixed
    /// `Object` record. Backed at runtime by the hashed `LinMap` container (O(1) average lookup),
    /// NOT the assoc-list `LinObject`. `obj[k]` yields `V | Null`; `obj[k] = v` requires `v : V`.
    /// `key` is the key type: `Type::Str` for String-keyed maps, `Type::Int64` for Int-keyed maps.
    ///
    /// `name` is a DISPLAY-ONLY inert alias name, mirroring `Object::name`. `Some(n)` iff this map
    /// resolved from a NON-GENERIC named index-signature decl `type n = { K: V }` (set in
    /// resolve.rs). Invisible to `PartialEq` (manual impl below ignores it), to `compat.rs`, and to
    /// the monomorphization key (erased by `erase_lambda_sets`). Renders as the bare name in
    /// `Display`. `#[serde(default)]` so old caches decode as `None`.
    Map {
        key: Box<Type>,
        value: Box<Type>,
        /// DISPLAY-ONLY inert alias name. See variant docs above.
        #[serde(default)]
        name: Option<String>,
    },
    Union(Vec<Type>),
    Function {
        params: Vec<Type>,
        ret: Box<Type>,
        /// Number of leading parameters that have no default value, i.e. the
        /// minimum arity a (non-partial) call must supply. `required == params.len()`
        /// for functions without default arguments. Excluded from structural
        /// compatibility — see `compat.rs`.
        required: usize,
        /// Path-11 lambda-set metadata: the set of syntactic lambdas that can inhabit this
        /// function type. INERT — invisible to equality, compatibility, Display, and the
        /// monomorphization key (see `LambdaSet`). `#[serde(default)]` => deserializes to `Top`
        /// for any cache/signature written before this field existed; the cache stamp is bumped
        /// regardless so stale bincode is rejected rather than mis-decoded.
        #[serde(default = "LambdaSet::top")]
        lset: LambdaSet,
        /// True ONLY for the bare `Function` annotation ("any function, any arity"; see
        /// `Type::opaque_function`). An explicit marker, NOT inferred from the signature shape: a
        /// written `(a: AnyVal) => AnyVal` — even one with a defaulted param — has the same
        /// `params`/`ret` but a definite arity that call sites enforce (#347). Invisible to equality
        /// (like `lset`, so `Function == (AnyVal) => AnyVal` and unions/generics keep deduping
        /// exactly as before); shown by `Display` as `Function`.
        #[serde(default)]
        opaque: bool,
    },
    Iterator(Box<Type>),
    /// `Shared<T>` — opt-in shared *mutable* state (ADR-043). An opaque box over `T`; the ONLY
    /// operations are the `shared`/`get`/`set`/`withLock` accessors. It is deliberately NOT
    /// structurally compatible with `T` or with `AnyVal` (see `compat.rs`), so any other operation
    /// on a `Shared<T>` — `push`, indexing, auto-unwrap — is a compile-time type error. It is
    /// constructed only by the `shared` intrinsic's return type; it cannot be spelled in source
    /// annotations (no `resolve.rs` case), so user code can never name it directly.
    Shared(Box<Type>),
    /// `Stream<T>` — an opaque, lazy, effectful pull-source that owns an OS resource (a file
    /// descriptor, socket, …) (ADR-046, streams brief). A sibling to `Iterator` but distinct:
    /// the iterator protocol's `cond`/`current` must be pure, whereas a stream is effectful and
    /// fallible. Like `Shared`, it is NOT structurally compatible with `T` or `AnyVal` (see
    /// `compat.rs`), so any operation other than the stream API is a compile-time type error.
    /// It is NON-TRANSFERABLE across threads by copy (it owns a resource); crossing a thread
    /// boundary is a MOVE (CAP_MOVE, Stage 7). Covariant in `T`. Constructed only by the stream
    /// source intrinsics' return types; it cannot be spelled in source annotations.
    Stream(Box<Type>),
    /// `Promise<T>` — an opaque handle to a value being computed on a background thread
    /// (`async`/`parallel`/`race`/`timeout`/`retry`/`poolAsync`). A sibling to `Shared`/`Stream`:
    /// an opaque boxed pointer (`TaggedVal*(TAG_PROMISE)` at runtime), NOT structurally compatible
    /// with `T` or `AnyVal`, so the only operation is resolving it via `await` (which yields
    /// `T | Error`). Covariant in `T`. Spellable in source as `Promise<T>` / bare `Promise`
    /// (= `Promise<AnyVal>`); see `resolve.rs`.
    Promise(Box<Type>),
    /// `Opaque(name)` — a named opaque handle type backed at runtime by a `TaggedVal*` box whose
    /// inner tag uniquely identifies the handle kind. Opaque handles are nominal (name-equality,
    /// not structural), non-generic (no type parameter), and non-transferable across threads when
    /// their runtime backing is a cursor-sharing resource.
    ///
    /// Current registered names and their runtime tags:
    ///   - `"TarEntry"` — `TAG_TAR_ENTRY`: generation-stamped archive entry handle; non-transferable
    ///     (shares a live cursor into the parent byte stream).
    ///
    /// Spellable in source as the bare name (e.g. `TarEntry`); see `resolve.rs` for the registry.
    Opaque(String, Vec<Type>),
    TypeVar(u32),
    Never,
    /// A named type alias reference (used for recursive types that cannot be eagerly expanded).
    /// Equality and compatibility unfold one level via the type environment.
    Named(String),
}

/// The fields of an object type, shared between the copies of the type: cloning is a reference
/// count, and writing through `DerefMut` first takes an unshared copy.
#[derive(Clone, Default)]
pub struct Fields(Arc<IndexMap<String, Type>>);

impl Deref for Fields {
    type Target = IndexMap<String, Type>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for Fields {
    fn deref_mut(&mut self) -> &mut Self::Target {
        Arc::make_mut(&mut self.0)
    }
}

impl From<IndexMap<String, Type>> for Fields {
    fn from(fields: IndexMap<String, Type>) -> Self {
        Fields(Arc::new(fields))
    }
}

impl From<Fields> for IndexMap<String, Type> {
    fn from(fields: Fields) -> Self {
        Arc::unwrap_or_clone(fields.0)
    }
}

impl FromIterator<(String, Type)> for Fields {
    fn from_iter<I: IntoIterator<Item = (String, Type)>>(iter: I) -> Self {
        IndexMap::from_iter(iter).into()
    }
}

impl IntoIterator for Fields {
    type Item = (String, Type);
    type IntoIter = indexmap::map::IntoIter<String, Type>;
    fn into_iter(self) -> Self::IntoIter {
        IndexMap::from(self).into_iter()
    }
}

impl<'a> IntoIterator for &'a Fields {
    type Item = (&'a String, &'a Type);
    type IntoIter = indexmap::map::Iter<'a, String, Type>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<'a> IntoIterator for &'a mut Fields {
    type Item = (&'a String, &'a mut Type);
    type IntoIter = indexmap::map::IterMut<'a, String, Type>;
    fn into_iter(self) -> Self::IntoIter {
        Arc::make_mut(&mut self.0).iter_mut()
    }
}

impl PartialEq for Fields {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0 == other.0
    }
}

impl std::fmt::Debug for Fields {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl Serialize for Fields {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Fields {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        IndexMap::deserialize(deserializer).map(Self::from)
    }
}

/// Manual `PartialEq` for `Type`. Identical to the previous `#[derive(PartialEq)]` in EVERY
/// arm EXCEPT `Object`, where the `sealed` representation marker is deliberately ignored:
/// `Object { fields, sealed: true } == Object { fields, sealed: false }`. This guarantees that
/// adding the Stage-0.5 sealed flag cannot perturb any equality-driven behavior (union
/// dedup/flatten via `Vec::contains`, narrowing/exhaustiveness comparisons, `temp_types`
/// identity, zonk fixpoints, cache keys). The flag rides along structurally but is invisible to
/// `==`. See PERFORMANCE.md § Packed records (Stage 0.5) and ADR-010 (the `StrLit` precedent).
impl PartialEq for Type {
    fn eq(&self, other: &Self) -> bool {
        use Type::*;
        match (self, other) {
            (Null, Null)
            | (Bool, Bool)
            | (Int8, Int8)
            | (Int16, Int16)
            | (Int32, Int32)
            | (Int64, Int64)
            | (UInt8, UInt8)
            | (UInt16, UInt16)
            | (UInt32, UInt32)
            | (UInt64, UInt64)
            | (Float32, Float32)
            | (Float64, Float64)
            | (Str, Str)
            | (Never, Never) => true,
            (StrLit(a), StrLit(b)) => a == b,
            (IntLit(a), IntLit(b)) => a == b,
            (Array(a), Array(b)) => a == b,
            (FixedArray(a), FixedArray(b)) => a == b,
            // Ignore `sealed`: structural identity is the field map only.
            (Object { fields: a, .. }, Object { fields: b, .. }) => a == b,
            // Ignore `name`: structural identity is the key/value types only (mirrors `sealed`).
            (Map { key: k1, value: v1, .. }, Map { key: k2, value: v2, .. }) => k1 == k2 && v1 == v2,
            (Union(a), Union(b)) => a == b,
            // Ignore `lset`: the lambda-set metadata rides along structurally but is invisible to
            // `==` (mirrors the `sealed` flag above). Two function types with identical
            // params/ret/required but different inhabitant sets are equal — this keeps union
            // dedup/flatten, narrowing, exhaustiveness, zonk fixpoints, and cache identity behaving
            // exactly as before the field existed.
            (
                Function { params: p1, ret: r1, required: req1, .. },
                Function { params: p2, ret: r2, required: req2, .. },
            ) => p1 == p2 && r1 == r2 && req1 == req2,
            (Iterator(a), Iterator(b)) => a == b,
            (Shared(a), Shared(b)) => a == b,
            (Stream(a), Stream(b)) => a == b,
            (Promise(a), Promise(b)) => a == b,
            (Opaque(a, xa), Opaque(b, xb)) => a == b && xa == xb,
            (TypeVar(a), TypeVar(b)) => a == b,
            (Named(a), Named(b)) => a == b,
            _ => false,
        }
    }
}

/// Whether sum variants may carry tagged-slot fields (`T | Null`, `AnyVal`, function types, unions).
/// `LIN_NO_SUM_TAGGED=1` keeps such sums boxed, for bisecting.
fn sum_tagged_fields_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| !std::env::var_os("LIN_NO_SUM_TAGGED").is_some_and(|v| !v.is_empty()))
}

impl Type {
    /// Construct an UNSEALED structural object type (the default: anonymous literals, inferred
    /// shapes, built-in aliases). See the `Object` variant docs for the `sealed` semantics.
    pub fn object(fields: IndexMap<String, Type>) -> Type {
        Type::Object { fields: fields.into(), sealed: false, name: None }
    }

    /// An anonymous record type (an inline `{ "f": T }` annotation or an inferred literal type):
    /// SEALED (a packed struct) whenever every field has a slot kind (stage 7 / D2, decision 2),
    /// otherwise the legacy unsealed map form.
    pub fn object_sealing(fields: IndexMap<String, Type>) -> Type {
        if !fields.is_empty() && fields.values().all(Type::fits_anonymous_record) && Type::sealable_record_fields(&fields) {
            Type::sealed_object(fields)
        } else {
            Type::object(fields)
        }
    }

    /// Whether an anonymous record with a field of `self` is packed. A field that mentions a generic
    /// parameter or a `Named` cycle-breaker keeps the map form: a generic body is sealed by
    /// `substitute` once its parameters are concrete, and a `Named` child's physical form is decided
    /// from the resolved record, which the literal cannot know. A record union is one tagged slot
    /// whatever it names, so it and a record holding it are packed as the declared record is.
    pub fn fits_anonymous_record(&self) -> bool {
        self.is_sealed_field()
            && (!self.mentions_generic_or_named()
                || self.is_boxed_record_union()
                || match self {
                    Type::Object { fields, sealed: true, .. } => fields.values().all(Type::fits_anonymous_record),
                    Type::Union(members) => members.contains(&Type::Null) && members.iter().all(Type::fits_anonymous_record),
                    _ => false,
                })
    }

    /// A parameter annotation spelled as an anonymous record `(o: { "x": Int32 })` is a STRUCTURAL
    /// (open) type, specialised per concrete argument layout so a wider record is shared, not copied
    /// (D3a, `monomorphize::is_anon_struct_param`). It therefore stays UNSEALED at the top level even
    /// though every other anonymous record type is packed. Named records are untouched.
    pub fn open_param(self) -> Type {
        match self {
            Type::Object { fields, sealed: true, name: None } => Type::Object { fields: fields.into(), sealed: false, name: None },
            other => other,
        }
    }

    /// Construct a SEALED (packed) object type: the unfolding of a named record-type declaration in
    /// `resolve.rs`, and (via `object_sealing`) an anonymous record type.
    pub fn sealed_object(fields: IndexMap<String, Type>) -> Type {
        Type::Object { fields: fields.into(), sealed: true, name: None }
    }

    /// Attach a DISPLAY-ONLY alias name to an object type (no-op on non-Object). Used by
    /// resolve.rs when unfolding a named record decl so the name survives to Display/LSP.
    pub fn with_type_name(self, name: &str) -> Type {
        match self {
            Type::Object { fields, sealed, .. } => Type::Object { fields, sealed, name: Some(name.to_string()) },
            Type::Map { key, value, .. } => Type::Map { key, value, name: Some(name.to_string()) },
            other => other,
        }
    }

    /// Construct a function type with no default arguments (`required == params.len()`).
    /// The lambda set defaults to `Top` (unknown inhabitants) — populated lazily by the checker
    /// for actual lambda values.
    /// The bare `Function` annotation: "any function, any arity". Same shape as a written
    /// `(a: AnyVal) => AnyVal` (so equality/compat are unchanged) but carrying the explicit
    /// `opaque` marker, which is what call sites key on to skip the arity check (#347).
    pub fn opaque_function() -> Type {
        Type::Function {
            params: vec![Type::TypeVar(u32::MAX)],
            ret: Box::new(Type::TypeVar(u32::MAX)),
            required: 1,
            lset: LambdaSet::Top,
            opaque: true,
        }
    }

    /// True for the type built by [`Type::opaque_function`] (the marker, not the shape).
    pub fn is_opaque_function(&self) -> bool {
        matches!(self, Type::Function { opaque: true, .. })
    }

    pub fn func(params: Vec<Type>, ret: Type) -> Type {
        let required = params.len();
        Type::Function { params, ret: Box::new(ret), required, lset: LambdaSet::Top, opaque: false }
    }

    /// For a SELF-recursive named map alias (`type Tree = { String: Tree }`, or with a wrapped
    /// self-reference `{ String: Tree | Null }`), whose stored value type holds the cycle-breaking
    /// opaque `Named(self)`: the value type with each `Named(self)` replaced by the (named) map
    /// itself, i.e. one level unrolled. Binding a generic's value TypeVar to this instead of the
    /// opaque `Named` keeps `Named | Null` from being misread as a raw nullable sealed-record
    /// pointer. Shared by lin-check's `collect_type_subs` and lin-ir's `collect_subs` so caller
    /// and specialisation agree. `None` when `self` is not such a map.
    pub fn unrolled_self_map_value(&self) -> Option<Type> {
        let Type::Map { value, name: Some(n), .. } = self else { return None };
        fn subst(t: &Type, n: &str, map: &Type, hit: &mut bool) -> Type {
            match t {
                Type::Named(m) if m == n => {
                    *hit = true;
                    map.clone()
                }
                Type::Union(ms) => Type::flatten_union(ms.iter().map(|m| subst(m, n, map, hit)).collect()),
                other => other.clone(),
            }
        }
        let mut hit = false;
        let out = subst(value, n, self, &mut hit);
        hit.then_some(out)
    }

    /// Recursively rewrite every `Type::Function`'s lambda set to `Top`. Used to canonicalize a
    /// type before it is turned into a monomorphization key (`instantiation_key` uses `Debug`), so
    /// the lambda-set metadata can never split or merge specializations — i.e. it is byte-identical
    /// to the pre-Path-11 keying. Purely a normalization; never observed by codegen.
    pub fn erase_lambda_sets(&self) -> Type {
        match self {
            Type::Array(t) => Type::Array(Box::new(t.erase_lambda_sets())),
            Type::Iterator(t) => Type::Iterator(Box::new(t.erase_lambda_sets())),
            Type::Stream(t) => Type::Stream(Box::new(t.erase_lambda_sets())),
            Type::Shared(t) => Type::Shared(Box::new(t.erase_lambda_sets())),
            Type::Promise(t) => Type::Promise(Box::new(t.erase_lambda_sets())),
            Type::Opaque(n, args) => Type::Opaque(n.clone(), args.iter().map(|t| t.erase_lambda_sets()).collect()),
            Type::Map { key, value, .. } => Type::Map { key: Box::new(key.erase_lambda_sets()), value: Box::new(value.erase_lambda_sets()), name: None },
            Type::FixedArray(ts) => Type::FixedArray(ts.iter().map(|t| t.erase_lambda_sets()).collect()),
            Type::Union(ts) => Type::Union(ts.iter().map(|t| t.erase_lambda_sets()).collect()),
            Type::Object { fields, sealed, .. } => Type::Object {
                fields: fields.iter().map(|(k, v)| (k.clone(), v.erase_lambda_sets())).collect(),
                sealed: *sealed,
                name: None,  // STRIP name from mono keys — inert display metadata is not part of the key
            },
            Type::Function { params, ret, required, .. } => Type::Function {
                params: params.iter().map(|t| t.erase_lambda_sets()).collect(),
                ret: Box::new(ret.erase_lambda_sets()),
                required: *required,
                lset: LambdaSet::Top,
                opaque: false, // not part of a mono key: `Function` and `(AnyVal) => AnyVal` must not fork duplicate specs
            },
            other => other.clone(),
        }
    }

    pub fn is_numeric(&self) -> bool {
        matches!(
            self,
            Type::Int8
                | Type::Int16
                | Type::Int32
                | Type::Int64
                | Type::UInt8
                | Type::UInt16
                | Type::UInt32
                | Type::UInt64
                | Type::Float32
                | Type::Float64
        )
    }

    pub fn is_integer(&self) -> bool {
        matches!(
            self,
            Type::Int8
                | Type::Int16
                | Type::Int32
                | Type::Int64
                | Type::UInt8
                | Type::UInt16
                | Type::UInt32
                | Type::UInt64
        )
    }

    pub fn is_float(&self) -> bool {
        matches!(self, Type::Float32 | Type::Float64)
    }

    /// True when a map with this KEY type should use the integer-keyed runtime representation
    /// (`lin_map_*_int`). Covers concrete fixed-width integer types AND closed integer-literal
    /// sets — `IntLit(_)` alone, or a `Union` whose every member is an integer-map key (e.g.
    /// `type DayOfWeek = 0 | 1 | 2 | 3 | 4 | 5 | 6`). An empty union does NOT qualify.
    /// All four map alloc/set/get key-kind dispatch sites in codegen MUST use this one predicate
    /// so that allocation, stores, and loads always agree on the key representation.
    pub fn is_int_map_key(&self) -> bool {
        match self {
            t if t.is_integer() => true,
            Type::IntLit(_) => true,
            Type::Union(variants) if !variants.is_empty() => {
                variants.iter().all(|v| v.is_int_map_key())
            }
            _ => false,
        }
    }

    /// True when an integer MAP KEY type is unsigned — an unsigned integer, or a union whose
    /// members all are (mirrors `is_int_map_key`). The runtime then formats the map's keys as
    /// `u64` (`KEY_FLAG_UNSIGNED`, ADR-027).
    pub fn is_unsigned_map_key(&self) -> bool {
        match self {
            t if t.is_unsigned() => true,
            Type::Union(variants) if !variants.is_empty() => {
                variants.iter().all(|v| v.is_unsigned_map_key())
            }
            _ => false,
        }
    }

    /// True when a map with this KEY type qualifies for the dense (flat-array) representation.
    /// Requires a provably non-negative bounded integer: UInt8, UInt16, or UInt32.
    /// UInt64 is excluded (would require a 16GB flat array for max-key). Int* types are excluded
    /// (can be negative). IntLit unions that are all non-negative and fit in u32 also qualify.
    pub fn is_dense_int_key(&self) -> bool {
        match self {
            Type::UInt8 | Type::UInt16 | Type::UInt32 => true,
            Type::Union(variants) if !variants.is_empty() => {
                variants.iter().all(|v| match v {
                    Type::IntLit(n) => *n >= 0 && *n <= u32::MAX as i64,
                    t => t.is_dense_int_key(),
                })
            }
            _ => false,
        }
    }

    /// True when this element type maps to a FLAT unboxed scalar array (a concrete
    /// fixed-width numeric). Mirrors codegen's `Codegen::is_flat_scalar` — the two MUST
    /// agree, since the checker decides when to refine an `arrayAllocate` result to a
    /// concrete array type and codegen decides whether to emit a flat allocation.
    pub fn is_flat_scalar(&self) -> bool {
        self.is_integer() || self.is_float()
    }

    /// THE single source of truth for Stage-3b sealed-record-array field packability (PERFORMANCE.md § Representation is determined by the type): a
    /// field of a sealed record may live inline in a contiguous, header-less element buffer
    /// (`elem_tag` 0xFE) iff this returns true. Stage 3b lands by WIDENING this ONE predicate as the
    /// verification harness clears each field shape — never by adding per-shape branches in the RC
    /// implementation (the descriptor-driven primitives handle every heap-field kind uniformly).
    ///
    /// The four historical mirror sites — `Codegen::sealed_array_elem_field_packable`,
    /// `lin_ir::lower::is_sealed_array_elem_field_packable`, `lin_ir::monomorphize::field_packed_scalar`,
    /// and `lin_ir::repr::sealed_array_elem_field_packable` — now all delegate here, so the gate is a
    /// SINGLE definition. Any disagreement between the lowerer's ownership/Coerce insertion and
    /// codegen's physical layout would be a UAF / mis-read, which is exactly why this is centralised.
    ///
    /// Stage 2a: scalars + Bool + String + Array + Map + nested sealed records.
    ///
    /// This is the Stage 2a widening from the 0xFD pointer-backed path. The previous Stage 3b
    /// heap-field packing attempt (narrowed back out 2026-06-08) used the 0xFE INLINE contiguous
    /// payload path, which materialized a fresh `LinObject` on every generic read — the Token[]
    /// regression and the tlv.test.lin crash. Stage 2a uses the 0xFD POINTER-BACKED path instead:
    /// array slots are 8-byte struct pointers; an index read loads the pointer
    /// (`lin_sealed_ptr_array_get_ptr`) then GEPs into the struct at const-offset — no
    /// materialization. Drop already walks the descriptor via `lin_sealed_release_self`.
    ///
    /// Mirrors `lin_ir::lower::is_sealed_field_ty` EXACTLY (recursive nested-sealed check included).
    pub fn is_sealed_array_field_packable(&self) -> bool {
        self.is_flat_scalar()
            || matches!(self, Type::Bool)
            || self.is_string_ish()
            || matches!(self, Type::Array(_) | Type::FixedArray(_))
            || matches!(self, Type::Map { .. })
            // Stage 7 / D2: a TAGGED field (16-byte inline `TaggedVal` slot) packs into an array
            // row like any other slot: the row descriptor records it as `KIND_TAGGED`, and every
            // descriptor walk (release, retain, freeze, transfer, boxed read) handles it by tag.
            || self.is_sealed_tagged_field()
            // An integer-literal union (`1 | 2 | 3`) is a 4-byte i32 slot (`NKIND_INT32`) like `Int32`.
            || self.is_pure_int_lit_union()
            // A sum-typed field is an 8-byte `*SumNode` pointer slot (`KIND_SUMNODE_FIELD`), released,
            // retained, frozen and transferred by every descriptor walk.
            || Type::sum_type_eligible(self)
            || matches!(self, Type::Object { fields, sealed: true, .. }
                if !fields.is_empty() && fields.values().all(|f| f.is_sealed_array_field_packable()))
            // PERFORMANCE.md § Nullable records: a nullable-record field (`R | Null`, resolved or a self-recursive `Named`) is an
            // 8-byte nullable struct pointer slot with null-safe RC in the descriptor, exactly as in a
            // standalone sealed record. Keeping it out of the gate made `O[]` a BOXED array whose
            // elements were COPIED out of the sealed struct (breaking reference semantics, #271) and
            // whose field reads mis-typed the boxed slot as a raw pointer (#269).
            || (matches!(self, Type::Union(_))
                && Type::nullable_sealed_record(self)
                    .is_some_and(|f| f.values().all(|v| v.is_sealed_array_field_packable())))
            // The same field naming its record, which is how a recursive type is written out.
            || Type::nullable_named_str(self).is_some_and(Type::is_sealed_record_name)
    }

    /// Returns true for the `AnyVal` dynamic top type (`TypeVar(u32::MAX)`).
    pub fn is_any_val(&self) -> bool {
        matches!(self, Type::TypeVar(u32::MAX))
    }

    /// An `AnyVal` whose conversion to an integer type also takes a float holding a whole number.
    pub fn any_val_or_whole_number() -> Type {
        Type::Union(vec![Type::TypeVar(u32::MAX), Type::Float64])
    }

    pub fn is_any_val_or_whole_number(&self) -> bool {
        matches!(self, Type::Union(ms) if ms.len() == 2 && ms[0].is_any_val() && ms[1] == Type::Float64)
    }

    /// An `AnyVal` handed to a library function that reads a value of any kind, so it is not checked.
    pub fn unchecked_any_val() -> Type {
        Type::Union(vec![Type::TypeVar(u32::MAX), Type::Never])
    }

    pub fn is_unchecked_any_val(&self) -> bool {
        matches!(self, Type::Union(ms) if ms.len() == 2 && ms[0].is_any_val() && ms[1] == Type::Never)
    }

    /// True for `Str` and for any string-literal singleton (`StrLit`). Used wherever
    /// a runtime-string representation is what matters (equality, comparison, boxing,
    /// RC), since a `StrLit` is a `Str` at runtime. See ADR-010.
    pub fn is_string_ish(&self) -> bool {
        matches!(self, Type::Str | Type::StrLit(_))
    }

    /// The integer type that stores an integer-literal type or a union of them: `Int32` when every
    /// member fits, `Int64` when one does not. `None` for any other type. The one place that decides
    /// the width of a literal type.
    pub fn int_lit_storage(&self) -> Option<Type> {
        let members: &[Type] = match self {
            Type::Union(ms) if !ms.is_empty() => ms,
            Type::IntLit(_) => std::slice::from_ref(self),
            _ => return None,
        };
        let mut wide = false;
        for m in members {
            match m {
                Type::IntLit(n) => wide |= i32::try_from(*n).is_err(),
                _ => return None,
            }
        }
        Some(if wide { Type::Int64 } else { Type::Int32 })
    }

    /// True for any integer width AND for any integer-literal singleton (`IntLit`). An `IntLit`
    /// is represented identically to `Int32` at runtime; this predicate is the integer analogue
    /// of `is_string_ish` — use it wherever runtime integer representation is what matters.
    pub fn is_int_ish(&self) -> bool {
        self.is_integer() || matches!(self, Type::IntLit(_))
    }

    pub fn is_signed(&self) -> bool {
        matches!(
            self,
            Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64
        )
    }

    pub fn is_unsigned(&self) -> bool {
        matches!(
            self,
            Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::UInt64
        )
    }

    pub fn bit_width(&self) -> Option<u8> {
        match self {
            Type::Int8 | Type::UInt8 => Some(8),
            Type::Int16 | Type::UInt16 => Some(16),
            Type::Int32 | Type::UInt32 | Type::Float32 => Some(32),
            Type::Int64 | Type::UInt64 | Type::Float64 => Some(64),
            _ => None,
        }
    }

    /// True if this type contains any `TypeVar` anywhere in its structure
    /// (including the AnyVal marker `TypeVar(u32::MAX)`, generic params, and fresh
    /// inference vars). A type with no TypeVar is "fully concrete" — the only
    /// targets an `AnyVal` value may NOT flow into without an explicit decode (ADR-009).
    pub fn contains_type_var(&self) -> bool {
        match self {
            Type::TypeVar(_) => true,
            Type::Array(inner) | Type::Iterator(inner) | Type::Stream(inner) | Type::Shared(inner) | Type::Promise(inner) => inner.contains_type_var(),
            Type::FixedArray(elems) | Type::Opaque(_, elems) => elems.iter().any(|t| t.contains_type_var()),
            Type::Union(variants) => variants.iter().any(|t| t.contains_type_var()),
            Type::Object { fields, .. } => fields.values().any(|t| t.contains_type_var()),
            Type::Map { key, value, .. } => key.contains_type_var() || value.contains_type_var(),
            Type::Function { params, ret, .. } => {
                params.iter().any(|t| t.contains_type_var()) || ret.contains_type_var()
            }
            // Named types are opaque references; their bodies may contain AnyVal but
            // are resolved/unfolded elsewhere. Treat a bare Named as non-vargenic
            // here (a concrete user type like `Person`).
            Type::Named(_) => false,
            _ => false,
        }
    }

    /// True if this type still has a generic or inference variable (`AnyVal` is not one).
    pub fn contains_generic_var(&self) -> bool {
        match self {
            Type::TypeVar(n) => *n != u32::MAX,
            Type::Array(inner) => inner.contains_generic_var(),
            Type::FixedArray(elems) | Type::Union(elems) => elems.iter().any(Type::contains_generic_var),
            Type::Object { fields, .. } => fields.values().any(Type::contains_generic_var),
            Type::Map { key, value, .. } => key.contains_generic_var() || value.contains_generic_var(),
            _ => false,
        }
    }

    /// Drop the `Null` member from a union, returning the complement type. Used by flow-narrowing
    /// for `== null` / `is Null` tests: `T | Null` minus `Null` = `T`; `A | B | Null` minus
    /// `Null` = `A | B`. Returns `None` when `self` is not a union that actually contains a `Null`
    /// member (so the caller leaves the binding's type untouched — there is nothing to narrow).
    ///
    /// A thin wrapper over the general `without_variant`.
    pub fn without_null(&self) -> Option<Type> {
        self.without_variant(&Type::Null)
    }

    /// Subtract a single member type from a union, returning the complement (the union of the
    /// remaining members, flattened). The general flow-narrowing primitive: in a branch where an
    /// `is X` arm has been definitely excluded, the scrutinee narrows to `union minus X`.
    ///
    /// Examples (member equality is structural `Type::PartialEq`):
    ///   - `T | Null`  minus `Null`  = `T`
    ///   - `Int32 | String` minus `Int32` = `String`
    ///   - `A | B | C` minus `B` = `A | C`
    ///   - `String | Error` minus `Error` (`{ "type": "error", "message": String }`) = `String`
    ///
    /// SOUNDNESS / no-guessing rule: returns `None` (leave the type untouched, narrow nothing)
    /// unless `self` is a union that contains `excluded` as an EXACTLY-matching member and the
    /// complement is non-empty. We never partially subtract or approximate: if `excluded` is not
    /// a member, or removing it would leave nothing, there is no sound narrowing to apply.
    pub fn without_variant(&self, excluded: &Type) -> Option<Type> {
        if let Type::Union(variants) = self {
            if variants.iter().any(|t| t == excluded) {
                let rest: Vec<Type> = variants.iter().filter(|t| *t != excluded).cloned().collect();
                if !rest.is_empty() {
                    return Some(Type::flatten_union(rest));
                }
            }
        }
        None
    }

    /// Order-preserving set insert for `flatten_union`. When an equal member is already present and
    /// both are function types, OR their `opaque` marker (`PartialEq` ignores it) so the result does
    /// not depend on member order: the bare `Function` annotation (any arity) wins.
    fn push_union_member(flat: &mut Vec<Type>, m: Type) {
        if let Some(existing) = flat.iter_mut().find(|e| **e == m) {
            if let (Type::Function { opaque: eo, .. }, Type::Function { opaque: mo, .. }) = (existing, &m) {
                *eo = *eo || *mo;
            }
        } else {
            flat.push(m);
        }
    }

    pub fn flatten_union(types: Vec<Type>) -> Type {
        let mut flat: Vec<Type> = Vec::new();
        for t in types {
            match t {
                Type::Union(inner) => {
                    // Order-preserving set insert. `Type` derives only `PartialEq` (no `Hash`/`Eq`),
                    // and union members can be NON-adjacent duplicates — e.g. `Null | Int32 | Null`
                    // arises from nesting `if … else null` (the literal-Null branch is unioned first,
                    // then a nested `if … else null` contributes another `Null` later). A
                    // consecutive-only `Vec::dedup()` would leave that duplicate in place and leak
                    // malformed types like `Null | Null` into diagnostics.
                    for m in inner {
                        Self::push_union_member(&mut flat, m);
                    }
                }
                other => Self::push_union_member(&mut flat, other),
            }
        }
        if flat.len() > 1 {
            if let Some(i) = flat.iter().position(|record| Self::all_respell(&flat, record)) {
                return flat.swap_remove(i);
            }
        }
        if flat.len() == 1 {
            flat.into_iter().next().unwrap()
        } else {
            Type::Union(flat)
        }
    }

    /// Whether every one of `members` is the named record `record` itself, written out or by name
    /// (`State | Named("State")`, what joining a recursive call with a value of the record gives).
    fn all_respell(members: &[Type], record: &Type) -> bool {
        let Type::Object { name: Some(name), .. } = record else { return false };
        let Some(own) = Type::sealed_fields(record) else { return false };
        members.iter().all(|m| match m {
            Type::Named(n) => n == name,
            Type::Object { name: Some(n), .. } => n == name && Type::sealed_fields(m).is_some_and(|f| Type::same_layout(f, own)),
            _ => false,
        })
    }

    // ── Packed-repr gate predicates (PERFORMANCE.md § Representation is determined by the type / PERFORMANCE.md § Representation is determined by the type) ────────────────────────
    //
    // These are the SINGLE source of truth for the packed-vs-boxed decision. Every
    // crate that decides whether a value is packed (lin-ir, lin-codegen) calls these
    // instead of maintaining a local transcription. Downstream callers:
    //   - `lin_codegen::codegen::types::Codegen` methods delegate to these.
    //   - `lin_ir::repr` free-functions delegate to these.
    //   - `lin_ir::lower` predicates delegate via `lin_ir::repr`.
    //   - `lin_ir::monomorphize` and `lin_ir::escape` already call
    //     `Type::is_sealed_array_field_packable` (which lives here).

    /// Whether a field of this type, read as `result`, can be loaded from a boxed record or map with
    /// no conversion that allocates: a number, a boolean or a string. The value read belongs to
    /// whatever held it. A list is not one: a conversion can build one that only the copy holds.
    pub fn is_read_from_boxed_record(&self, result: &Type) -> bool {
        match self {
            Type::Str | Type::StrLit(_) => matches!(result, Type::Str | Type::StrLit(_)),
            Type::Bool => self == result,
            t if t.is_numeric() => self == result,
            _ => false,
        }
    }

    /// True when `self` is a pure integer-literal union: a `Union` whose every member is an
    /// `IntLit`. Examples: `DayOfWeek = 0 | 1 | 2 | 3 | 4 | 5 | 6`. At runtime, stored as a
    /// 32-bit scalar (i32) — the same physical representation as `Int32` / `IntLit`. This is the
    /// sealed-scalar gate for integer-enum types: a pure-IntLit-union field in a sealed record
    /// stores inline as i32, eliminating the heap `TaggedVal*` slot that would otherwise block
    /// sealing of the whole record.
    pub fn is_pure_int_lit_union(&self) -> bool {
        match self {
            Type::Union(variants) if !variants.is_empty() => {
                variants.iter().all(|v| matches!(v, Type::IntLit(_)))
            }
            _ => false,
        }
    }

    /// True when `ty` is an unboxed scalar field of a sealed record: a fixed-width numeric,
    /// `Bool`, `IntLit` (Int32 at runtime), or a pure-IntLit union (i32 at runtime).
    /// Stored inline; no per-field RC.
    pub fn is_sealed_scalar_field(&self) -> bool {
        self.is_flat_scalar() || matches!(self, Type::Bool | Type::IntLit(_)) || self.is_pure_int_lit_union()
    }

    /// True when `ty` is an eligible HEAP field of a sealed record (String/StrLit, Array/FixedArray,
    /// Map, nested sealed record, a single-pointer union — a sum type whose runtime value is a
    /// `*SumNode` — or a NullableRecord `T|Null` where T is a sealed record, stored as a nullable
    /// 8-byte pointer with null-safe RC). Stored as an 8-byte owned pointer slot.
    ///
    /// Uses a thread-local visited set to break the infinite recursion that arises with recursive
    /// types like `Tree = { l: Tree|Null, r: Tree|Null }`: checking `Tree|Null` via
    /// `nullable_sealed_record` calls `sealed_fields(Tree)` which calls `is_sealed_field(Tree|Null)`
    /// which calls back here. When re-entered for the same union Display key, we return `true`
    /// optimistically — the type IS a valid nullable pointer field by construction.
    pub fn is_sealed_heap_field(&self) -> bool {
        if self.is_string_ish()
            || matches!(self, Type::Array(_) | Type::FixedArray(_))
            || matches!(self, Type::Map { .. })
            || (matches!(self, Type::Object { .. }) && Type::sealed_fields(self).is_some())
        {
            return true;
        }
        let is_sum = Type::sum_type_eligible(self);
        if is_sum {
            return true;
        }
        // Named-alias union form: `Union([Named(n), Null])` — a self-recursive type alias reference
        // like `Tree | Null` where `Tree` is defined as a sealed record. The `Named` wrapper is the
        // cycle-breaking opaque ref the checker emits for self-recursive types; by construction the
        // named type IS a sealed record (if it weren't, the outer Object would not seal). Accept it
        // eagerly here; the IR repr pass will validate via `is_nullable_record_param`.
        if let Type::Union(members) = self {
            {
                let mut has_named = false;
                let mut only_named_or_null = true;
                for m in members {
                    match m {
                        Type::Null => {}
                        // #224: a `Named(sum) | Null` slot names a SUM, not a sealed record.
                        Type::Named(n) if !Type::is_boxed_alias_name(n) => { has_named = true; }
                        _ => { only_named_or_null = false; break; }
                    }
                }
                if has_named && only_named_or_null {
                    return true;
                }
            }
        }
        // NullableRecord gate with recursion guard: `T | Null` where T is a sealed record.
        // Guard against the cycle `nullable_sealed_record(T|Null)` → `sealed_fields(T)` →
        // `is_sealed_field(T|Null)` → here. When we're already evaluating this exact union, return
        // true (we're mid-proof that it IS a valid nullable sealed pointer field).
        // Only `Record | Null` can pass the gate below; skip the guard's key for every other type.
        if !self.is_record_or_null() {
            return false;
        }
        let key = format!("{}", self);
        let already_visiting = NR_VISITING.with(|v| v.borrow().contains(&key));
        if already_visiting {
            NR_GUARD_HITS.with(|h| h.set(h.get() + 1));
            return true;
        }
        NR_VISITING.with(|v| v.borrow_mut().insert(key.clone()));
        let result = Type::nullable_sealed_record(self).is_some();
        NR_VISITING.with(|v| v.borrow_mut().remove(&key));
        result
    }

    /// True when `ty` is a permissible field of a sealed record: a scalar, an eligible pointer
    /// field, or (stage 7 / D2, total sealing) a TAGGED field (see `is_sealed_tagged_field`).
    pub fn is_sealed_field(&self) -> bool {
        self.is_sealed_field_legacy() || self.is_sealed_tagged_field_unless_legacy()
    }

    /// The pre-D2 sealed-field gate: scalar or pointer-class field only. The sum-node variant gate
    /// and the sealed-ARRAY gate keep using this one: a `SumNode` payload and a packed-array row
    /// have no tagged-slot support (they are not part of stage 7's scope).
    pub fn is_sealed_field_legacy(&self) -> bool {
        self.is_sealed_scalar_field() || self.is_sealed_heap_field()
    }

    /// True when a field of type `self` that is NOT a scalar / pointer-class field is stored in a
    /// sealed record as a 16-byte INLINE `TaggedVal` slot (stage 7 / D2). Covers every type that is a
    /// boxed `TaggedVal*` or a refcounted handle when it is a local: `Scalar | Null`, `String | Null`,
    /// `T[] | Null`, heterogeneous unions, `AnyVal`, function types, `Shared`/`Stream`/
    /// `Promise`/`Opaque` handles, `Null`, and an anonymous (unsealed) nested record, which stays a
    /// `LinMap` held in the slot as `TAG_MAP`. Excluded: anything that mentions a generic type
    /// variable (an erased generic body must read the same layout the specialised caller wrote, and
    /// the monomorphizer sees concrete field types only after specialisation) and anything that
    /// mentions a `Named` cycle-breaker (its physical form is decided from the resolved record, which
    /// the slot cannot know).
    pub fn is_sealed_tagged_field(&self) -> bool {
        if self.is_sealed_field_legacy() {
            return false;
        }
        self.is_sealed_tagged_field_unless_legacy()
    }

    /// `is_sealed_tagged_field` for a type already known not to satisfy `is_sealed_field_legacy`
    /// (the legacy gate recurses through every nested sum, so it is not asked twice).
    fn is_sealed_tagged_field_unless_legacy(&self) -> bool {
        if self.slot_form_unknown() {
            return false;
        }
        matches!(
            self,
            Type::Union(_)
                | Type::TypeVar(u32::MAX)
                | Type::Function { .. }
                | Type::Shared(_)
                | Type::Stream(_)
                | Type::Promise(_)
                | Type::Opaque(..)
                | Type::Null
                | Type::Named(_)
                | Type::Object { .. }
        )
    }

    /// Whether a tagged slot cannot hold a `self` because its form is not known from the type: it
    /// mentions a generic parameter or a `Named`, other than a record named as what a list or map
    /// holds. A list or map is one runtime object whatever it holds, so `D[] | Null` fits a slot
    /// although the record `D` is only a name.
    fn slot_form_unknown(&self) -> bool {
        match self {
            _ if !self.mentions_generic_or_named() => false,
            _ if self.is_boxed_record_union() => false,
            Type::Array(_) | Type::Map { .. } => !self.holds_records_by_name(),
            Type::Union(members) => members.iter().any(Type::slot_form_unknown),
            _ => self.mentions_generic_or_named(),
        }
    }

    /// Whether `self` is a union of several records, or one with `Null`, that is not a sum: a tagged
    /// value whatever its records refer to by name, so a slot can hold it. This is what seals a
    /// record with a field of its own union.
    pub fn is_boxed_record_union(&self) -> bool {
        fn records(ty: &Type, count: &mut usize) -> bool {
            match ty {
                Type::Null => true,
                Type::Object { .. } => {
                    *count += 1;
                    !ty.mentions_generic()
                }
                Type::Union(members) => members.iter().all(|m| records(m, count)),
                Type::Named(name) if Type::is_record_union_name(name) => {
                    *count += 2;
                    true
                }
                _ => false,
            }
        }
        if !matches!(self, Type::Union(_) | Type::Named(_)) || MAP_RULES.with(|r| r.get()) {
            return false;
        }
        let mut count = 0;
        if !records(self, &mut count) || count < 2 {
            return false;
        }
        memoised(&BOXED_RECORD_UNION_MEMO, self.fingerprint(), || {
            !Type::sum_type_or_null(&self.with_literal_union_fields_widened()) && !self.spells_a_declared_sum()
        })
    }

    /// Whether these are the records of a declared sum. A sum written out can fail the sum test its
    /// declaration passes, and it is held as declared however it is spelled.
    fn spells_a_declared_sum(&self) -> bool {
        let (mut records, mut null) = (Vec::new(), false);
        self.union_records(&mut Vec::new(), &mut records, &mut null);
        let written = Type::Union(records).identity();
        if written == 0 {
            return false;
        }
        let declared = memoised_while(&DECLARATION_GENERATION, &DECLARED_SUMS_MEMO, (), || {
            let aliases: Vec<(String, Type)> = SUM_ALIASES.with(|m| {
                m.borrow().iter().flat_map(|(name, layouts)| layouts.iter().map(move |(_, body)| (name.clone(), body.clone()))).collect()
            });
            let mut declared: std::collections::HashMap<u64, Vec<(String, Type)>> = Default::default();
            for (name, body) in aliases {
                declared.entry(body.identity()).or_default().push((name, body));
            }
            std::rc::Rc::new(declared)
        });
        declared.get(&written).into_iter().flatten().any(|(name, body)| {
            // Asking whether a declared body is a sum asks about its fields, which may name it again.
            if RU_VISITING.with(|v| !v.borrow_mut().insert(name.clone())) {
                NR_GUARD_HITS.with(|h| h.set(h.get() + 1));
                return true;
            }
            let sum = Type::sum_type_or_null(&body.with_literal_union_fields_widened());
            RU_VISITING.with(|v| v.borrow_mut().remove(name));
            sum
        })
    }

    /// A record's field type with a record union written out in it, or in a list or map in it, spelled
    /// by the union's name, as the members of that union spell it. One record type is then one spelling,
    /// and no value of it is converted from one to the other.
    pub fn record_unions_by_name(&self) -> Type {
        match self {
            Type::Array(t) => Type::Array(Box::new(t.record_unions_by_name())),
            Type::Map { key, value, name } => {
                Type::Map { key: key.clone(), value: Box::new(value.record_unions_by_name()), name: name.clone() }
            }
            Type::Union(members) => {
                let rest: Vec<Type> = members.iter().filter(|m| !matches!(m, Type::Null)).cloned().collect();
                let written = match rest.as_slice() {
                    [] => return self.clone(),
                    [Type::Named(_)] => return self.clone(),
                    [one] => one.clone(),
                    _ => Type::Union(rest.clone()),
                };
                let Some(name) = written.is_boxed_record_union().then(|| Type::record_union_named(&written)).flatten() else {
                    return self.clone();
                };
                let named = Type::Named(name);
                if rest.len() == members.len() {
                    named
                } else {
                    Type::Union(vec![named, Type::Null])
                }
            }
            _ => self.clone(),
        }
    }

    /// The first declared record union, by name, that holds the records `written` does.
    fn record_union_named(written: &Type) -> Option<String> {
        memoised(&RECORD_UNION_NAMED_MEMO, written.fingerprint(), || {
            let id = written.identity();
            if id == 0 {
                return None;
            }
            let mut names: Vec<String> = UNION_ALIASES.with(|m| m.borrow().keys().cloned().collect());
            names.sort_unstable();
            names.into_iter().find(|name| Type::Named(name.clone()).identity() == id && Type::is_record_union_name(name))
        })
    }

    /// The records of a record union, through nested unions and the names of unions, and whether it
    /// takes `Null`.
    fn union_records(&self, seen: &mut Vec<String>, out: &mut Vec<Type>, null: &mut bool) {
        match self {
            Type::Null => *null = true,
            Type::Union(members) => members.iter().for_each(|m| m.union_records(seen, out, null)),
            Type::Named(name) if !seen.contains(name) => {
                seen.push(name.clone());
                if let Some(body) = Type::alias_body(name) {
                    body.union_records(seen, out, null);
                }
            }
            Type::Object { .. } => out.push(self.clone()),
            _ => {}
        }
    }

    /// Whether `name` is a declared recursive union of records that is not held as a sum.
    fn is_record_union_name(name: &str) -> bool {
        let key = (name.to_string(), MAP_RULES.with(|r| r.get()));
        memoised(&RECORD_UNION_NAME_MEMO, key, || Type::is_record_union_name_uncached(name))
    }

    fn is_record_union_name_uncached(name: &str) -> bool {
        let records_only = Type::is_sum_alias_name(name)
            && UNION_ALIASES.with(|m| {
                m.borrow().get(name).is_some_and(|layouts| {
                    layouts.iter().all(|u| {
                        matches!(u, Type::Union(vs) if vs.iter().all(|v| matches!(v, Type::Object { .. } | Type::Null)))
                    })
                })
            });
        if !records_only {
            return false;
        }
        let declared: Vec<Type> =
            SUM_ALIASES.with(|m| m.borrow().get(name).map(|v| v.iter().map(|(_, u)| u.clone()).collect()).unwrap_or_default());
        if declared.is_empty() {
            return true;
        }
        // Asking whether a declared body is a sum asks about its fields, which may name it again.
        if RU_VISITING.with(|v| !v.borrow_mut().insert(name.to_string())) {
            NR_GUARD_HITS.with(|h| h.set(h.get() + 1));
            return false;
        }
        // Code is lowered with each literal union held as its base type, and a sum is one only if the
        // body spelled that way is.
        let sum = declared.iter().any(|u| Type::sum_type_or_null(&u.with_literal_union_fields_widened()));
        RU_VISITING.with(|v| v.borrow_mut().remove(name));
        !sum
    }

    /// The union `self` with each variant's field of a union of literals typed as their base type.
    fn with_literal_union_fields_widened(&self) -> Type {
        fn widened(ty: &Type) -> Type {
            match ty {
                Type::Union(ms) if ms.iter().all(|m| matches!(m, Type::StrLit(_))) => Type::Str,
                _ => ty.int_lit_storage().filter(|_| matches!(ty, Type::Union(_))).unwrap_or_else(|| ty.clone()),
            }
        }
        match self {
            Type::Union(vs) => Type::Union(vs.iter().map(Type::with_literal_union_fields_widened).collect()),
            Type::Object { fields, sealed, name } => Type::Object {
                fields: fields.iter().map(|(k, v)| (k.clone(), widened(v))).collect::<IndexMap<_, _>>().into(),
                sealed: *sealed,
                name: name.clone(),
            },
            _ => self.clone(),
        }
    }

    /// Whether what `self` stands for in a list or map is a record, by name or written out, or a
    /// type with no `Named` at all. Both spellings of a record must answer alike, or one record type
    /// gets two layouts. A union of several types that recurses is neither: how its records are held
    /// is decided with the union.
    fn holds_records_by_name(&self) -> bool {
        if !self.mentions_generic_or_named() {
            return true;
        }
        match self {
            Type::Named(name) => Type::is_record_name(name),
            Type::Object { .. } => !self.mentions_generic(),
            Type::Array(inner) => inner.holds_records_by_name(),
            Type::Map { key, value, .. } => !key.mentions_generic_or_named() && value.holds_records_by_name(),
            Type::Union(members) => {
                let mut held = members.iter().filter(|m| !matches!(m, Type::Null));
                matches!((held.next(), held.next()), (Some(one), None) if one.holds_records_by_name())
            }
            _ => false,
        }
    }

    /// Whether `self` mentions a generic `TypeVar` anywhere in its structure.
    fn mentions_generic(&self) -> bool {
        match self {
            Type::TypeVar(n) => *n != u32::MAX,
            Type::Array(inner)
            | Type::Iterator(inner)
            | Type::Stream(inner)
            | Type::Shared(inner)
            | Type::Promise(inner) => inner.mentions_generic(),
            Type::FixedArray(elems) | Type::Union(elems) | Type::Opaque(_, elems) => elems.iter().any(Type::mentions_generic),
            Type::Object { fields, .. } => fields.values().any(Type::mentions_generic),
            Type::Map { key, value, .. } => key.mentions_generic() || value.mentions_generic(),
            Type::Function { params, ret, .. } => params.iter().any(Type::mentions_generic) || ret.mentions_generic(),
            _ => false,
        }
    }

    /// True when `AnyVal` appears anywhere in `self`'s structure.
    pub(crate) fn mentions_any_val(&self) -> bool {
        match self {
            Type::TypeVar(n) => *n == u32::MAX,
            Type::Array(inner)
            | Type::Iterator(inner)
            | Type::Stream(inner)
            | Type::Shared(inner)
            | Type::Promise(inner) => inner.mentions_any_val(),
            Type::FixedArray(elems) | Type::Union(elems) | Type::Opaque(_, elems) => elems.iter().any(|t| t.mentions_any_val()),
            Type::Object { fields, .. } => fields.values().any(|t| t.mentions_any_val()),
            Type::Map { key, value, .. } => key.mentions_any_val() || value.mentions_any_val(),
            Type::Function { params, ret, .. } => params.iter().any(|t| t.mentions_any_val()) || ret.mentions_any_val(),
            _ => false,
        }
    }

    /// True when `self` mentions a generic `TypeVar` (any index except the `AnyVal` marker
    /// `u32::MAX`) or a `Named` cycle-breaker, anywhere in its structure.
    pub fn mentions_generic_or_named(&self) -> bool {
        match self {
            Type::TypeVar(n) => *n != u32::MAX,
            Type::Named(_) => true,
            Type::Array(inner)
            | Type::Iterator(inner)
            | Type::Stream(inner)
            | Type::Shared(inner)
            | Type::Promise(inner) => inner.mentions_generic_or_named(),
            Type::FixedArray(elems) | Type::Union(elems) | Type::Opaque(_, elems) => elems.iter().any(|t| t.mentions_generic_or_named()),
            Type::Object { fields, .. } => fields.values().any(|t| t.mentions_generic_or_named()),
            Type::Map { key, value, .. } => key.mentions_generic_or_named() || value.mentions_generic_or_named(),
            Type::Function { params, ret, .. } => {
                params.iter().any(|t| t.mentions_generic_or_named()) || ret.mentions_generic_or_named()
            }
            _ => false,
        }
    }

    /// Whether `fields` are the sealed record declaration `name` written out: the same field names,
    /// each of the declared type however far that is itself written out. A record that keeps the name
    /// but has other field types is not the declared one.
    fn is_declared_layout(name: &str, fields: &IndexMap<String, Type>) -> bool {
        Type::writes_out(name, fields, &mut Vec::new())
    }

    /// `is_declared_layout`, assuming every pair in `seen` while it is being compared.
    fn writes_out(name: &str, fields: &IndexMap<String, Type>, seen: &mut Vec<(String, *const IndexMap<String, Type>)>) -> bool {
        let pair = (name.to_string(), fields as *const _);
        if seen.contains(&pair) {
            return true;
        }
        let declared = Type::record_layouts(name);
        seen.push(pair);
        let found = declared.iter().any(|own| {
            own.len() == fields.len()
                && own.iter().all(|(k, a)| fields.get(k).is_some_and(|b| Type::spelled_alike(a, b, seen)))
        });
        seen.pop();
        found
    }

    /// Whether two types are equal once a declared record's name and its written-out form are.
    fn spelled_alike(a: &Type, b: &Type, seen: &mut Vec<(String, *const IndexMap<String, Type>)>) -> bool {
        match (a, b) {
            (Type::Named(n), Type::Named(m)) => n == m,
            (Type::Named(n), Type::Object { name: Some(m), fields, .. })
            | (Type::Object { name: Some(m), fields, .. }, Type::Named(n)) => n == m && Type::writes_out(m, fields, seen),
            (Type::Object { fields: fa, .. }, Type::Object { fields: fb, .. }) => {
                Type::sealed_fields(a).is_some() == Type::sealed_fields(b).is_some()
                    && fa.len() == fb.len()
                    && fa.iter().all(|(k, x)| fb.get(k).is_some_and(|y| Type::spelled_alike(x, y, seen)))
            }
            (Type::Array(x), Type::Array(y))
            | (Type::Iterator(x), Type::Iterator(y))
            | (Type::Stream(x), Type::Stream(y))
            | (Type::Shared(x), Type::Shared(y))
            | (Type::Promise(x), Type::Promise(y)) => Type::spelled_alike(x, y, seen),
            (Type::Map { key: ka, value: va, .. }, Type::Map { key: kb, value: vb, .. }) => {
                ka == kb && Type::spelled_alike(va, vb, seen)
            }
            (Type::FixedArray(xs), Type::FixedArray(ys)) => {
                xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| Type::spelled_alike(x, y, seen))
            }
            (Type::Union(xs), Type::Union(ys)) => {
                xs.len() == ys.len() && xs.iter().all(|x| ys.iter().any(|y| Type::spelled_alike(x, y, seen)))
            }
            _ => a == b,
        }
    }

    /// `self` with every declared record written out inside it replaced by its name, so that the
    /// spellings of one type (by name, or unfolded any number of levels) are equal.
    pub fn by_name(&self) -> Type {
        let go = |t: &Type| Box::new(t.by_name());
        match self {
            Type::Object { name: Some(name), fields, .. } if Type::is_declared_layout(name, fields) => Type::Named(name.clone()),
            Type::Object { fields, sealed, .. } => Type::Object {
                fields: fields.iter().map(|(k, t)| (k.clone(), t.by_name())).collect(),
                sealed: *sealed,
                name: None,
            },
            Type::Array(t) => Type::Array(go(t)),
            Type::FixedArray(ts) => Type::FixedArray(ts.iter().map(Type::by_name).collect()),
            Type::Union(ts) => Type::Union(ts.iter().map(Type::by_name).collect()),
            Type::Map { key, value, .. } => Type::Map { key: go(key), value: go(value), name: None },
            other => other.clone(),
        }
    }

    /// True when two record field lists have the SAME PHYSICAL LAYOUT: the same names, and per field
    /// the same slot representation (`layout_eq`). Field order is no part of it
    /// (`lin_common::layout`). `Type ==` is not enough: it ignores the `sealed` flag (a sealed nested
    /// record is an 8-byte pointer slot, an unsealed one a 16-byte tagged slot).
    pub fn same_layout(a: &IndexMap<String, Type>, b: &IndexMap<String, Type>) -> bool {
        a.len() == b.len() && a.iter().all(|(k, ta)| b.get(k).is_some_and(|tb| ta.layout_eq(tb)))
    }

    /// Whether two unions have members that pair off under `alike`. The order the members are written
    /// in is no part of a layout, except in a sum, whose tags follow it.
    ///
    /// Partners are chosen without `alike`, which recurses, so that it runs once per member: asking it
    /// about several candidates would double the work at every level of a nested type.
    pub fn union_members_match(a: &Type, b: &Type, mut alike: impl FnMut(&Type, &Type) -> bool) -> bool {
        let (Type::Union(xs), Type::Union(ys)) = (a, b) else { return false };
        if xs.len() != ys.len() {
            return false;
        }
        let mut taken = vec![false; ys.len()];
        let mut partners = Vec::with_capacity(xs.len());
        for (i, x) in xs.iter().enumerate() {
            let mut candidates = (0..ys.len()).filter(|&j| !taken[j] && x.may_be_alike(&ys[j]));
            let Some(first) = candidates.next() else { return false };
            let others: Vec<usize> = candidates.collect();
            let chosen = if others.is_empty() {
                first
            } else {
                let key = x.by_name().order_free_hash();
                std::iter::once(i)
                    .filter(|&j| j == first || others.contains(&j))
                    .chain(std::iter::once(first))
                    .chain(others.iter().copied())
                    .find(|&j| ys[j].by_name().order_free_hash() == key)
                    .unwrap_or(first)
            };
            taken[chosen] = true;
            partners.push(chosen);
        }
        let reordered = partners.iter().enumerate().any(|(i, &j)| i != j);
        if reordered && (Type::sum_type_eligible(a) || Type::sum_type_eligible(b)) {
            return false;
        }
        xs.iter().zip(partners).all(|(x, j)| alike(x, &ys[j]))
    }

    /// Whether two types are of one kind, records also of the same field names: what can be told of
    /// two union members without looking inside them.
    fn may_be_alike(&self, other: &Type) -> bool {
        match (self, other) {
            (Type::Named(_), _) | (_, Type::Named(_)) => true,
            (Type::Object { fields: a, .. }, Type::Object { fields: b, .. }) => {
                a.len() == b.len() && a.keys().all(|k| b.contains_key(k))
            }
            _ => std::mem::discriminant(self) == std::mem::discriminant(other),
        }
    }

    /// A hash that does not see the order of a union's members or of a record's fields.
    fn order_free_hash(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::mem::discriminant(self).hash(&mut hasher);
        match self {
            Type::Object { fields, .. } => {
                let mut rows: Vec<(&String, u64)> = fields.iter().map(|(k, t)| (k, t.order_free_hash())).collect();
                rows.sort_unstable();
                rows.hash(&mut hasher);
            }
            Type::Union(members) => {
                let mut rows: Vec<u64> = members.iter().map(Type::order_free_hash).collect();
                rows.sort_unstable();
                rows.hash(&mut hasher);
            }
            Type::Array(t) | Type::Iterator(t) | Type::Shared(t) | Type::Stream(t) | Type::Promise(t) => {
                t.order_free_hash().hash(&mut hasher)
            }
            Type::Map { key, value, .. } => (key.order_free_hash(), value.order_free_hash()).hash(&mut hasher),
            Type::FixedArray(ts) => ts.iter().for_each(|t| t.order_free_hash().hash(&mut hasher)),
            Type::Named(n) | Type::StrLit(n) => n.hash(&mut hasher),
            Type::IntLit(n) => n.hash(&mut hasher),
            _ => {}
        }
        hasher.finish()
    }

    /// Structural equality that also respects physical layout: a nested object that is packed on one
    /// side and not on the other is NOT equal.
    pub fn layout_eq(&self, other: &Type) -> bool {
        match (self, other) {
            // A record union is spelled by name, written out or nested, all of one tagged slot.
            _ if self != other && self.is_boxed_record_union() && self.is_same_type(other) => {
                true
            }
            // An alias of a union holds what the union written out holds.
            (Type::Named(n), written @ Type::Union(_)) | (written @ Type::Union(_), Type::Named(n))
                if Type::alias_body(n).is_some_and(|body| matches!(body, Type::Union(_)) && body.layout_eq(written)) =>
            {
                true
            }
            (Type::Named(n), Type::Object { name: Some(m), fields, .. })
            | (Type::Object { name: Some(m), fields, .. }, Type::Named(n))
                if n == m && Type::is_declared_layout(m, fields) => true,
            (Type::Object { fields: fa, .. }, Type::Object { fields: fb, .. }) => {
                let (pa, pb) = (Type::sealed_fields(self).is_some(), Type::sealed_fields(other).is_some());
                if pa != pb {
                    return false;
                }
                if pa { Type::same_layout(fa, fb) } else { self == other }
            }
            (Type::Array(a), Type::Array(b))
            | (Type::Iterator(a), Type::Iterator(b))
            | (Type::Shared(a), Type::Shared(b))
            | (Type::Stream(a), Type::Stream(b))
            | (Type::Promise(a), Type::Promise(b)) => a.layout_eq(b),
            (Type::Map { key: ka, value: va, .. }, Type::Map { key: kb, value: vb, .. }) => ka == kb && va.layout_eq(vb),
            (Type::Union(_), Type::Union(_)) => Type::union_members_match(self, other, |x, y| x.layout_eq(y)),
            (Type::FixedArray(a), Type::FixedArray(b)) => a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.layout_eq(y)),
            _ => self == other,
        }
    }

    /// Whether a value of type `have` goes into a record field of this type as it is: the same type,
    /// a member of this union (a recursive record by its name), or a record the union holds by pointer.
    pub fn stores_as_is(&self, have: &Type) -> bool {
        let Type::Union(members) = self else { return self == have };
        let recursive = matches!(have, Type::Object { name: Some(name), sealed: true, .. }
            if members.iter().any(|m| matches!(m, Type::Named(n) if n == name)));
        recursive || self == have || members.contains(have) || self.union_keeps_record_packed(have)
    }

    /// KEEP-PACKED-INTO-UNION gate: `true` iff a SEALED record of type `from` stored into a slot of this
    /// union is boxed BY POINTER (`lin_box_record`, TAG_RECORD), shared, instead of being copied into a
    /// map: a member is the record's own type, or the union has a record member and no member may ever
    /// see the record as a map of its own (see [`Self::never_detaches`]). Where a member other than the
    /// record's own does read it as a map, that read is a copy and is marked read-only. How a record
    /// member types a field does not matter: a write through it that the record's own field cannot hold
    /// faults.
    /// Shared by codegen (the boxing decision) and the escape analysis (a record boxed by pointer
    /// escapes with the box), so the two can never disagree.
    pub fn union_keeps_record_packed(&self, from: &Type) -> bool {
        let Type::Union(variants) = self else { return false };
        let Some(fields) = Type::sealed_fields(from) else { return false };
        !Type::sum_type_eligible(self)
            && (variants.iter().any(|v| Type::sealed_fields(v).is_some_and(|own| Type::same_layout(own, fields)))
                || variants.iter().any(|v| Type::sealed_fields(v).is_some())
                    && variants.iter().all(|v| v.never_detaches(fields)))
    }

    /// Whether this type holds a union that shares a record by pointer although some member reads it
    /// as a map, so such a read is a copy.
    pub fn shares_a_record_beside_a_map(&self) -> bool {
        match self {
            Type::Union(ms) => {
                !Type::sum_type_eligible(self)
                    && ms.iter().filter_map(Type::sealed_fields).any(|own| !ms.iter().all(|m| m.never_detaches(own)))
                    || ms.iter().any(Type::shares_a_record_beside_a_map)
            }
            Type::Array(t) | Type::Map { value: t, .. } | Type::Iterator(t) | Type::Shared(t) | Type::Promise(t) | Type::Stream(t) => {
                t.shares_a_record_beside_a_map()
            }
            Type::FixedArray(ts) => ts.iter().any(Type::shares_a_record_beside_a_map),
            Type::Object { fields, .. } => fields.values().any(Type::shares_a_record_beside_a_map),
            _ => false,
        }
    }

    /// Whether a union member of this type can never turn a packed record of `fields` into a separate
    /// map. Narrowing to a record member keeps the record, and scalars, lists, functions and handles
    /// are never a record. A string-keyed map takes any record whose values fit and grows keys a
    /// packed record cannot. An open record does whenever the record could
    /// be taken for it.
    pub fn never_detaches(&self, fields: &IndexMap<String, Type>) -> bool {
        match self {
            Type::Object { .. } if Type::sealed_fields(self).is_some() => true,
            Type::Object { fields: member, .. } => !Type::record_may_be(fields, member),
            Type::Map { key, .. } => key.is_integer(),
            Type::Bool | Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64
            | Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::UInt64
            | Type::Float32 | Type::Float64 | Type::IntLit(_)
            | Type::Str | Type::StrLit(_) | Type::Null
            | Type::Array(_) | Type::FixedArray(_) | Type::Iterator(_) | Type::Function { .. }
            | Type::Shared(_) | Type::Stream(_) | Type::Promise(_) | Type::Opaque(..) => true,
            _ => false,
        }
    }

    /// Whether a record of exactly `fields` could be narrowed to the open record `member`. A member
    /// with literal fields is picked out by any one of them alone (`u["type"] == "error"`), so the
    /// record must be able to hold one; otherwise it must be able to hold every field.
    fn record_may_be(fields: &IndexMap<String, Type>, member: &IndexMap<String, Type>) -> bool {
        let mut literals = member.iter().filter(|(_, t)| matches!(t, Type::StrLit(_) | Type::IntLit(_))).peekable();
        if literals.peek().is_some() {
            return literals.any(|(k, lit)| fields.get(k).is_some_and(|t| t.may_overlap(lit)));
        }
        Type::record_has_every_field(fields, member)
    }

    /// Whether a record of exactly `fields` could hold a value for every field of `member`.
    fn record_has_every_field(fields: &IndexMap<String, Type>, member: &IndexMap<String, Type>) -> bool {
        member.iter().all(|(k, want)| match fields.get(k) {
            Some(have) => have.may_overlap(want),
            None => want.may_overlap(&Type::Null),
        })
    }

    /// Whether some value could be of both types. `true` unless their kinds or literals differ.
    pub fn may_overlap(&self, other: &Type) -> bool {
        match (self, other) {
            (Type::Union(vs), _) => vs.iter().any(|v| v.may_overlap(other)),
            (_, Type::Union(vs)) => vs.iter().any(|v| self.may_overlap(v)),
            (Type::TypeVar(_) | Type::Named(_), _) | (_, Type::TypeVar(_) | Type::Named(_)) => true,
            (Type::StrLit(a), Type::StrLit(b)) => a == b,
            (Type::IntLit(a), Type::IntLit(b)) => a == b,
            (Type::Str | Type::StrLit(_), Type::Str | Type::StrLit(_)) => true,
            (Type::Object { .. } | Type::Map { .. }, Type::Object { .. } | Type::Map { .. }) => true,
            (Type::Array(_) | Type::FixedArray(_), Type::Array(_) | Type::FixedArray(_)) => true,
            (a, b) if a.is_integer() || matches!(a, Type::IntLit(_)) => b.is_integer() || matches!(b, Type::IntLit(_)),
            (Type::Float32 | Type::Float64, Type::Float32 | Type::Float64) => true,
            (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
        }
    }

    /// THE sealed-record gate. `Some(fields)` iff `ty` is a `Type::Object { sealed: true }` whose
    /// fields are all sealed-eligible. FAIL SAFE: `None` → boxed path.
    pub fn sealed_fields(ty: &Type) -> Option<&IndexMap<String, Type>> {
        match ty {
            Type::Object { fields, sealed: true, .. }
                if !fields.is_empty() && Type::sealable_record_fields(fields) =>
            {
                Some(fields)
            }
            _ => None,
        }
    }

    /// Whether a record of these fields is held as a record. A field holding a record of a recursive
    /// union makes it one only when the record is itself a member of such a union: any other record
    /// holding the union is a map, as the union's own records were.
    pub fn sealable_record_fields(fields: &IndexMap<String, Type>) -> bool {
        let key = (Type::fields_fingerprint(fields), MAP_RULES.with(|r| r.get()));
        memoised(&SEALABLE_FIELDS_MEMO, key, || {
            fields.values().all(Type::is_sealed_field)
                && (MAP_RULES.with(|r| r.get())
                    || Type::by_map_layout_rules(|| fields.values().all(Type::is_sealed_field))
                    || Type::is_record_union_member(fields))
        })
    }

    /// Whether a value of `ty` is a record only because it belongs to a recursive union: any other
    /// container of it holds it as it holds a map, by reference.
    pub fn is_record_by_union_membership(ty: &Type) -> bool {
        Type::sealed_fields(ty).is_some() && Type::by_map_layout_rules(|| Type::sealed_fields(ty).is_none())
    }

    pub(crate) fn is_record_union_member(fields: &IndexMap<String, Type>) -> bool {
        if MEMBER_UNIONS.with(|m| m.borrow().is_empty()) {
            return false;
        }
        fn names(fields: &IndexMap<String, Type>) -> Vec<String> {
            let mut names: Vec<String> = fields.keys().cloned().collect();
            names.sort_unstable();
            names
        }
        fn identity(fields: &IndexMap<String, Type>) -> u64 {
            Type::object(fields.clone()).with_literal_union_fields_widened().identity()
        }
        // Each record of a member union, by its field names: its identity and its union's name.
        let members = memoised_while(&DECLARATION_GENERATION, &MEMBER_RECORDS_MEMO, (), || {
            let unions: Vec<(String, Type)> =
                MEMBER_UNIONS.with(|m| m.borrow().iter().map(|(n, u)| (n.clone(), u.clone())).collect());
            let mut members: std::collections::HashMap<Vec<String>, Vec<(u64, String)>> = Default::default();
            for (name, union) in unions {
                let (mut records, mut null) = (Vec::new(), false);
                union.union_records(&mut Vec::new(), &mut records, &mut null);
                for record in &records {
                    if let Type::Object { fields, .. } = record {
                        members.entry(names(fields)).or_default().push((identity(fields), name.clone()));
                    }
                }
            }
            std::rc::Rc::new(members)
        });
        let Some(candidates) = members.get(&names(fields)) else { return false };
        let id = identity(fields);
        id != 0
            && candidates
                .iter()
                .any(|(other, name)| *other == id && (!Type::is_sum_alias_name(name) || Type::is_record_union_name(name)))
    }

    /// Record the recursive union of records declared as `name`, before any record is asked whether it
    /// can be sealed. Returns whether `ty` is one.
    pub(crate) fn register_member_union(name: &str, ty: &Type) -> bool {
        let Type::Union(members) = ty else { return false };
        if members.iter().filter(|m| !matches!(m, Type::Null)).count() < 2 || !Type::mentions_named(ty, name) {
            return false;
        }
        bump_alias_generation();
        DECLARATION_GENERATION.with(|g| g.set(g.get() + 1));
        MEMBER_UNIONS.with(|m| m.borrow_mut().insert(name.to_string(), ty.clone()));
        true
    }

    /// #249: a nested-array coerce `X[][] -> S[][]` (`inner_from = X[]`, `inner_to = S[]`) where `S` is
    /// an eligible SUM is a plain pointer pass-through when the source is already a TYPED array
    /// (e.g. a generic combinator's `chunk` result): sum values live boxed inside arrays, so no
    /// element-wise sealed re-projection exists to rebuild. An `AnyVal` source (`AnyVal[]`)
    /// keeps the element-wise rebuild. Shared by codegen's `compile_ir_coerce` and the lowerer's
    /// `nested_sealed_repr_change` so the two gates cannot drift.
    pub fn nested_sum_array_passthrough(inner_from: &Type, inner_to: &Type) -> bool {
        // An element is a typed (non-AnyVal) source view: a concrete type or a generic placeholder
        // `TypeVar(n)`, never the `AnyVal` wildcard or a bare union.
        fn typed(t: &Type) -> bool {
            !t.is_any_val() && !matches!(t, Type::Union(_))
        }
        if Type::same_child_storage(inner_from, inner_to) {
            return true;
        }
        match (inner_from, inner_to) {
            (Type::Array(ef), Type::Array(et)) => Type::sum_type_eligible(et) && typed(ef),
            (Type::FixedArray(fs), Type::FixedArray(ts)) => {
                fs.len() == ts.len()
                    && ts.iter().all(Type::sum_type_eligible)
                    && fs.iter().all(typed)
            }
            _ => false,
        }
    }

    /// Whether `a` and `b` differ only in how they spell a recursive sum's child: the alias reference
    /// or the sum itself, at any depth of lists, tuples and maps. Both are stored the same way, so a
    /// value passes between them as it is.
    pub fn same_child_storage(a: &Type, b: &Type) -> bool {
        match (a, b) {
            (Type::Named(n), other) | (other, Type::Named(n)) => {
                a == b || Type::unique_sum_alias_body(n).is_some_and(|body| Type::same_sum_tags(&body, other))
            }
            (Type::Array(x), Type::Array(y)) => Type::same_child_storage(x, y),
            (Type::FixedArray(xs), Type::FixedArray(ys)) => {
                xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| Type::same_child_storage(x, y))
            }
            (Type::Union(_), Type::Union(_)) => Type::union_members_match(a, b, Type::same_child_storage),
            (Type::Map { value: x, .. }, Type::Map { value: y, .. }) => Type::same_child_storage(x, y),
            _ => a == b,
        }
    }

    /// THE sealed-record-ARRAY gate. `Some(elem_fields)` iff `ty` is `Array(elem)` whose element
    /// is a sealed record with all fields packable ([`Type::packed_sealed_elem`]). FAIL SAFE: `None`
    /// → boxed/flat array path.
    pub fn sealed_array_elem(ty: &Type) -> Option<&IndexMap<String, Type>> {
        match ty {
            Type::Array(e) => Type::packed_sealed_elem(e),
            _ => None,
        }
    }

    /// Whether `name` is a registered sealed record with one layout.
    fn is_sealed_record_name(name: &str) -> bool {
        Type::record_layouts(name).len() == 1
    }

    /// The element half of the sealed-record-array gate: `Some(fields)` iff `elem` is a sealed
    /// record every field of which can be a packed array row. The monomorphizer's boxed-fallback
    /// routing (`mentions_sealed`) asks the same question, so it calls this too.
    ///
    /// A nullable field that names a record (`next: T | Null`, the cycle-breaking `Named` form) packs
    /// like the same field written out, whichever record it names and however deep in the element it
    /// is: the array's named descriptor points that row at the named record's descriptor, or back at
    /// itself.
    ///
    /// That is decided by the registry, never by the element's `name`: the monomorphizer (and other
    /// type rebuilds) drop an Object's `name`, so `Tree[]` at a call site and the same type inside
    /// `first<T>` specialized at `Tree` must classify alike (#555).
    pub fn packed_sealed_elem(elem: &Type) -> Option<&IndexMap<String, Type>> {
        let fields = Type::sealed_fields(elem)?;
        if fields.values().all(Type::is_sealed_array_field_packable) {
            Some(fields)
        } else {
            None
        }
    }

    /// The UNIQUE recursive self-reference name of a candidate sum union (`None` if absent or
    /// ambiguous — mutual recursion → boxed, fail-safe).
    pub fn sum_recursive_self_name(ty: &Type) -> Option<String> {
        let variants = match ty {
            Type::Union(vs) => vs,
            _ => return None,
        };
        let mut names: std::collections::HashSet<String> = std::collections::HashSet::new();
        for v in variants {
            if let Type::Object { fields, .. } = v {
                for fty in fields.values() {
                    if let Type::Named(n) = fty {
                        names.insert(n.clone());
                    }
                    // A nullable self-reference (`E | Null`) also names the recursive alias (a
                    // nullable child slot, PERFORMANCE.md § Nullable sum children) — unless `n` is a variant record's OWN alias
                    // (`type B = { "k": "b", "c": B | Null }` inside `E = A | B`): that is a
                    // nullable RECORD field (PERFORMANCE.md § Nullable record fields in sums), not a reference to the sum.
                    if let Type::Union(ms) = fty {
                        if ms.len() == 2 && ms.iter().any(|m| matches!(m, Type::Null)) {
                            if let Some(Type::Named(n)) = ms.iter().find(|m| matches!(m, Type::Named(_))) {
                                if !Type::record_alias_is_variant(n, fields) {
                                    names.insert(n.clone());
                                }
                            }
                        }
                    }
                }
            }
        }
        if names.len() == 1 { names.into_iter().next() } else { None }
    }

    /// A 128-bit key for this exact form, including what `PartialEq` ignores.
    pub(crate) fn fingerprint(&self) -> u128 {
        let mut f = Fingerprint(0, 1);
        f.ty(self);
        (u128::from(f.0) << 64) | u128::from(f.1)
    }

    /// [`Self::fingerprint`] for the fields of a record.
    fn fields_fingerprint(fields: &IndexMap<String, Type>) -> u128 {
        let mut f = Fingerprint(0, 1);
        f.word(fields.len() as u64);
        for (name, ty) in fields {
            f.text(name);
            f.ty(ty);
        }
        (u128::from(f.0) << 64) | u128::from(f.1)
    }

    /// THE Stage-1 sum-type gate. Returns the discriminant key iff `ty` is a `Type::Union` of 2+
    /// variants sharing a distinct `StrLit` discriminant and all other fields are sealed-eligible
    /// or a recursive self-child. Any violation → `None` → boxed union (fail-safe).
    pub fn sum_type_discriminant(ty: &Type) -> Option<String> {
        let Type::Union(variants) = ty else { return None };
        // Only a union of two or more non-empty records can be a sum; most unions asked about are `T | Null`.
        if variants.len() < 2 || !variants.iter().all(|v| matches!(v, Type::Object { fields, .. } if !fields.is_empty())) {
            return None;
        }
        Type::by_map_layout_rules(|| Type::sum_type_discriminant_memoised(ty))
    }

    /// Runs `f` with the records of a recursive union counted as unsealable, as though each were a map.
    /// Which unions are sums, and which records a conversion copies, do not depend on those records
    /// being held as records.
    pub fn by_map_layout_rules<R>(f: impl FnOnce() -> R) -> R {
        struct Restore(bool);
        impl Drop for Restore {
            fn drop(&mut self) {
                MAP_RULES.with(|r| r.set(self.0));
            }
        }
        let _restore = Restore(MAP_RULES.with(|r| r.replace(true)));
        f()
    }

    fn sum_type_discriminant_memoised(ty: &Type) -> Option<String> {
        memoised(&SUM_DISCRIMINANT_MEMO, ty.fingerprint(), || Type::sum_type_discriminant_uncached(ty))
    }

    fn sum_type_discriminant_uncached(ty: &Type) -> Option<String> {
        #[cfg(test)]
        UNCACHED_DISCRIMINANT_RUNS.with(|c| c.set(c.get() + 1));
        let variants = match ty {
            Type::Union(vs) => vs,
            _ => return None,
        };
        if variants.len() < 2 {
            return None;
        }
        let self_name = Type::sum_recursive_self_name(ty);
        let mut recs: Vec<&IndexMap<String, Type>> = Vec::with_capacity(variants.len());
        for v in variants {
            // The built-in `Error` is a structural alias that may carry extra fields (a decode
            // error's `"path"`), so it is never a packed sum variant, even though its `"type"` tag
            // is a literal (ADR-030): `T | Error` over a tagged sum `T` stays a boxed union. A user
            // record with the same shape is sealed (the built-in alias is not) and is a normal variant.
            if let Type::Object {
                fields,
                sealed: false,
                ..
            } = v
            {
                if fields.len() == 2
                    && fields.get("type") == Some(&Type::StrLit("error".to_string()))
                    && fields.get("message") == Some(&Type::Str)
                {
                    return None;
                }
            }
            match v {
                Type::Object { fields, .. } if !fields.is_empty() => recs.push(fields),
                _ => return None,
            }
        }
        let first = recs[0];
        'keys: for (key, kty) in first.iter() {
            if !matches!(kty, Type::StrLit(_)) {
                continue;
            }
            let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
            for rec in &recs {
                match rec.get(key) {
                    Some(Type::StrLit(s)) => {
                        if !seen.insert(s.clone()) {
                            continue 'keys;
                        }
                    }
                    _ => continue 'keys,
                }
            }
            for rec in &recs {
                for (fk, fty) in rec.iter() {
                    if fk == key {
                        continue;
                    }
                    if matches!(fty, Type::StrLit(_)) {
                        return None;
                    }
                    let is_recursive_child = self_name
                        .as_deref()
                        .is_some_and(|n| matches!(fty, Type::Named(name) if name == n));
                    // A nullable self-reference (`E | Null`, `E` = this sum) is NOT a sealed record
                    // field even though `is_sealed_heap_field` accepts any `Named | Null`: the child
                    // is itself a SUM, so a raw nullable sealed-record slot would be misread (PERFORMANCE.md § Nullable records).
                    // The same holds for ANY nullable-record field (`P | Null`): the SumNode
                    // descriptor/construct/materialize paths only know `*SumNode` children and
                    // non-null heap fields, so a nullable-record slot inside a SumNode variant
                    // built garbage / crashed. Such a sum falls back to the boxed union.
                    //
                    // EXCEPTION (PERFORMANCE.md § Nullable sum children, issue #87 stage 2): a nullable self-reference whose `Named(n)`
                    // provably names THIS sum — `n` is a resolved sum alias registered with exactly
                    // this union's discriminant list — is a NULLABLE CHILD SLOT (a raw `*SumNode` or
                    // null). A `Named(n) | Null` whose `n` is a variant record's own alias
                    // (`type B = { "k": "b", "c": B | Null }`) is not, and still goes boxed. The
                    // registry check itself is the one every recursive sum passes below (#163).
                    if self_name.as_deref().is_some_and(|n| Type::is_nullable_named(fty, n)) {
                        continue;
                    }
                    // PERFORMANCE.md § Nullable record fields in sums (issue #87 stage 3): a NULLABLE RECORD field (`P | Null`, `P` a
                    // sealed record — resolved, or the `Named(n) | Null` self-reference of a
                    // variant record's own alias) is a raw nullable sealed pointer slot
                    // (`KIND_SEALED`, null-safe in every runtime walk). A `Named(n) | Null` is only
                    // taken for a record when `n` is a registered sealed RECORD alias: any other
                    // name (a sub-union alias on the expansion path, a mutually recursive sum)
                    // keeps the sum boxed (fail-safe).
                    if let Some(n) = Type::nullable_named_name(fty) {
                        // ... and only when `n` is THIS variant's own record (the same ordered
                        // fields as a record registered under `n`): a bare name is no identity
                        // (another module's, or the stdlib's, `Duration` record must not turn a
                        // `Duration | Null` sum child into a record slot), and codegen resolves
                        // the slot's record as the enclosing variant itself.
                        if !Type::record_alias_is_variant(&n, rec) {
                            return None;
                        }
                        continue;
                    }
                    if !fty.is_sealed_field_legacy() && !is_recursive_child && !(sum_tagged_fields_enabled() && fty.is_sealed_tagged_field() && !fty.mentions_any_val() && !fty.mentions_generic_or_named()) {
                        return None;
                    }
                }
            }
            // A tagged field name shared by several variants must have one type: an un-narrowed read by
            // name (`is { "v": v }`) takes the first carrier's slot layout for all of them.
            let mut shared: std::collections::HashMap<&str, &Type> = std::collections::HashMap::new();
            for rec in &recs {
                for (fk, fty) in rec.iter() {
                    if fk == key {
                        continue;
                    }
                    if let Some(prev) = shared.insert(fk.as_str(), fty) {
                        if sum_tagged_fields_enabled() && prev != fty && (prev.is_sealed_tagged_field() || fty.is_sealed_tagged_field()) {
                            return None;
                        }
                    }
                }
            }
            // #163: a RECURSIVE sum is only a SumNode sum when its `Named(n)` children provably
            // name a registered sum: `n` is a sum alias registered with exactly this discriminant
            // list and node layout, or this union is a sub-union / reordering of one
            // (`type Op = Neg | Add` of `Ex = Num | Neg | Add`, `sum_layout_root`). Every SumNode
            // helper takes a `Named(n)` child to be a node of that registered sum, and a sub-union
            // is laid out as a node of its root sum, so its children are read correctly. A union
            // whose variants are not all in one registered sum stays a BOXED union. The alias's own
            // registration (`register_sum_alias`) registers the candidate before asking the gate.
            if let Some(n) = self_name.as_deref() {
                let tags: Option<Vec<String>> = recs
                    .iter()
                    .map(|r| match r.get(key) {
                        Some(Type::StrLit(s)) => Some(s.clone()),
                        _ => None,
                    })
                    .collect();
                if !tags.is_some_and(|t| Type::sum_alias_matches(n, &t, ty)) && Type::sum_layout_root(ty).is_none() {
                    return None;
                }
            }
            return Some(key.clone());
        }
        None
    }

    /// The `n` of a field type that is exactly `Named(n) | Null` (either member order).
    pub fn nullable_named_name(ty: &Type) -> Option<String> {
        Type::nullable_named_str(ty).map(str::to_string)
    }

    /// [`Type::nullable_named_name`] without the copy.
    pub fn nullable_named_str(ty: &Type) -> Option<&str> {
        let Type::Union(ms) = ty else { return None };
        if ms.len() != 2 || !ms.iter().any(|m| matches!(m, Type::Null)) {
            return None;
        }
        ms.iter().find_map(|m| if let Type::Named(n) = m { Some(n.as_str()) } else { None })
    }

    /// Record a resolved non-generic type alias whose body is a SEALED RECORD (PERFORMANCE.md § Nullable record fields in sums). The sum
    /// gate reads this to tell a variant record's own nullable self-reference (`B | Null` inside
    /// `type B = { "k": "b", "c": B | Null }`) from a nullable sum child. Returns true when `name`
    /// is (now) registered.
    pub fn register_record_alias(name: &str, ty: &Type) -> bool {
        if !matches!(ty, Type::Object { .. }) || Type::sealed_fields(ty).is_none() {
            return false;
        }
        Type::insert_record_alias(name, ty);
        true
    }

    fn insert_record_alias(name: &str, ty: &Type) {
        let Type::Object { fields, .. } = ty else { return };
        bump_alias_generation();
        RECORD_ALIASES.with(|m| {
            let mut m = m.borrow_mut();
            let v = m.entry(name.to_string()).or_default();
            if !v.iter().any(|f| Type::same_record_fields(f, fields)) {
                v.push(fields.clone().into());
            }
        });
    }

    /// Puts the record registry, which recursive record layouts are resolved through, into the spelling
    /// the typed IR is lowered in. To be called once nothing is left to check: the checker resolves
    /// declarations with their literal types.
    pub fn respell_record_registry(spell: impl Fn(&Type) -> Type) {
        bump_alias_generation();
        // Spelling a type reads the registries, so none is held while it runs.
        let mut registry = RECORD_ALIASES.with(|m| m.borrow().clone());
        for layouts in registry.values_mut() {
            let mut respelt: Vec<IndexMap<String, Type>> = Vec::new();
            for fields in layouts.drain(..) {
                let fields = fields.into_iter().map(|(name, ty)| (name, spell(&ty))).collect();
                if !respelt.iter().any(|f| Type::same_record_fields(f, &fields)) {
                    respelt.push(fields);
                }
            }
            *layouts = respelt;
        }
        RECORD_ALIASES.with(|m| *m.borrow_mut() = registry);
    }

    /// Same field names, each field the same type.
    fn same_record_fields(a: &IndexMap<String, Type>, b: &IndexMap<String, Type>) -> bool {
        a == b
    }

    /// True iff a sealed record alias `name` was registered with exactly the fields `variant`
    /// has (ordered names and types) — i.e. `Named(name)` inside that variant names the variant's
    /// own record (PERFORMANCE.md § Nullable record fields in sums). Layout-keyed, never a bare-name lookup.
    /// The record fields behind a raw nullable-record type: the inline `{..} | Null` form, or the
    /// self-recursive `Named(n) | Null` form when `n` is a registered sealed record alias with one
    /// layout (`register_record_alias`; restored for cached modules). The ONE resolver codegen and the
    /// lowering passes share, so a `Named | Null` crossing is classified the same way on both sides
    /// (#495).
    pub fn nullable_record_fields(ty: &Type) -> Option<IndexMap<String, Type>> {
        if let Some(f) = Type::nullable_sealed_record(ty) {
            return Some(f.clone());
        }
        if !crate::classify::is_named_nullable_union(ty) {
            return None;
        }
        let Type::Union(ms) = ty else { return None };
        let n = ms.iter().find_map(|m| if let Type::Named(n) = m { Some(n) } else { None })?;
        Type::named_record_fields(n)
    }

    /// Whether this is a record type that reaches its own name again, or that or `Null`.
    pub fn is_self_referencing_record(&self) -> bool {
        fn mentions(ty: &Type, name: &str) -> bool {
            match ty {
                Type::Named(n) => n == name,
                Type::Union(ts) | Type::FixedArray(ts) => ts.iter().any(|t| mentions(t, name)),
                Type::Array(t) | Type::Map { value: t, .. } => mentions(t, name),
                Type::Object { fields, .. } => fields.values().any(|t| mentions(t, name)),
                _ => false,
            }
        }
        match self {
            Type::Named(name) => Type::named_record_fields(name).is_some_and(|fields| fields.values().any(|t| mentions(t, name))),
            Type::Object { fields, name: Some(name), .. } => fields.values().any(|t| mentions(t, name)),
            Type::Union(members) => {
                let mut records = members.iter().filter(|m| !matches!(m, Type::Null));
                records.next().is_some_and(Type::is_self_referencing_record) && records.next().is_none()
            }
            _ => false,
        }
    }

    /// The fields of the sealed record alias `name` when it was registered with ONE layout
    /// (`register_record_alias`): the record a bare `Named(name)` reference (a recursive record's
    /// cycle-breaking self-reference) stands for.
    pub fn named_record_fields(name: &str) -> Option<IndexMap<String, Type>> {
        match Type::record_layouts(name).as_slice() {
            [only] => Some(only.clone()),
            _ => None,
        }
    }

    /// True iff `name` is a registered sealed record alias with ONE layout and that layout is
    /// `fields` (`same_layout`: ordered field names and physical slots; record names are ignored).
    pub fn record_alias_has_layout(name: &str, fields: &IndexMap<String, Type>) -> bool {
        matches!(Type::record_layouts(name).as_slice(), [only] if Type::same_layout(only, fields))
    }

    pub fn record_alias_is_variant(name: &str, variant: &IndexMap<String, Type>) -> bool {
        Type::record_layouts(name).iter().any(|f| Type::same_record_fields(f, variant))
    }

    /// True when `ty` is exactly `Named(name) | Null` (either member order).
    pub fn is_nullable_named(ty: &Type, name: &str) -> bool {
        let Type::Union(ms) = ty else { return false };
        ms.len() == 2
            && ms.iter().any(|m| matches!(m, Type::Null))
            && ms.iter().any(|m| matches!(m, Type::Named(n) if n == name))
    }

    /// [`Type::sum_type_eligible`], for the union or its nullable form.
    pub fn sum_type_or_null(ty: &Type) -> bool {
        let Type::Union(ms) = ty else { return false };
        if ms.iter().any(|m| matches!(m, Type::Null)) {
            let rest = ms.iter().filter(|m| !matches!(m, Type::Null)).cloned().collect();
            return Type::sum_type_eligible(&Type::Union(rest));
        }
        Type::sum_type_eligible(ty)
    }

    /// True when `ty` is a Stage-1-eligible unboxed sum type.
    pub fn sum_type_eligible(ty: &Type) -> bool {
        Type::sum_type_discriminant(ty).is_some()
    }

    /// A union whose one non-`Null` member is a sealed object: the only shape
    /// [`Type::nullable_sealed_record`] accepts.
    fn is_record_or_null(&self) -> bool {
        let Type::Union(variants) = self else { return false };
        let mut others = variants.iter().filter(|v| !matches!(v, Type::Null));
        matches!((others.next(), others.next()), (Some(Type::Object { sealed: true, .. }), None))
    }

    /// Stage-3 NullableRecord gate: `Some(fields)` iff `ty` is `T | Null` where `T` is a sealed
    /// record. Excludes sum types (those use the SumNode path). FAIL SAFE: `None` → boxed.
    pub fn nullable_sealed_record(ty: &Type) -> Option<&IndexMap<String, Type>> {
        if !ty.is_record_or_null() {
            return None;
        }
        let variants = match ty {
            Type::Union(vs) => vs,
            _ => return None,
        };
        if Type::sum_type_eligible(ty) {
            return None;
        }
        let mut record: Option<&IndexMap<String, Type>> = None;
        for v in variants {
            if matches!(v, Type::Null) {
                continue;
            }
            match Type::sealed_fields(v) {
                Some(f) if record.is_none() => record = Some(f),
                _ => return None,
            }
        }
        record
    }

    /// NullableSumNode gate (PERFORMANCE.md § Nullable sums): `Some(S)` iff `ty` is exactly an eligible sum type `S` plus
    /// `Null` — physically a raw `*SumNode` or null. Accepts both the flattened form the checker
    /// produces for `S | Null` (`Union([V1, …, Vn, Null])`, every `Vi` a variant record of `S`) and
    /// a nested `Union([S, Null])`. The returned `S` is the sum union in member order (the SumNode
    /// layout key). FAIL SAFE: `None` → the boxed union path.
    pub fn nullable_sum(ty: &Type) -> Option<Type> {
        let Type::Union(members) = ty else { return None };
        let nulls = members.iter().filter(|m| matches!(m, Type::Null)).count();
        if nulls != 1 {
            return None;
        }
        let rest: Vec<Type> = members.iter().filter(|m| !matches!(m, Type::Null)).cloned().collect();
        let sum = if rest.len() == 1 {
            rest[0].clone()
        } else {
            if !rest.iter().all(|m| matches!(m, Type::Object { .. })) {
                return None;
            }
            Type::Union(rest)
        };
        if Type::sum_type_eligible(&sum) { Some(sum) } else { None }
    }

    /// Record a resolved type alias whose body is an eligible sum (called by the resolver when it
    /// expands `type n = …`, and by the checker for every top-level alias). See
    /// the sum gate (`sum_type_discriminant`, #163). Returns true when the alias is (now) registered.
    pub fn register_sum_alias(name: &str, ty: &Type) -> bool {
        Type::register_union_alias(name, ty);
        // A sum with NULLABLE self-children (`Expr | Null` inside a variant, PERFORMANCE.md § Nullable sum children) is only
        // eligible once its alias is registered (the gate checks the registry to tell a nullable
        // sum child from a variant record's own nullable self-reference), so register the
        // CANDIDATE first and withdraw it if the sum turns out ineligible.
        let Some(tags) = Type::candidate_sum_tags(ty) else { return false };
        let fresh = !Type::sum_alias_matches(name, &tags, ty);
        if fresh {
            Type::insert_sum_alias(name, tags.clone(), ty.clone());
        }
        if !Type::sum_type_eligible(ty) || Type::sum_tags_of(ty).as_ref() != Some(&tags) {
        bump_alias_generation();
            if fresh {
                // Comparing layouts reads the registries, so none is held while it runs.
                let mut kept = SUM_ALIASES.with(|m| m.borrow().get(name).cloned().unwrap_or_default());
                kept.retain(|(t, u)| !(*t == tags && Type::same_sum_layout(u, ty)));
                DECLARATION_GENERATION.with(|g| g.set(g.get() + 1));
                SUM_ALIASES.with(|m| m.borrow_mut().insert(name.to_string(), kept));
            }
            return false;
        }
        true
    }

    /// True when `ty` mentions `Named(name)` anywhere (the cycle-breaking reference the resolver
    /// leaves for a recursive alias).
    pub fn mentions_named(ty: &Type, name: &str) -> bool {
        match ty {
            Type::Named(n) => n == name,
            Type::Array(t) | Type::Iterator(t) | Type::Stream(t) | Type::Shared(t) | Type::Promise(t) => {
                Type::mentions_named(t, name)
            }
            Type::FixedArray(ts) | Type::Union(ts) | Type::Opaque(_, ts) => ts.iter().any(|t| Type::mentions_named(t, name)),
            Type::Object { fields, .. } => fields.values().any(|t| Type::mentions_named(t, name)),
            Type::Map { key, value, .. } => Type::mentions_named(key, name) || Type::mentions_named(value, name),
            _ => false,
        }
    }

    /// The module-qualified identity of a `type` declaration (`Name@<module-tag>`): what a
    /// `Type::Named` cycle reference carries so two same-named types from different modules can
    /// never be confused. An empty `tag` (tag-less checkers: unit tests, the LSP) yields the bare name.
    pub fn decl_id(name: &str, tag: &str) -> String {
        if tag.is_empty() { name.to_string() } else { format!("{name}@{tag}") }
    }

    /// The identity tag of a module, from its RESOLVED identity (stage 3): `rel_path` is the
    /// module's path relative to the project root (`std/io` for the embedded stdlib), `/`-separated.
    /// A function of where the module is, not of its text, so comment edits do not move declaration
    /// ids, two modules with identical source at different paths never collide, and the result is
    /// the same on every machine and in every build of the same tree.
    pub fn module_tag_for(rel_path: &str) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(rel_path.as_bytes()).iter().take(6).map(|b| format!("{b:02x}")).collect()
    }

    /// `identity` (a canonical absolute path, or a stdlib `std/...` path) relative to `root`, using
    /// `..` segments when it is outside; `/`-separated so it is platform independent.
    pub fn rel_module_path(identity: &str, root: &std::path::Path) -> String {
        if identity.starts_with("std/") || !std::path::Path::new(identity).is_absolute() {
            return identity.to_string();
        }
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let target: Vec<_> = std::path::Path::new(identity).components().collect();
        let base: Vec<_> = root.components().collect();
        let common = target.iter().zip(base.iter()).take_while(|(a, b)| a == b).count();
        let mut parts: Vec<String> = Vec::new();
        for _ in common..base.len() {
            parts.push("..".to_string());
        }
        for c in &target[common..] {
            parts.push(c.as_os_str().to_string_lossy().to_string());
        }
        parts.join("/")
    }

    /// Record a declared opaque type id (`Name@<tag>`) so `Display` can qualify it when another
    /// opaque type with the same source name (from a different module) is also in play.
    pub fn register_opaque_id(id: &str) {
        bump_alias_generation();
        OPAQUE_IDS.with(|m| {
            m.borrow_mut().entry(Type::decl_display_name(id).to_string()).or_default().insert(id.to_string());
        });
    }

    /// Register every opaque type id reachable inside `self` (see [`Type::register_opaque_id`]). A module loaded from
    /// `.lin-cache` never re-resolves its `type Name = opaque` declarations, so the display registry would otherwise miss
    /// its opaque ids and a diagnostic mixing it with a freshly checked same-named opaque type would print "Handle vs
    /// Handle" (#466).
    pub fn register_opaque_ids_in(&self) {
        match self {
            Type::Opaque(id, args) => {
                Type::register_opaque_id(id);
                args.iter().for_each(|t| t.register_opaque_ids_in());
            }
            Type::Array(inner) | Type::Iterator(inner) | Type::Stream(inner) | Type::Shared(inner) | Type::Promise(inner) => {
                inner.register_opaque_ids_in()
            }
            Type::FixedArray(elems) | Type::Union(elems) => elems.iter().for_each(|t| t.register_opaque_ids_in()),
            Type::Object { fields, .. } => fields.values().for_each(|t| t.register_opaque_ids_in()),
            Type::Map { key, value, .. } => {
                key.register_opaque_ids_in();
                value.register_opaque_ids_in();
            }
            Type::Function { params, ret, .. } => {
                params.iter().for_each(|t| t.register_opaque_ids_in());
                ret.register_opaque_ids_in();
            }
            _ => {}
        }
    }

    /// How an opaque type prints: the bare name, or `Name@<tag>` when two distinct opaque types
    /// share that name (so a diagnostic never says "Handle vs Handle").
    fn opaque_display(id: &str) -> String {
        let name = Type::decl_display_name(id);
        let ambiguous = OPAQUE_IDS.with(|m| m.borrow().get(name).is_some_and(|s| s.len() > 1));
        if ambiguous { id.to_string() } else { name.to_string() }
    }

    /// The source-level name of a declaration id (`Node@1a2b` -> `Node`), for diagnostics.
    pub fn decl_display_name(id: &str) -> &str {
        id.split_once('@').map_or(id, |(n, _)| n)
    }

    /// The eligible sum registered under the declaration id `name`, when exactly one layout is
    /// (an ambiguous or unregistered name yields `None`). Used to resolve the `Named(name)` element
    /// of a recursive sum's own `S[]` field (#736).
    pub fn unique_sum_alias_body(name: &str) -> Option<Type> {
        if !Type::is_sum_alias_name(name) {
            return None;
        }
        SUM_ALIASES.with(|m| {
            let m = m.borrow();
            match m.get(name).map(|v| v.as_slice()) {
                Some([(_, body)]) if Type::sum_type_eligible(body) => Some(body.clone()),
                _ => None,
            }
        })
    }

    /// True iff a `Named(name) | Null` slot names a UNION (a sum or other multi-variant union), not a
    /// raw sealed-record pointer (#224). `Named(n)` only ever arises as the cycle-breaking reference
    /// INSIDE alias `n`'s own expansion, so the check is structural, never a bare-name lookup: some
    /// registered expansion under `name` must be a recursive union that mentions `Named(name)`, and no
    /// SELF-REFERENTIAL sealed-record layout may be registered under the same name (an unrelated
    /// module's recursive record `name` would make the reference ambiguous — then the old record
    /// reading stands). A non-recursive same-named record (`std/datetime`'s `Duration`) can never
    /// produce `Named("Duration")`, so it neither matches nor conflicts.
    pub fn is_sum_alias_name(name: &str) -> bool {
        // (`name` is a declaration id; see `decl_id`.)
        let union_hit = UNION_ALIASES.with(|m| m.borrow().get(name).is_some_and(|v| !v.is_empty()))
            || SUM_ALIASES.with(|m| {
                m.borrow().get(name).is_some_and(|v| v.iter().any(|(_, u)| Type::mentions_named(u, name)))
            });
        union_hit
            && !Type::record_layouts(name).iter().any(|f| f.values().any(|t| Type::mentions_named(t, name)))
    }

    /// Record that the declaration `name` is of a record type, sealable or not.
    pub fn register_record_name(name: &str) -> bool {
        let added = RECORD_NAMES.with(|m| m.borrow_mut().insert(name.to_string()));
        if added {
            bump_alias_generation();
        }
        added
    }

    fn is_record_name(name: &str) -> bool {
        RECORD_NAMES.with(|m| m.borrow().contains(name))
    }

    /// `Named(name) | Null` is a boxed union, not a record pointer: `name` is a sum or union, or a
    /// record that cannot be sealed.
    pub fn is_boxed_alias_name(name: &str) -> bool {
        let boxed = if MAP_RULES.with(|r| r.get()) { &MAP_BOXED_RECORDS } else { &BOXED_RECORDS };
        Type::is_sum_alias_name(name) || boxed.with(|m| m.borrow().contains(name))
    }

    /// The registered layouts of the record `name`: none where sums are decided and it is boxed there.
    fn record_layouts(name: &str) -> Vec<IndexMap<String, Type>> {
        if MAP_RULES.with(|r| r.get()) && MAP_BOXED_RECORDS.with(|m| m.borrow().contains(name)) {
            return Vec::new();
        }
        RECORD_ALIASES.with(|m| m.borrow().get(name).cloned()).unwrap_or_default()
    }

    /// Record every one of `records` that is unsealable by those rules, repeating until no more are:
    /// one such record makes every record that points to it unsealable. Returns those added.
    pub(crate) fn register_boxed_records_by_map_rules(records: &[(String, Type)]) -> Vec<(String, Type)> {
        Type::by_map_layout_rules(|| {
            let mut added = Vec::new();
            let mut changed = true;
            while changed {
                changed = false;
                for (id, expanded) in records {
                    if Type::sealed_fields(expanded).is_none() && Type::register_boxed_record_by_map_rules(id) {
                        added.push((id.clone(), expanded.clone()));
                        changed = true;
                    }
                }
            }
            added
        })
    }

    fn register_boxed_record_by_map_rules(name: &str) -> bool {
        bump_alias_generation();
        MAP_BOXED_RECORDS.with(|m| m.borrow_mut().insert(name.to_string()))
    }

    /// Record that the record type `name` has a field no sealed record can hold, so its values are
    /// maps wherever it is referred to by name. Returns false if that was already known.
    pub fn register_boxed_record(name: &str) -> bool {
        bump_alias_generation();
        RECORD_ALIASES.with(|m| m.borrow_mut().remove(name));
        BOXED_RECORDS.with(|m| m.borrow_mut().insert(name.to_string()))
    }

    /// Record that alias `name` expands to the RECURSIVE multi-variant union `ty` (two or more
    /// non-Null members, mentioning `Named(name)`). The expansion is stored with the name and deduped
    /// structurally. A `T | Null` alias is a nullable record and is NOT registered.
    pub fn register_union_alias(name: &str, ty: &Type) -> bool {
        let Type::Union(vs) = ty else { return false };
        if vs.iter().filter(|m| !matches!(m, Type::Null)).count() < 2 || !Type::mentions_named(ty, name) {
            return false;
        }
        bump_alias_generation();
        UNION_ALIASES.with(|m| {
            let mut m = m.borrow_mut();
            let v = m.entry(name.to_string()).or_default();
            if !v.contains(ty) {
                v.push(ty.clone());
            }
        });
        true
    }

    /// The declared recursive unions whose every variant is a member of `ty`: the ones `ty` already
    /// holds written out.
    pub fn unions_written_out_in(ty: &Type) -> Vec<String> {
        let Type::Union(members) = ty else { return Vec::new() };
        UNION_ALIASES.with(|m| {
            m.borrow()
                .iter()
                .filter(|(_, layouts)| {
                    layouts.iter().any(|u| {
                        matches!(u, Type::Union(vs) if vs.iter().all(|v| members.contains(v)))
                    })
                })
                .map(|(name, _)| name.clone())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect()
        })
    }

    /// Record an expansion of the recursive alias `name`, so that `Named(name)` can be unfolded.
    pub fn register_alias_body(name: &str, ty: &Type) {
        ALIAS_BODIES.with(|m| {
            m.borrow_mut().entry(name.to_string()).or_insert_with(|| {
                bump_alias_generation();
                DECLARATION_GENERATION.with(|g| g.set(g.get() + 1));
                ty.clone()
            });
        });
    }

    /// An expansion of the recursive alias `name`.
    pub fn alias_body(name: &str) -> Option<Type> {
        let body = ALIAS_BODIES.with(|m| m.borrow().get(name).cloned());
        if body.is_none() {
            MISSED_BODIES.with(|c| c.set(c.get() + 1));
        }
        body
    }

    fn insert_sum_alias(name: &str, tags: Vec<String>, ty: Type) {
        bump_alias_generation();
        let known = SUM_ALIASES.with(|m| m.borrow().get(name).cloned().unwrap_or_default());
        if !known.iter().any(|(t, u)| *t == tags && Type::same_sum_layout(u, &ty)) {
            DECLARATION_GENERATION.with(|g| g.set(g.get() + 1));
            SUM_ALIASES.with(|m| m.borrow_mut().entry(name.to_string()).or_default().push((tags, ty)));
        }
    }

    /// True iff a sum alias `name` was registered with the discriminant list `tags` AND the same
    /// node layout as `sum` (PERFORMANCE.md § Nullable sum children): two modules may each define an `Expr`, so a bare
    /// name is not an identity — the registered union must have `sum`'s variants, field names,
    /// field order and slot types (a recursive child matches in any expansion).
    /// True iff some sum registered under `name` has every variant of the union `sub` (same
    /// discriminant, field names and slot types): `sub` may be a sub-union narrowed out of it.
    pub fn sum_alias_has_variants_of(name: &str, sub: &Type) -> bool {
        let Type::Union(subs) = sub else { return false };
        SUM_ALIASES.with(|m| {
            m.borrow().get(name).is_some_and(|v| {
                v.iter().any(|(_, full)| {
                    let Type::Union(fvs) = full else { return false };
                    subs.iter().filter(|x| !matches!(x, Type::Null)).all(|x| {
                        fvs.iter().any(|y| {
                            Type::same_sum_layout(&Type::Union(vec![x.clone()]), &Type::Union(vec![y.clone()]))
                        })
                    })
                })
            })
        })
    }

    /// The registered sum whose node layout `ty` shares: `ty` is a sub-union of it
    /// (`Op = Neg | Add` of `Ex = Num | Neg | Add`) or the same variants in another order. Every node
    /// built for `ty` is laid out as a node of that sum (its tags, size and descriptor), so a value of
    /// `ty` is a valid value of the sum and the reverse after a match, so a conversion between them shares
    /// the node. A recursive `ty` looks among the sums its children name. `None` when `ty` is itself the
    /// registered sum, or no registered sum has all its variants.
    pub fn sum_layout_root(ty: &Type) -> Option<Type> {
        let Type::Union(subs) = ty else { return None };
        let tags = Type::candidate_sum_tags(ty)?;
        let mut names: Vec<String> = Vec::new();
        Type::collect_named(ty, &mut names);
        if names.iter().any(|n| Type::sum_alias_matches(n, &tags, ty)) {
            return None;
        }
        SUM_ALIASES.with(|m| {
            let m = m.borrow();
            let recursive = !names.is_empty();
            m.iter()
                .filter(|(n, _)| !recursive || names.contains(n))
                .flat_map(|(n, v)| v.iter().map(move |e| (n, e)))
                .filter(|(_, (_, full))| {
                    let Type::Union(fvs) = full else { return false };
                    // Without a name to tie its children to, a variant is another's only when its fields
                    // are exactly the same: `same_sum_layout` matches any child with any child.
                    subs.iter().all(|x| {
                        fvs.iter().any(|y| {
                            if recursive {
                                Type::same_sum_layout(&Type::Union(vec![x.clone()]), &Type::Union(vec![y.clone()]))
                            } else {
                                x == y && x.layout_eq(y)
                            }
                        })
                    })
                })
                // The largest sum wins; ties go to the smallest alias name, then the smallest tag
                // list, so the root never depends on registration order.
                .max_by(|(na, (ta, _)), (nb, (tb, _))| ta.len().cmp(&tb.len()).then_with(|| nb.cmp(na)).then_with(|| tb.cmp(ta)))
                .map(|(_, (_, full))| full.clone())
                .filter(|full| full != ty)
        })
    }

    /// Every `Named` reference in `ty`, at any depth, deduplicated (does not follow the names).
    fn collect_named(ty: &Type, out: &mut Vec<String>) {
        match ty {
            Type::Named(n) => {
                if !out.contains(n) {
                    out.push(n.clone());
                }
            }
            Type::Array(t) | Type::Iterator(t) | Type::Stream(t) | Type::Shared(t) | Type::Promise(t) => {
                Type::collect_named(t, out)
            }
            Type::FixedArray(ts) | Type::Union(ts) | Type::Opaque(_, ts) => ts.iter().for_each(|t| Type::collect_named(t, out)),
            Type::Object { fields, .. } => fields.values().for_each(|t| Type::collect_named(t, out)),
            Type::Map { key, value, .. } => {
                Type::collect_named(key, out);
                Type::collect_named(value, out);
            }
            _ => {}
        }
    }

    /// `ty` laid out as its root sum (see [`Type::sum_layout_root`]), or `ty` itself.
    pub fn sum_canon(ty: &Type) -> Type {
        Type::sum_layout_root(ty)
            .or_else(|| Type::registered_sum_form(ty))
            .unwrap_or_else(|| ty.clone())
    }

    /// The registered form of the recursive sum `ty` is another spelling of: a record field typed `Ast` carries the
    /// sum one level expanded (each child is the union itself, not `Named(Ast)`), while every other site spells the
    /// same node layout with `Named` children. Both build identical nodes, so they must share one descriptor, drop
    /// function and materialiser. Only that exact spelling maps: `ty` must equal the registered sum with every
    /// `Named(root)` child replaced by the sum itself, so a different union that merely has child-shaped fields
    /// is never canonicalised onto it. `None` otherwise. Candidates are tried in alias-name order.
    fn registered_sum_form(ty: &Type) -> Option<Type> {
        let Type::Union(_) = ty else { return None };
        let tags = Type::candidate_sum_tags(ty)?;
        let mut names: Vec<String> = Vec::new();
        Type::collect_named(ty, &mut names);
        names.sort();
        SUM_ALIASES.with(|m| {
            let m = m.borrow();
            names.iter().find_map(|n| {
                m.get(n)?
                    .iter()
                    .find(|(t, full)| *t == tags && full != ty && Type::expand_root_children(full, n) == *ty)
                    .map(|(_, full)| full.clone())
            })
        })
    }

    /// `full` with every variant field that is exactly `Named(root)` replaced by `full` itself.
    fn expand_root_children(full: &Type, root: &str) -> Type {
        let Type::Union(variants) = full else { return full.clone() };
        Type::Union(
            variants
                .iter()
                .map(|v| match v {
                    Type::Object { fields, sealed, name } => Type::Object {
                        fields: fields
                            .iter()
                            .map(|(k, t)| (k.clone(), Type::expand_root_child(t, full, root)))
                            .collect(),
                        sealed: *sealed,
                        name: name.clone(),
                    },
                    other => other.clone(),
                })
                .collect(),
        )
    }

    fn expand_root_child(child: &Type, full: &Type, root: &str) -> Type {
        match child {
            Type::Named(n) if n == root => full.clone(),
            Type::Union(members) if members.iter().any(|m| matches!(m, Type::Null)) => {
                Type::Union(members.iter().map(|m| Type::expand_root_child(m, full, root)).collect())
            }
            other => other.clone(),
        }
    }

    pub fn sum_alias_matches(name: &str, tags: &[String], sum: &Type) -> bool {
        SUM_ALIASES.with(|m| {
            m.borrow()
                .get(name)
                .is_some_and(|v| v.iter().any(|(t, u)| t == tags && Type::same_sum_layout(u, sum)))
        })
    }

    /// Structural node-layout equality of two candidate sum unions, without consulting the sum
    /// gate (it is used BY the gate): the same variants in order, each with the same ordered field
    /// names, each field the same type or both a recursive-child shape (`Named`, a union of
    /// records / `Named`s, or either of those plus `Null`).
    fn same_sum_layout(a: &Type, b: &Type) -> bool {
        fn child_like(t: &Type) -> bool {
            match t {
                Type::Named(_) => true,
                Type::Union(ms) => {
                    ms.iter().any(|m| matches!(m, Type::Named(_) | Type::Object { .. } | Type::Union(_)))
                        && ms.iter().all(|m| matches!(m, Type::Named(_) | Type::Object { .. } | Type::Union(_) | Type::Null))
                }
                _ => false,
            }
        }
        fn nullable(t: &Type) -> bool {
            matches!(t, Type::Union(ms) if ms.iter().any(|m| matches!(m, Type::Null)))
        }
        let (Type::Union(va), Type::Union(vb)) = (a, b) else { return false };
        va.len() == vb.len()
            && va.iter().zip(vb.iter()).all(|(x, y)| match (x, y) {
                (Type::Object { fields: fx, .. }, Type::Object { fields: fy, .. }) => {
                    fx.len() == fy.len()
                        && fx.iter().all(|(n, tx)| {
                            fy.get(n).is_some_and(|ty| {
                                tx == ty || (child_like(tx) && child_like(ty) && nullable(tx) == nullable(ty))
                            })
                        })
                }
                _ => false,
            })
    }

    /// Re-register sum aliases a module recorded (`TypedModule.sum_aliases`, a cached module load):
    /// exactly the aliases that module's own check registered.
    pub fn restore_sum_aliases(entries: &[(String, Type)]) {
        // Records first: a sum's gate may depend on a record alias (PERFORMANCE.md § Nullable record fields in sums).
        for (n, ty) in entries {
            if let Some(record) = n.strip_prefix(RECORD_NAME_PREFIX) {
                Type::register_record_name(record);
            }
            if let Some(union) = n.strip_prefix(MEMBER_UNION_PREFIX) {
                Type::register_member_union(union, ty);
            }
            if let Some(boxed) = n.strip_prefix(BOXED_RECORD_PREFIX) {
                Type::register_boxed_record(boxed);
            }
            if let Some(boxed) = n.strip_prefix(MAP_BOXED_RECORD_PREFIX) {
                Type::register_boxed_record_by_map_rules(boxed);
            }
        }
        for (n, ty) in entries {
            if matches!(ty, Type::Object { .. }) && !n.starts_with(BOXED_RECORD_PREFIX) && !n.starts_with(RECORD_NAME_PREFIX) && !n.starts_with(MAP_BOXED_RECORD_PREFIX) && !n.starts_with(MEMBER_UNION_PREFIX) {
                Type::insert_record_alias(n, ty);
            }
        }
        for (n, ty) in entries {
            if n.starts_with(BOXED_RECORD_PREFIX) || n.starts_with(RECORD_NAME_PREFIX) || n.starts_with(MAP_BOXED_RECORD_PREFIX) || n.starts_with(MEMBER_UNION_PREFIX) {
                continue;
            }
            if let Some(alias) = n.strip_prefix(ALIAS_BODY_PREFIX) {
                Type::register_alias_body(alias, ty);
                continue;
            }
            if let Some(un) = n.strip_prefix(UNION_ALIAS_PREFIX) {
                Type::register_union_alias(un, ty);
                continue;
            }
            Type::register_union_alias(n, ty);
            if let Some(tags) = Type::candidate_sum_tags(ty) {
                Type::insert_sum_alias(n, tags, ty.clone());
            }
        }
    }

    /// The discriminant list a union WOULD have as a sum (the first key every member carries as a
    /// distinct `StrLit`), without checking the payload fields. `None` when there is no such key.
    fn candidate_sum_tags(ty: &Type) -> Option<Vec<String>> {
        let Type::Union(vs) = ty else { return None };
        if vs.len() < 2 {
            return None;
        }
        let Type::Object { fields: first, .. } = &vs[0] else { return None };
        'keys: for (key, kty) in first.iter() {
            if !matches!(kty, Type::StrLit(_)) {
                continue;
            }
            let mut tags: Vec<String> = Vec::with_capacity(vs.len());
            for v in vs {
                match v {
                    Type::Object { fields, .. } => match fields.get(key) {
                        Some(Type::StrLit(s)) if !tags.contains(s) => tags.push(s.clone()),
                        _ => continue 'keys,
                    },
                    _ => return None,
                }
            }
            return Some(tags);
        }
        None
    }

    /// Forget every registered sum alias (a new compilation starts).
    pub fn clear_sum_aliases() {
        bump_alias_generation();
        DECLARATION_GENERATION.with(|g| g.set(g.get() + 1));
        IDENTITIES.with(|m| m.borrow_mut().clear());
        SUM_ALIASES.with(|m| m.borrow_mut().clear());
        UNION_ALIASES.with(|m| m.borrow_mut().clear());
        ALIAS_BODIES.with(|m| m.borrow_mut().clear());
        RECORD_ALIASES.with(|m| m.borrow_mut().clear());
        OPAQUE_IDS.with(|m| m.borrow_mut().clear());
        BOXED_RECORDS.with(|m| m.borrow_mut().clear());
        MAP_BOXED_RECORDS.with(|m| m.borrow_mut().clear());
        MEMBER_UNIONS.with(|m| m.borrow_mut().clear());
        RECORD_NAMES.with(|m| m.borrow_mut().clear());
    }

    /// The ordered discriminant values of an eligible sum `S` itself.
    fn sum_tags_of(sum: &Type) -> Option<Vec<String>> {
        let key = Type::sum_type_discriminant(sum)?;
        let Type::Union(vs) = sum else { return None };
        vs.iter()
            .map(|v| match v {
                Type::Object { fields, .. } => match fields.get(&key) {
                    Some(Type::StrLit(s)) => Some(s.clone()),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    /// The ordered discriminant values of a sum-ish type (an eligible sum `S`, or `S | Null`): the
    /// dense SumNode tag assignment (variant `i` has tag `i`). `None` for anything else.
    pub fn sum_disc_values(ty: &Type) -> Option<Vec<String>> {
        let sum = Type::sum_of(ty)?;
        Type::sum_tags_of(&sum)
    }

    /// The sum `S` of a sum-ish type (`S` itself, or `S | Null`).
    fn sum_of(ty: &Type) -> Option<Type> {
        if Type::sum_type_eligible(ty) { Some(ty.clone()) } else { Type::nullable_sum(ty) }
    }

    /// True iff `a` and `b` are both sum-ish (`S` / `S | Null`) with the SAME node layout, so a
    /// `*SumNode` of one is a valid `*SumNode` of the other (PERFORMANCE.md § Nullable sums): the same positional tag
    /// assignment AND, per variant, the same payload fields in the same order with the same slot
    /// types (a recursive child — `Named` or a nested sum — is an 8-byte node pointer either way, so
    /// different recursive expansions of one sum agree). A sub-union (`Num | Neg` of
    /// `Num | Neg | Add`) or a variant with a different payload (`{k:"a", x:Int64, v:Int32}` vs
    /// `{k:"a", v:Int32}`) does not.
    pub fn same_sum_tags(a: &Type, b: &Type) -> bool {
        Type::same_sum_tags_in(a, b, &mut Vec::new())
    }

    /// Two recursive children, compared by what they hold. A pair met again is taken to agree.
    fn same_sum_child(a: &Type, b: &Type, seen: &mut Vec<(Type, Type)>) -> bool {
        if a == b || seen.iter().any(|(x, y)| x == a && y == b) {
            return true;
        }
        seen.push((a.clone(), b.clone()));
        let body = |t: &Type| match t {
            Type::Named(n) => Type::alias_body(n).or_else(|| Type::unique_sum_alias_body(n)),
            _ => Some(t.clone()),
        };
        match (body(a), body(b)) {
            (Some(x), Some(y)) => x == y || Type::same_sum_tags_in(&x, &y, seen),
            _ => {
                debug_assert!(false, "no expansion recorded for an alias: {a} vs {b}");
                false
            }
        }
    }

    fn same_sum_tags_in(a: &Type, b: &Type, seen: &mut Vec<(Type, Type)>) -> bool {
        let (Some(sa), Some(sb)) = (Type::sum_of(a), Type::sum_of(b)) else { return false };
        let (sa, sb) = (Type::sum_canon(&sa), Type::sum_canon(&sb));
        let (Some(ka), Some(kb)) = (Type::sum_type_discriminant(&sa), Type::sum_type_discriminant(&sb)) else {
            return false;
        };
        if ka != kb {
            return false;
        }
        let (Type::Union(va), Type::Union(vb)) = (&sa, &sb) else { return false };
        if va.len() != vb.len() {
            return false;
        }
        let child = |t: &Type| matches!(t, Type::Named(_)) || Type::sum_type_eligible(t);
        va.iter().zip(vb.iter()).all(|(x, y)| match (x, y) {
            (Type::Object { fields: fx, .. }, Type::Object { fields: fy, .. }) => {
                fx.len() == fy.len()
                    && fx.iter().all(|(n, tx)| {
                        fy.get(n).is_some_and(|ty| tx == ty || (child(tx) && child(ty) && Type::same_sum_child(tx, ty, seen)))
                    })
            }
            _ => false,
        })
    }
}

thread_local! {
    /// Times the recursion guard has answered optimistically: an answer computed while this moved depends on its context.
    static NR_GUARD_HITS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Display keys of the unions `is_sealed_heap_field` is mid-proof on (its recursion guard).
    static NR_VISITING: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    static RU_VISITING: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /// Bumped whenever an alias registry changes, so a memoised sum-eligibility answer is only reused
    /// against the registries it was computed under.
    static ALIAS_GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Bumped when an alias body, a member union or a sum alias changes, and when the registries are cleared.
    static DECLARATION_GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Times `alias_body` found no body: an answer computed while this moved may change with the next one added.
    static MISSED_BODIES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Identities by fingerprint, since the registries were last cleared: where a body was missing, the
    /// declaration generation the identity holds for, and the identity.
    static IDENTITIES: RefCell<std::collections::HashMap<u128, (Option<u64>, u64)>> = Default::default();
    /// `sum_type_discriminant` answers by the fingerprint of the type's exact form.
    static SUM_DISCRIMINANT_MEMO: Memo<u128, Option<String>> = Default::default();
    static SEALABLE_FIELDS_MEMO: Memo<(u128, bool), bool> = Default::default();
    static BOXED_RECORD_UNION_MEMO: Memo<u128, bool> = Default::default();
    static RECORD_UNION_NAMED_MEMO: Memo<u128, Option<String>> = Default::default();
    static RECORD_UNION_NAME_MEMO: Memo<(String, bool), bool> = Default::default();
    static DECLARED_SUMS_MEMO: Memo<(), std::rc::Rc<std::collections::HashMap<u64, Vec<(String, Type)>>>> = Default::default();
    static MEMBER_RECORDS_MEMO: Memo<(), std::rc::Rc<std::collections::HashMap<Vec<String>, Vec<(u64, String)>>>> = Default::default();
    /// Declared opaque type ids grouped by source name (see `Type::register_opaque_id`).
    static OPAQUE_IDS: RefCell<std::collections::HashMap<String, std::collections::HashSet<String>>> =
        RefCell::new(std::collections::HashMap::new());
    /// Resolved sum-type aliases (`type Ex = Num | Neg | Add`) → their discriminant lists, filled by
    /// the resolver and read by the sum gate (#163, PERFORMANCE.md § Nullable sums).
    /// A name maps to every discriminant list registered under it (two modules may each define
    /// an `Expr`), so the registry only grows during a compilation.
    /// Each entry keeps the expanded union too, so lookups compare layout, not just the name.
    static SUM_ALIASES: RefCell<std::collections::HashMap<String, Vec<(Vec<String>, Type)>>> =
        RefCell::new(std::collections::HashMap::new());
    /// Names of aliases whose expansion is a multi-variant UNION (an eligible sum or not): a
    /// `Named(n) | Null` slot over one of them is a union, never a raw sealed-record pointer (#224).
    static ALIAS_BODIES: RefCell<std::collections::HashMap<String, Type>> = RefCell::new(Default::default());
    static UNION_ALIASES: RefCell<std::collections::HashMap<String, Vec<Type>>> =
        RefCell::new(std::collections::HashMap::new());
    /// Resolved non-generic SEALED RECORD aliases (PERFORMANCE.md § Nullable record fields in sums): the sum gate admits a variant field
    /// `Named(n) | Null` as a nullable record slot only when `n` is one of these.
    static RECORD_ALIASES: RefCell<std::collections::HashMap<String, Vec<IndexMap<String, Type>>>> =
        RefCell::new(std::collections::HashMap::new());
    /// Names of every declared record type (`Type::register_record_name`).
    static RECORD_NAMES: RefCell<std::collections::HashSet<String>> =
        RefCell::new(std::collections::HashSet::new());
    /// Names of record types that cannot be sealed (`Type::register_boxed_record`).
    static BOXED_RECORDS: RefCell<std::collections::HashSet<String>> =
        RefCell::new(std::collections::HashSet::new());
    /// `BOXED_RECORDS` under the map rules (`Type::by_map_layout_rules`).
    static MAP_BOXED_RECORDS: RefCell<std::collections::HashSet<String>> =
        RefCell::new(std::collections::HashSet::new());
    /// The declared recursive unions whose members may hold a record of such a union in a field.
    static MEMBER_UNIONS: RefCell<std::collections::BTreeMap<String, Type>> =
        const { RefCell::new(std::collections::BTreeMap::new()) };
    static MAP_RULES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Prefix marking a `TypedModule.sum_aliases` entry that records a union alias (no sum gate).
pub const UNION_ALIAS_PREFIX: &str = "union:";
/// Marks a `TypedModule.sum_aliases` entry that is an alias body.
pub(crate) const ALIAS_BODY_PREFIX: &str = "body:";
/// Marks a `TypedModule.sum_aliases` entry that names a record type that cannot be sealed.
pub(crate) const BOXED_RECORD_PREFIX: &str = "boxed:";
pub(crate) const MAP_BOXED_RECORD_PREFIX: &str = "map-boxed:";
pub(crate) const MEMBER_UNION_PREFIX: &str = "member:";
/// Marks a `TypedModule.sum_aliases` entry that names a declared record type.
pub(crate) const RECORD_NAME_PREFIX: &str = "record:";

impl Type {
    /// Whether this type must be parenthesised as the operand of a postfix `[]` when displayed:
    /// a union (`(A | B)[]`) or a non-opaque function type (`((Int32) => Int32)[]`).
    fn needs_parens_in_postfix(&self) -> bool {
        matches!(self, Type::Union(_) | Type::Function { opaque: false, .. })
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::Null => write!(f, "Null"),
            Type::Bool => write!(f, "Boolean"),
            Type::Int8 => write!(f, "Int8"),
            Type::Int16 => write!(f, "Int16"),
            Type::Int32 => write!(f, "Int32"),
            Type::Int64 => write!(f, "Int64"),
            Type::UInt8 => write!(f, "UInt8"),
            Type::UInt16 => write!(f, "UInt16"),
            Type::UInt32 => write!(f, "UInt32"),
            Type::UInt64 => write!(f, "UInt64"),
            Type::Float32 => write!(f, "Float32"),
            Type::Float64 => write!(f, "Float64"),
            Type::Str => write!(f, "String"),
            Type::StrLit(s) => write!(f, "\"{}\"", s),
            Type::IntLit(n) => write!(f, "{}", n),
            // The postfix `[]` binds tighter than `|` and `=>`, so a union / function element must
            // be parenthesised: `(Int32 | Null)[]`, not `Int32 | Null[]` (which reads as
            // `Int32 | (Null[])`). Mirrors the source formatter's `fmt_type`.
            Type::Array(inner) if inner.needs_parens_in_postfix() => write!(f, "({})[]", inner),
            Type::Array(inner) => write!(f, "{}[]", inner),
            Type::FixedArray(types) => {
                write!(f, "[")?;
                for (i, t) in types.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", t)?;
                }
                write!(f, "]")
            }
            Type::Object { fields, name, .. } => {
                if let Some(n) = name {
                    return write!(f, "{}", Type::decl_display_name(n));
                }
                if fields.is_empty() {
                    // An empty object type (e.g. the `{}` arm of an index-map param union
                    // `{ String: T } | {}`) renders as `{}`, not `{  }` — the latter reads as a
                    // stray double space in a diagnostic.
                    return write!(f, "{{}}");
                }
                write!(f, "{{ ")?;
                for (i, (k, v)) in fields.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "\"{}\": {}", k, v)?;
                }
                write!(f, " }}")
            }
            Type::Union(types) => {
                for (i, t) in types.iter().enumerate() {
                    if i > 0 {
                        write!(f, " | ")?;
                    }
                    // A function member is parenthesised, or its return would absorb the
                    // following members: `((Int32) => Int32) | Null`.
                    if matches!(t, Type::Function { opaque: false, .. }) {
                        write!(f, "({})", t)?;
                    } else {
                        write!(f, "{}", t)?;
                    }
                }
                Ok(())
            }
            Type::Function { opaque: true, .. } => write!(f, "Function"),
            Type::Function { params, ret, required, .. } => {
                write!(f, "(")?;
                for (i, p) in params.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    // Optional (defaulted) params render with a trailing `?`.
                    if i >= *required {
                        write!(f, "{}?", p)?;
                    } else {
                        write!(f, "{}", p)?;
                    }
                }
                write!(f, ") => {}", ret)
            }
            Type::Map { key, value, name, .. } => {
                if let Some(n) = name {
                    return write!(f, "{}", Type::decl_display_name(n));
                }
                write!(f, "{{ {}: {} }}", key, value)
            }
            Type::Iterator(inner) => write!(f, "Iterator<{}>", inner),
            Type::Shared(inner) => write!(f, "Shared<{}>", inner),
            Type::Stream(inner) => write!(f, "Stream<{}>", inner),
            Type::Promise(inner) => write!(f, "Promise<{}>", inner),
            Type::Opaque(name, args) => {
                write!(f, "{}", Type::opaque_display(name))?;
                if !args.is_empty() {
                    write!(f, "<")?;
                    for (i, a) in args.iter().enumerate() {
                        if i > 0 { write!(f, ", ")?; }
                        write!(f, "{}", a)?;
                    }
                    write!(f, ">")?;
                }
                Ok(())
            }
            // `TypeVar(u32::MAX)` is the dynamic `AnyVal` marker — render it as `AnyVal` (the former
            // `AnyVal`; reset §2.5), not a raw id. Other ids are unresolved generic/inference variables;
            // they render as `?T<id>` so the LSP's `clean_type_string` can assign distinct positional
            // names (`T`/`U`/…) while deduping repeats of the same var.
            Type::TypeVar(id) if *id == u32::MAX => write!(f, "AnyVal"),
            Type::TypeVar(id) => match crate::compat::display_bound(*id) {
                Some(bound) => write!(f, "{}", bound),
                None => write!(f, "?T{}", id),
            },
            Type::Never => write!(f, "Never"),
            Type::Named(name) => write!(f, "{}", Type::decl_display_name(name)),
        }
    }
}

#[cfg(test)]
mod layout_tests {
    use super::Type;
    use indexmap::IndexMap;

    fn rec(fields: &[(&str, Type)], sealed: bool) -> Type {
        let mut m = IndexMap::new();
        for (k, t) in fields {
            m.insert(k.to_string(), t.clone());
        }
        Type::Object { fields: m.into(), sealed, name: None }
    }

    #[test]
    fn a_fingerprint_keeps_apart_what_equality_ignores() {
        let open = rec(&[("ab", Type::Str)], false);
        let sealed = rec(&[("ab", Type::Str)], true);
        assert_eq!(open, sealed);
        assert_ne!(open.fingerprint(), sealed.fingerprint());
        assert_eq!(open.fingerprint(), open.clone().fingerprint());
        assert_ne!(open.fingerprint(), rec(&[("a", Type::Str)], false).fingerprint());
        assert_ne!(
            Type::Union(vec![Type::StrLit("a".into()), Type::StrLit("b".into())]).fingerprint(),
            Type::Union(vec![Type::StrLit("ab".into()), Type::StrLit(String::new())]).fingerprint(),
        );
    }

    fn fields(t: &Type) -> &IndexMap<String, Type> {
        match t {
            Type::Object { fields, .. } => fields,
            _ => unreachable!(),
        }
    }

    /// #314 review: `Type ==` ignores the `sealed` flag, but a packed nested record is an 8-byte
    /// pointer slot and an unsealed one a 16-byte tagged slot. Field order is no part of either.
    #[test]
    fn layout_equality_respects_sealedness_and_ignores_order() {
        let inner_sealed = rec(&[("a", Type::Int32)], true);
        let inner_open = rec(&[("a", Type::Int32)], false);
        assert_eq!(inner_sealed, inner_open, "Type == ignores the sealed flag");
        assert!(!inner_sealed.layout_eq(&inner_open));
        let outer_a = rec(&[("n", inner_sealed.clone()), ("t", Type::Str)], true);
        let outer_b = rec(&[("n", inner_open), ("t", Type::Str)], true);
        assert!(!Type::same_layout(fields(&outer_a), fields(&outer_b)));
        assert!(Type::same_layout(fields(&outer_a), fields(&outer_a.clone())));
        let xy = rec(&[("x", Type::Int32), ("y", Type::Str)], true);
        let yx = rec(&[("y", Type::Str), ("x", Type::Int32)], true);
        assert!(Type::same_layout(fields(&xy), fields(&yx)));
    }

    #[test]
    fn only_the_declared_field_types_are_the_record_written_out() {
        let next = |of: Type| Type::Union(vec![of, Type::Null]);
        let fields_of = |v: Type, n: Type| {
            let Type::Object { fields, .. } = rec(&[("v", v), ("next", n)], true) else { unreachable!() };
            fields
        };
        let written = |v: Type, n: Type| {
            Type::sealed_object(fields_of(v, n).into()).with_type_name("Link@test")
        };
        let named = Type::Named("Link@test".to_string());
        assert!(Type::register_record_alias("Link@test", &written(Type::Int32, next(named.clone()))));
        let once = written(Type::Int32, next(named.clone()));
        let twice = written(Type::Int32, next(once.clone()));
        assert!(named.layout_eq(&once));
        assert!(named.layout_eq(&twice));
        assert_eq!(twice.by_name(), named);
        for other in [
            written(Type::Str, next(named.clone())),
            written(Type::Int32, next(written(Type::Str, next(named.clone())))),
            written(Type::Int32, Type::Null),
        ] {
            assert!(!named.layout_eq(&other), "{other:?}");
            assert_ne!(other.by_name(), named);
        }
    }

    /// ADR-025: an `Iterator` is a raw array pointer, not a boxed value, so it is not a tagged field.
    #[test]
    fn iterator_is_not_a_tagged_field() {
        assert!(!Type::Iterator(Box::new(Type::Int32)).is_sealed_tagged_field());
        assert!(Type::Union(vec![Type::Int32, Type::Null]).is_sealed_tagged_field());
        assert!(Type::TypeVar(u32::MAX).is_sealed_tagged_field());
    }
}

#[cfg(test)]
mod map_key_tests {
    use super::Type;

    /// `is_unsigned_map_key` mirrors `is_int_map_key`: unsigned widths and unions of them.
    #[test]
    fn unsigned_map_key_predicate() {
        assert!(Type::UInt8.is_unsigned_map_key());
        assert!(Type::UInt64.is_unsigned_map_key());
        assert!(Type::Union(vec![Type::UInt8, Type::UInt64]).is_unsigned_map_key());
        assert!(!Type::Union(vec![Type::UInt8, Type::Int64]).is_unsigned_map_key());
        assert!(!Type::Int32.is_unsigned_map_key());
        assert!(!Type::IntLit(3).is_unsigned_map_key());
        assert!(!Type::Union(vec![]).is_unsigned_map_key());
    }
}

#[cfg(test)]
mod module_tag_tests {
    use super::Type;
    use std::path::Path;

    #[test]
    fn module_tag_depends_on_resolved_path_not_text() {
        // Identical paths -> identical tag, whatever the source text is (the tag never sees it).
        assert_eq!(Type::module_tag_for("a/types.lin"), Type::module_tag_for("a/types.lin"));
        // Identical text at two different paths -> different tags.
        assert_ne!(Type::module_tag_for("a/types.lin"), Type::module_tag_for("b/types.lin"));
        assert_eq!(Type::module_tag_for("std/io").len(), 12);
    }

    #[test]
    fn rel_module_path_is_root_relative_and_machine_independent() {
        let root = Path::new("/home/alice/proj");
        let other = Path::new("/srv/ci/work/proj");
        assert_eq!(Type::rel_module_path("/home/alice/proj/a/types.lin", root), "a/types.lin");
        // Same tree under a different checkout location: same relative path, same tag.
        assert_eq!(Type::rel_module_path("/srv/ci/work/proj/a/types.lin", other), "a/types.lin");
        assert_eq!(
            Type::module_tag_for(&Type::rel_module_path("/home/alice/proj/a/types.lin", root)),
            Type::module_tag_for(&Type::rel_module_path("/srv/ci/work/proj/a/types.lin", other)),
        );
        // Outside the root: `..` segments, still relative.
        assert_eq!(Type::rel_module_path("/home/alice/shared/x.lin", root), "../shared/x.lin");
        // The embedded stdlib is already canonical.
        assert_eq!(Type::rel_module_path("std/io", root), "std/io");
    }
}

#[cfg(test)]
mod display_tests {
    use super::{LambdaSet, Type};

    fn func(params: Vec<Type>, ret: Type) -> Type {
        let required = params.len();
        Type::Function { params, ret: Box::new(ret), required, lset: LambdaSet::Top, opaque: false }
    }

    /// `[]` binds tighter than `|` and `=>`: union / function elements are parenthesised, and a
    /// function member of a union is parenthesised so its return does not absorb later members.
    #[test]
    fn display_parenthesises_by_precedence() {
        let int_or_null = Type::Union(vec![Type::Int32, Type::Null]);
        assert_eq!(Type::Array(Box::new(int_or_null.clone())).to_string(), "(Int32 | Null)[]");
        assert_eq!(Type::Array(Box::new(Type::Array(Box::new(int_or_null)))).to_string(), "(Int32 | Null)[][]");
        assert_eq!(Type::Union(vec![Type::Int32, Type::Array(Box::new(Type::Str))]).to_string(), "Int32 | String[]");
        let f = func(vec![Type::Int32], Type::Int32);
        assert_eq!(Type::Array(Box::new(f.clone())).to_string(), "((Int32) => Int32)[]");
        assert_eq!(Type::Union(vec![f, Type::Null]).to_string(), "((Int32) => Int32) | Null");
        assert_eq!(
            func(vec![Type::Int32], Type::Union(vec![Type::Str, Type::Null])).to_string(),
            "(Int32) => String | Null"
        );
        assert_eq!(Type::Array(Box::new(Type::Str)).to_string(), "String[]");
    }
}

/// Two multiply-fold lanes over the words of a type.
struct Fingerprint(u64, u64);

impl Fingerprint {
    #[inline]
    fn word(&mut self, x: u64) {
        let fold = |a: u64, k: u64| {
            let p = u128::from(a) * u128::from(k);
            (p as u64) ^ ((p >> 64) as u64)
        };
        self.0 = fold(self.0 ^ x, 0x9E37_79B9_7F4A_7C15).wrapping_add(x.rotate_left(32));
        self.1 = fold(self.1 ^ x, 0xC2B2_AE3D_27D4_EB4F).wrapping_add(x.rotate_left(17));
    }

    fn text(&mut self, s: &str) {
        self.word(s.len() as u64);
        let mut chunks = s.as_bytes().chunks_exact(8);
        for c in &mut chunks {
            self.word(u64::from_le_bytes(c.try_into().unwrap()));
        }
        let rest = chunks.remainder();
        if !rest.is_empty() {
            self.word(rest.iter().fold(0, |w, &b| (w << 8) | u64::from(b)));
        }
    }

    fn list(&mut self, types: &[Type]) {
        self.word(types.len() as u64);
        for t in types {
            self.ty(t);
        }
    }

    fn name(&mut self, name: &Option<String>) {
        match name {
            Some(n) => {
                self.word(1);
                self.text(n);
            }
            None => self.word(0),
        }
    }

    // No arm may use `..`: a new field of `Type` has to be added here.
    fn ty(&mut self, ty: &Type) {
        let tag = match ty {
            Type::Null => 0,
            Type::Bool => 1,
            Type::Int8 => 2,
            Type::Int16 => 3,
            Type::Int32 => 4,
            Type::Int64 => 5,
            Type::UInt8 => 6,
            Type::UInt16 => 7,
            Type::UInt32 => 8,
            Type::UInt64 => 9,
            Type::Float32 => 10,
            Type::Float64 => 11,
            Type::Str => 12,
            Type::StrLit(_) => 13,
            Type::IntLit(_) => 14,
            Type::Array(_) => 15,
            Type::FixedArray(_) => 16,
            Type::Object { .. } => 17,
            Type::Map { .. } => 18,
            Type::Union(_) => 19,
            Type::Function { .. } => 20,
            Type::Iterator(_) => 21,
            Type::Shared(_) => 22,
            Type::Stream(_) => 23,
            Type::Promise(_) => 24,
            Type::Opaque(_, _) => 25,
            Type::TypeVar(_) => 26,
            Type::Never => 27,
            Type::Named(_) => 28,
        };
        self.word(tag);
        match ty {
            Type::Null
            | Type::Bool
            | Type::Int8
            | Type::Int16
            | Type::Int32
            | Type::Int64
            | Type::UInt8
            | Type::UInt16
            | Type::UInt32
            | Type::UInt64
            | Type::Float32
            | Type::Float64
            | Type::Str
            | Type::Never => {}
            Type::StrLit(s) | Type::Named(s) => self.text(s),
            Type::IntLit(v) => self.word(*v as u64),
            Type::TypeVar(v) => self.word(u64::from(*v)),
            Type::Array(t) | Type::Iterator(t) | Type::Shared(t) | Type::Stream(t) | Type::Promise(t) => self.ty(t),
            Type::FixedArray(ts) | Type::Union(ts) => self.list(ts),
            Type::Opaque(n, ts) => {
                self.text(n);
                self.list(ts);
            }
            Type::Object { fields, sealed, name } => {
                self.word(u64::from(*sealed));
                self.name(name);
                self.word(fields.len() as u64);
                for (k, t) in fields {
                    self.text(k);
                    self.ty(t);
                }
            }
            Type::Map { key, value, name } => {
                self.name(name);
                self.ty(key);
                self.ty(value);
            }
            Type::Function { params, ret, required, lset, opaque } => {
                self.list(params);
                self.ty(ret);
                self.word(*required as u64);
                self.word(u64::from(*opaque));
                match lset {
                    LambdaSet::Top => self.word(0),
                    LambdaSet::Known(ids) => {
                        self.word(1 + ids.len() as u64);
                        for id in ids {
                            self.word(u64::from(*id));
                        }
                    }
                }
            }
        }
    }
}

/// Answers that hold for as long as the alias registries they were computed from: the generation
/// they are valid for, then the answers.
type Memo<K, V> = RefCell<(u64, std::collections::HashMap<K, V>)>;

/// `compute()`, remembered in `memo` until an alias registry changes. An answer that relied on a
/// recursion guard depends on who asked, and is not recorded.
fn memoised<K: std::hash::Hash + Eq, V: Clone>(
    memo: &'static std::thread::LocalKey<Memo<K, V>>,
    key: K,
    compute: impl FnOnce() -> V,
) -> V {
    memoised_while(&ALIAS_GENERATION, memo, key, compute)
}

/// [`memoised`], for an answer that holds until `generations` moves.
fn memoised_while<K: std::hash::Hash + Eq, V: Clone>(
    generations: &'static std::thread::LocalKey<std::cell::Cell<u64>>,
    memo: &'static std::thread::LocalKey<Memo<K, V>>,
    key: K,
    compute: impl FnOnce() -> V,
) -> V {
    let guard_hits = NR_GUARD_HITS.with(|h| h.get());
    let generation = generations.with(|g| g.get());
    let hit = memo.with(|m| {
        let mut m = m.borrow_mut();
        if m.0 != generation {
            m.0 = generation;
            m.1.clear();
        }
        m.1.get(&key).cloned()
    });
    if let Some(answer) = hit {
        return answer;
    }
    let answer = compute();
    if generations.with(|g| g.get()) == generation && NR_GUARD_HITS.with(|h| h.get()) == guard_hits {
        memo.with(|m| m.borrow_mut().1.insert(key, answer.clone()));
    }
    answer
}

/// The identity of `ty`, computed by `compute` once for as long as it holds: a body is never replaced,
/// so one that found every body it asked for holds until the registries are cleared.
pub(crate) fn memoised_identity(ty: &Type, compute: impl FnOnce() -> u64) -> u64 {
    let key = ty.fingerprint();
    let declarations = DECLARATION_GENERATION.with(|g| g.get());
    let hit = IDENTITIES.with(|m| m.borrow().get(&key).copied());
    if let Some((held_for, identity)) = hit {
        if held_for.is_none_or(|g| g == declarations) {
            return identity;
        }
    }
    let missed = MISSED_BODIES.with(|c| c.get());
    let identity = compute();
    let held_for = (MISSED_BODIES.with(|c| c.get()) != missed).then_some(declarations);
    IDENTITIES.with(|m| m.borrow_mut().insert(key, (held_for, identity)));
    identity
}

fn bump_alias_generation() {
    ALIAS_GENERATION.with(|g| g.set(g.get() + 1));
}

#[cfg(test)]
thread_local! {
    static UNCACHED_DISCRIMINANT_RUNS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
mod predicate_cost_tests {
    use super::{Type, UNCACHED_DISCRIMINANT_RUNS};
    use crate::Checker;

    /// Every record and sum refers to the others, so proving any one of them walks all of them.
    const SOURCE: &str = r#"
type Num = { "kind": "num", "v": Int32 }
type Add = { "kind": "add", "l": Expr, "r": Expr, "in": Block | Null }
type Call = { "kind": "call", "args": Expr[], "body": Block | Null }
type Expr = Num | Add | Call
type Set = { "op": "set", "value": Expr, "scope": Block | Null }
type Loop = { "op": "loop", "body": Block }
type Stmt = Set | Loop
type Block = { "stmts": Stmt[], "outer": Block | Null }
export val program = (b: Block, s: Stmt, e: Expr): Block => b
"#;

    #[test]
    fn mutually_recursive_types_are_not_proved_over_and_over() {
        let mut lexer = lin_lex::Lexer::new(SOURCE, 0);
        let module = lin_parse::Parser::new(lexer.tokenize()).parse_module();
        UNCACHED_DISCRIMINANT_RUNS.with(|c| c.set(0));
        let typed = Checker::new().check_module(&module).expect("the module type-checks");
        let aliases: Vec<Type> = typed.sum_aliases.iter().map(|(_, t)| t.clone()).collect();
        for _ in 0..3 {
            for ty in &aliases {
                Type::sum_type_eligible(ty);
                if let Type::Union(variants) = ty {
                    for v in variants {
                        Type::sealed_fields(v);
                        Type::nullable_sealed_record(&Type::Union(vec![v.clone(), Type::Null]));
                    }
                }
            }
        }
        assert!(!aliases.is_empty());
        let runs = UNCACHED_DISCRIMINANT_RUNS.with(|c| c.get());
        assert!(runs <= BOUND, "the sum gate ran {runs} times");
    }

    /// 28 runs when answers are recorded from inside a proof, 112 when they are not.
    const BOUND: u64 = 40;
}
