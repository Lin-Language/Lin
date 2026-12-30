//! Representation-inference pass — the single owner of the packed-vs-boxed decision (PERFORMANCE.md § Representation is determined by the type,
//! which supersedes PERFORMANCE.md § Representation is determined by the type).
//!
//! This computes, per function, a side table `Vec<Repr>` indexed by `Temp.0` giving the *physical
//! representation* each temp carries at runtime — packed sealed struct / packed sealed array / boxed
//! TaggedVal / unboxed flat scalar — stored on `LinFunction.repr`. Codegen reads `func.repr[t]` at
//! the decide/assume sites instead of re-deriving from `Type`. See PERFORMANCE.md § Representation is determined by the type in `docs/DECISIONS.md`.
//!
//! # Consumed by codegen
//!
//! The DECIDE sites (MakeObject/MakeArray/Push) read the resolved repr of the produced temp; the
//! ASSUME sites (FieldGet/SealedArrayFieldGet/Index, the IndexSet RHS, and `Release`) read
//! `func.repr[operand]` to choose the packed-vs-boxed load/store/free. [`oracle_check`] (debug-only)
//! asserts the analysis agrees with the old type predicate at every decide site (so each swap is a
//! conservative no-op), and [`verify`] (debug-only) asserts the repr each opcode REQUIRES of an
//! operand equals `func.repr[operand]` — making a silent representation mismatch a compile-time panic.
//!
//! # Why a side table, not a Type attribute
//!
//! Representation is flow-sensitive and per-occurrence; `Type` is flow-insensitive. The lattice
//! carries the per-temp `Packed`/`Boxed`/`FlatScalar` fact that lets the `verify` pass catch a
//! producer/consumer representation mismatch as a compile-time panic. See the design doc,
//! "Why NOT on Type".
//!
//! # The lattice
//!
//! `Repr ::= Unknown (TOP) | Packed(Layout) | Boxed(Inner) | FlatScalar(ScalarTy) | Bottom`.
//! Fail-safe: anything the analysis cannot prove is `Boxed(Inner::Opaque)`. A `Packed` label is only
//! ever assigned by PROOF from a definite packed producer carried along representation-preserving
//! edges; on any doubt the temp is Boxed.

use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;
use lin_check::types::Type;

use crate::carry::{self, UnionFind};
use crate::ir::*;

// ---------------------------------------------------------------------------
// The lattice
// ---------------------------------------------------------------------------

/// Physical layout of a packed (un-boxed) sealed value. Two packed values share a layout iff they
/// have the same field map, so the field `IndexMap` is the layout key. `Type::PartialEq` ignores the
/// `sealed` flag but DOES compare field maps, so equal `fields` ⇒ equal layout — exactly what we want.
#[derive(Debug, Clone, PartialEq)]
pub enum Layout {
    /// A sealed scalar/heap-field record laid out as a packed `[u32 rc | u32 size | desc | fields…]`
    /// struct (the `Codegen::sealed_fields` representation).
    PackedStruct { fields: IndexMap<String, Type> },
    /// A sealed-record-element `LinArray` (0xFD): pointer-backed — each slot is an 8-byte struct
    /// pointer; `push` retains the struct, so mutations via the original reference ARE visible.
    /// (The runtime can produce a contiguous 0xFE buffer in `frozen()`, thread transfer and
    /// detached projection copies; compiled code never knows statically that an array is 0xFE
    /// and every read dispatches on the runtime `elem_tag`.)
    PackedSealedArray { elem_layout: IndexMap<String, Type> },
    /// An unboxed tagged sum-type value (`lin_runtime::sumnode` — unboxed-sumtype Stage 1): a pointer
    /// to a heap `SumNode` `[u32 rc | u32 size | u64 desc | u32 tag | u32 pad | max-variant payload]`.
    /// The layout key is the WHOLE sum type's field shape: the discriminant key plus the ordered
    /// per-variant (discriminant-value → payload field map). Two SumNode values share a layout iff
    /// their sum types are identical, so the canonical `Type::Union` itself is the key (its
    /// `PartialEq` is field-order-sensitive on each variant Object, matching the physical layout).
    /// Stage 1 is NON-RECURSIVE, SCALAR-ONLY — heap/recursive variants fall back to the boxed union.
    SumNode { sum_ty: Type },
    /// Stage 3 NullableRecord: a `T | Null` union where `T` is a sealed record. The physical
    /// representation is a SINGLE nullable pointer — `null` for the Null case, `*sealed_T` for T.
    /// No box, no tag word, no SumNode header. Retain = `lin_rc_retain(ptr)` (if non-null);
    /// release = `lin_sealed_release(ptr)` (if non-null). A null check replaces tag dispatch.
    NullableRecord { fields: IndexMap<String, Type> },
    /// PERFORMANCE.md § Nullable sums NullableSumNode: a `S | Null` union where `S` is a Stage-eligible sum type. The
    /// physical representation is a SINGLE nullable `*SumNode` — `null` for the Null case, the
    /// node itself otherwise (the same pointer a `Layout::SumNode { sum_ty }` value carries). No
    /// box. Retain = `lin_rc_retain` (null-safe); release = `lin_sumnode_release` (null-safe). A
    /// null check precedes the tag switch in a `match`.
    NullableSumNode { sum_ty: Type },
}

/// What a `Boxed` slot wraps.
///
/// Today there is exactly one inhabitant: `Opaque`. The retired keep-packed direction (Path-9,
/// PERFORMANCE.md § Representation is determined by the type) needed a `WrapsPacked(Layout)` variant for a boxed slot whose payload pointer is a
/// still-packed buffer, but its only consumer (`codegen/rc.rs`) treated it identically to `Opaque`
/// and the IR ops that produced it (`BoxKeepPacked`/`UnboxKeepPacked`) were never emitted, so it was
/// inert. It was removed when that machinery was deleted. The enum is retained (rather than collapsing
/// `Boxed(Inner)` to a bare `Boxed`) so re-landing a flow-sensitive boxed refinement stays a one-line
/// variant add.
#[derive(Debug, Clone, PartialEq)]
pub enum Inner {
    /// A generic boxed value: `LinObject` / boxed `Object[]` / heterogeneous `TaggedVal`.
    Opaque,
}

/// The fixed-width scalar a `FlatScalar` temp holds unboxed (mirrors `Codegen::is_flat_scalar`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarTy {
    I8, U8, I16, U16, I32, U32, I64, U64, F32, F64,
}

impl ScalarTy {
    fn from_type(ty: &Type) -> Option<Self> {
        Some(match ty {
            Type::Int8 => ScalarTy::I8,
            Type::UInt8 => ScalarTy::U8,
            Type::Int16 => ScalarTy::I16,
            Type::UInt16 => ScalarTy::U16,
            Type::Int32 => ScalarTy::I32,
            Type::UInt32 => ScalarTy::U32,
            Type::Int64 => ScalarTy::I64,
            Type::UInt64 => ScalarTy::U64,
            Type::Float32 => ScalarTy::F32,
            Type::Float64 => ScalarTy::F64,
            _ => return None,
        })
    }
}

/// Per-temp representation lattice (see module docs).
#[derive(Debug, Clone, PartialEq)]
pub enum Repr {
    /// TOP — no information yet (a temp the seeding never touched). Folds away under join.
    Unknown,
    /// The value IS the physical packed thing.
    Packed(Layout),
    /// The value is a `TaggedVal*` / `LinObject*` slot wrapping `Inner`.
    Boxed(Inner),
    /// An unboxed i8/i16/i32/i64/f32/f64 (the `is_flat_scalar` primitive).
    FlatScalar(ScalarTy),
    /// A `Scalar | Null` temp held as the flat `{ i1 is_null, i64 bits }` aggregate instead of a
    /// boxed `TaggedVal*`. Only assigned by [`mark_flat_nullable`], which proves every definition
    /// can produce the aggregate and every use can consume it.
    FlatNullable { scalar: Type },
    /// A union temp held as the `{ i8 tag, i64 payload }` pair (see `flat_box`); `scalar` is the scalar member
    /// of a `Scalar | Object`, `None` for a union of heap types.
    FlatBox { scalar: Option<Type> },
    /// An immutable all-scalar record (`Layout::PackedStruct`) or sum (`Layout::SumNode`) held by value
    /// (see `copy`): the temp names storage private to the function that holds the object's bytes. It
    /// has no reference count and no identity; reads go through the same offsets as the packed form.
    Copy(Layout),
    /// No value (e.g. unreachable / never-defined temp).
    Bottom,
}

impl Repr {
    /// True iff this temp is held as the flat `{ i1, i64 }` nullable-scalar aggregate.
    pub fn is_flat_nullable(&self) -> bool {
        matches!(self, Repr::FlatNullable { .. })
    }

    pub fn is_flat_box(&self) -> bool {
        matches!(self, Repr::FlatBox { .. })
    }

    /// True iff this temp is a by-value record or sum (`Repr::Copy`): never reference counted.
    pub fn is_copy(&self) -> bool {
        matches!(self, Repr::Copy(_))
    }

    pub fn copy_layout(&self) -> Option<&Layout> {
        match self {
            Repr::Copy(l) => Some(l),
            _ => None,
        }
    }

    /// The fail-safe representation: a boxed opaque value. Anything not proven otherwise is this.
    pub fn boxed_opaque() -> Repr {
        Repr::Boxed(Inner::Opaque)
    }

    /// `Some(fields)` iff this repr is a packed sealed RECORD (PackedStruct) — codegen's gate for
    /// reading/writing a sealed record as a packed `[rc|size|desc|fields…]` struct.
    pub fn packed_struct_fields(&self) -> Option<&IndexMap<String, Type>> {
        match self {
            Repr::Packed(Layout::PackedStruct { fields }) | Repr::Copy(Layout::PackedStruct { fields }) => Some(fields),
            _ => None,
        }
    }

    /// `Some(elem_layout)` iff this repr is a packed sealed array (0xFD pointer-backed) —
    /// codegen's gate for the sealed-array read/write/push path.
    pub fn packed_sealed_array_layout(&self) -> Option<&IndexMap<String, Type>> {
        match self {
            Repr::Packed(Layout::PackedSealedArray { elem_layout, .. }) => Some(elem_layout),
            _ => None,
        }
    }

    /// True iff this repr is a packed value of EITHER kind (struct or sealed array).
    pub fn is_packed(&self) -> bool {
        matches!(self, Repr::Packed(_))
    }

    /// True iff this repr is ANY packed layout — a raw heap pointer whose offset-0 u32 is its OWN
    /// refcount (PackedStruct / PackedSealedArray / SumNode / NullableRecord), as
    /// opposed to a `TaggedVal*` box. The retain/clone of such a value is `lin_rc_retain` (bump
    /// offset 0), NEVER `lin_tagged_retain` (which would read offset 0 as a TAG byte and offset 8 as
    /// an inner payload pointer — type-confusion + UAF). Used by codegen's Retain dispatch so a
    /// packed value whose static `ty` is a union (e.g. a `Trip` PackedStruct stored into a
    /// `Trip | Null` slot, which shares the raw-pointer repr) is retained by-rc, not by-tag.
    pub fn is_packed_pointer(&self) -> bool {
        matches!(self, Repr::Packed(_))
    }

    /// `Some(sum_ty)` iff this repr is an unboxed tagged sum-type value (`Layout::SumNode`) — the
    /// codegen gate for the `lin_sumnode_*` construct / tag-switch / const-offset payload path.
    pub fn sumnode_sum_ty(&self) -> Option<&Type> {
        match self {
            Repr::Packed(Layout::SumNode { sum_ty }) | Repr::Copy(Layout::SumNode { sum_ty }) => Some(sum_ty),
            _ => None,
        }
    }

    /// `Some(sum_ty)` iff this repr is a nullable `*SumNode` (`Layout::NullableSumNode`, PERFORMANCE.md § Nullable sums).
    pub fn nullable_sumnode_sum_ty(&self) -> Option<&Type> {
        match self {
            Repr::Packed(Layout::NullableSumNode { sum_ty }) => Some(sum_ty),
            _ => None,
        }
    }

    /// `Some(fields)` iff this repr is a Stage-3 nullable sealed record pointer (`Layout::NullableRecord`)
    /// — a raw `*sealed_T` or null pointer. The codegen gate for null-check-as-type-test and
    /// sealed-struct-field access without materialization.
    pub fn nullable_record_fields(&self) -> Option<&IndexMap<String, Type>> {
        match self {
            Repr::Packed(Layout::NullableRecord { fields }) => Some(fields),
            _ => None,
        }
    }
}

/// Whether two field lists are one record. They may be written out to different depths, so `==` is
/// not enough.
fn same_record(a: &IndexMap<String, Type>, b: &IndexMap<String, Type>) -> bool {
    a == b || Type::same_layout(a, b)
}

// ---------------------------------------------------------------------------
// Lattice join (over a carry class)
// ---------------------------------------------------------------------------

/// The join of two reprs in the same carry class. Per the design's MEET/JOIN rules:
///   - `join(Unknown, x) = x`, `join(x, Bottom) = x`
///   - same `Packed(L)` stays packed (an ISLAND)
///   - `Packed(L)` vs `Packed(L')` (different layout) demotes to `Boxed(Opaque)`
///   - `Packed(PackedStruct)` vs `Boxed(_)` / `FlatScalar` stays `Packed(PackedStruct)` — a sealed
///     record's repr is TYPE-DETERMINED; it never lives in the same carry class as a boxed union
///     value (the lowerer always routes the record through a Coerce before the phi, which is NOT a
///     carry edge). The preservation rule keeps the record's own carry class intact when Stage 3
///     NullableRecord temps appear: the NullableRecord phi's carry class is separate from the
///     PackedStruct temps that flow into it via (non-carry) Coerce edges.
///   - `FlatScalar(s)` vs `FlatScalar(s)` stays; mismatched flats demote to `Boxed(Opaque)`
///   - `Boxed(_)` vs `Boxed(_)`: the only inner is `Opaque`, so this stays `Boxed(Opaque)`
fn join(a: &Repr, b: &Repr) -> Repr {
    use Repr::*;
    match (a, b) {
        (Unknown, x) | (x, Unknown) => x.clone(),
        (Bottom, x) | (x, Bottom) => x.clone(),
        // NullableRecord vs PackedStruct (same fields): a TailCall back-edge unifies the `T | Null`
        // param with the `T` (PackedStruct) arg. A PackedStruct IS a valid non-null NullableRecord
        // (same physical pointer), so the NullableRecord wins — the param slot's repr governs.
        // MUST come before the generic (Packed, Packed) arm (which would otherwise demote to Boxed).
        (Packed(Layout::NullableRecord { fields: f1 }), Packed(Layout::PackedStruct { fields: f2 })) if same_record(f1, f2) => a.clone(),
        (Packed(Layout::PackedStruct { fields: f1 }), Packed(Layout::NullableRecord { fields: f2 })) if same_record(f1, f2) => b.clone(),
        // Named-alias NullableRecord (empty fields, from `Named("T")|Null`) joined with any
        // NullableRecord or PackedStruct: the empty form is a subsumed representation of the same
        // physical pointer. Use the more specific form when known, else keep the empty NullableRecord.
        (Packed(Layout::NullableRecord { fields: f1 }), Packed(Layout::NullableRecord { fields: f2 })) if f1.is_empty() => b.clone(),
        (Packed(Layout::NullableRecord { fields: f1 }), Packed(Layout::NullableRecord { .. })) if f1.is_empty() => b.clone(),
        (Packed(Layout::NullableRecord { .. }), Packed(Layout::NullableRecord { fields: f2 })) if f2.is_empty() => a.clone(),
        (Packed(Layout::NullableRecord { fields: f1 }), Packed(Layout::PackedStruct { .. })) if f1.is_empty() => a.clone(),
        (Packed(Layout::PackedStruct { .. }), Packed(Layout::NullableRecord { fields: f2 })) if f2.is_empty() => b.clone(),
        (Packed(Layout::NullableRecord { fields: f1 }), Packed(Layout::NullableRecord { fields: f2 })) if same_record(f1, f2) => a.clone(),
        (Packed(Layout::PackedStruct { fields: f1 }), Packed(Layout::PackedStruct { fields: f2 })) if same_record(f1, f2) => a.clone(),
        // NullableSumNode vs SumNode of the same sum (PERFORMANCE.md § Nullable sums): a non-null `*SumNode` IS a valid
        // NullableSumNode (same pointer), so the nullable form wins (mirrors NullableRecord above).
        (Packed(Layout::NullableSumNode { sum_ty: s1 }), Packed(Layout::SumNode { sum_ty: s2 })) if Type::same_sum_tags(s1, s2) => a.clone(),
        (Packed(Layout::SumNode { sum_ty: s1 }), Packed(Layout::NullableSumNode { sum_ty: s2 })) if Type::same_sum_tags(s1, s2) => b.clone(),
        (Packed(Layout::NullableSumNode { sum_ty: s1 }), Packed(Layout::NullableSumNode { sum_ty: s2 })) if Type::same_sum_tags(s1, s2) => a.clone(),
        // Two spellings of one sum (the same variants in another order, or another recursive expansion) are one layout.
        (Packed(Layout::SumNode { sum_ty: s1 }), Packed(Layout::SumNode { sum_ty: s2 })) if Type::same_sum_tags(s1, s2) => a.clone(),
        (Packed(l1), Packed(l2)) => {
            if l1 == l2 {
                Packed(l1.clone())
            } else {
                Repr::boxed_opaque()
            }
        }
        (FlatScalar(s1), FlatScalar(s2)) => {
            if s1 == s2 {
                FlatScalar(*s1)
            } else {
                Repr::boxed_opaque()
            }
        }
        // The only `Inner` is `Opaque`, so two boxed reprs always join to `Boxed(Opaque)`.
        (Boxed(_), Boxed(_)) => Repr::boxed_opaque(),
        // PackedStruct vs Boxed/FlatScalar: the sealed record repr is TYPE-DETERMINED.  A sealed
        // record temp is NEVER in the same carry class as a boxed union value in practice (the
        // lowerer emits a non-carry Coerce before every union phi), so this case only fires when a
        // Stage-3 NullableRecord carry class and a PackedStruct carry class are spuriously unified —
        // which must not happen. Preserve the PackedStruct repr rather than silently demoting.
        (Packed(Layout::PackedStruct { .. }), _) => a.clone(),
        (_, Packed(Layout::PackedStruct { .. })) => b.clone(),
        // NullableRecord vs Boxed: the nullable-ptr repr is TYPE-DETERMINED (any `T | Null`
        // param, carry-coerce result, or phi from the NullableRecord Coerce arms). Preserve it.
        (Packed(Layout::NullableRecord { .. }), Boxed(_)) => a.clone(),
        (Boxed(_), Packed(Layout::NullableRecord { .. })) => b.clone(),
        // NullableSumNode vs Boxed: likewise type-determined (PERFORMANCE.md § Nullable sums).
        (Packed(Layout::NullableSumNode { .. }), Boxed(_)) => a.clone(),
        (Boxed(_), Packed(Layout::NullableSumNode { .. })) => b.clone(),
        // All other Packed vs Boxed, Packed vs FlatScalar, Boxed vs FlatScalar: representation
        // CONFLICT.  Fail safe to Boxed(Opaque); Stage 3+ will SPLIT with a coercion.
        _ => Repr::boxed_opaque(),
    }
}

// ---------------------------------------------------------------------------
// Predicate delegates — all gate predicates are defined once in `lin_check::types::Type`
// and called from here. This removes the hand-copied "Kept byte-identical" mirrors.
// ---------------------------------------------------------------------------

/// THE sealed-record gate. Delegates to the canonical `Type::sealed_fields`.
pub(crate) fn sealed_fields(ty: &Type) -> Option<&IndexMap<String, Type>> {
    Type::sealed_fields(ty)
}

/// THE Stage-1 sum-type gate discriminant. Delegates to `Type::sum_type_discriminant`.
pub fn sum_type_discriminant_of(ty: &Type) -> Option<String> {
    Type::sum_type_discriminant(ty)
}

/// The UNIQUE recursive self-reference name of a sum union. Delegates to `Type::sum_recursive_self_name`.
pub fn sum_recursive_self_name(ty: &Type) -> Option<String> {
    Type::sum_recursive_self_name(ty)
}

/// The FULL field map of the variant with discriminant `disc`. Public for the lowerer.
pub fn sumnode_variant_by_disc(ty: &Type, disc: &str) -> Option<IndexMap<String, Type>> {
    let key = Type::sum_type_discriminant(ty)?;
    let variants = match ty {
        Type::Union(vs) => vs,
        _ => return None,
    };
    for v in variants {
        if let Type::Object { fields, .. } = v {
            if let Some(Type::StrLit(s)) = fields.get(&key) {
                if s == disc {
                    return Some(fields.clone().into());
                }
            }
        }
    }
    None
}

/// True iff `ty` is a Stage-1-eligible unboxed sum type. Delegates to `Type::sum_type_eligible`.
pub fn sum_type_eligible(ty: &Type) -> bool {
    Type::sum_type_eligible(ty)
}

/// PERFORMANCE.md § Nullable sums NullableSumNode gate: `Some(S)` iff `ty` is an eligible sum `S` plus `Null`.
/// Delegates to `Type::nullable_sum`.
pub fn nullable_sum(ty: &Type) -> Option<Type> {
    Type::nullable_sum(ty)
}

/// Whether a variant field typed `S | Null` is a child the checker unrolled from a recursive
/// sum, held as a node pointer. The `S | Null` of any other sum is a tagged slot.
pub fn is_unrolled_sum_child(fty: &Type) -> bool {
    fn holds_name(ty: &Type) -> bool {
        match ty {
            Type::Named(_) => true,
            Type::Array(t) | Type::Map { value: t, .. } => holds_name(t),
            Type::FixedArray(ts) | Type::Union(ts) => ts.iter().any(holds_name),
            Type::Object { fields, .. } => fields.values().any(holds_name),
            _ => false,
        }
    }
    nullable_sum(fty).is_some_and(|sum| holds_name(&sum))
}

/// Stage-3 NullableRecord gate. Delegates to `Type::nullable_sealed_record`.
pub fn nullable_sealed_record(ty: &Type) -> Option<&IndexMap<String, Type>> {
    Type::nullable_sealed_record(ty)
}

/// True when `ty` is a self-recursive named-alias nullable union: `Union([Named(n), Null])`.
/// This form appears in recursive type fields (`type Tree = { l: Tree|Null }`): the inner Tree
/// resolves to `Named("Tree")` as a cycle-breaking opaque ref, not a full `Object{sealed:true}`.
/// By construction, Named("T")|Null in a sealed record field IS a nullable sealed pointer; we
/// accept it eagerly here (mirrors `is_nullable_record_param` in `lower/rc.rs`).
pub(crate) fn is_named_nullable_union(ty: &Type) -> bool {
    lin_check::classify::is_named_nullable_union(ty)
}

/// THE sealed-record-ARRAY gate. Delegates to `Type::sealed_array_elem`.
fn sealed_array_elem(ty: &Type) -> Option<&IndexMap<String, Type>> {
    Type::sealed_array_elem(ty)
}

/// The repr a value of static `Type` `ty` is READ as by every assume site that dispatches purely on
/// type (`compile_ir_field_get`, `compile_ir_index`, `SealedArrayFieldGet`, …). This is the
/// type-driven seed for params and for any temp whose only evidence is its type. Mirrors the codegen
/// dispatch order: sealed-scalar-array → Packed array; sealed record → Packed struct; flat scalar →
/// FlatScalar; everything else → Boxed(Opaque) (fail safe).
fn type_seed(ty: &Type) -> Repr {
    // NOTE (unboxed-sumtype Stage 1): the SumNode SEED is intentionally NOT yet enabled here. The
    // lattice variant, the strict `sum_type_eligible` gate, the oracle/verify SumNode arms, the
    // runtime `SumNode`, and the codegen layout/construct/dispatch/materialize primitives are all in
    // place and unit-tested, but the END-TO-END representation (call ABI: passing a sum value
    // by-SumNode-pointer and reading a sum PARAM as a SumNode, plus global-init construction) is not
    // yet wired. Seeding SumNode before codegen consumes it at EVERY site would create a boxed-vs-
    // packed mismatch (the param is labelled SumNode but the body reads it boxed → UAF), which the
    // oracle/verify correctly flag. Until the ABI is wired, sum values stay boxed (fail-safe, zero
    // behavior change). Flip this on (return `Packed(SumNode)`) together with the ABI work.
    // UNBOXED SUM TYPE (unboxed-sumtype Stage 1 — LIVE): a Stage-1-eligible sum type's values are
    // physically a `SumNode*`. A param/temp whose static type is the sum type is read as a SumNode
    // (the call ABI: a sum-typed param receives a SumNode pointer; the caller materializes at every
    // AnyVal/union/generic boundary — see `lower_coerce_arg` + `compile_ir_coerce`). Seeded BEFORE the
    // sealed-record arms because a sum type is a `Type::Union`, which those arms do not match anyway,
    // but kept first for clarity (the gate is mutually exclusive with sealed_fields/sealed_array_elem).
    if sum_type_eligible(ty) {
        return Repr::Packed(Layout::SumNode { sum_ty: ty.clone() });
    }
    // PERFORMANCE.md § Nullable sums: `S | Null` (S an eligible sum) → a nullable `*SumNode`.
    if let Some(sum_ty) = nullable_sum(ty) {
        return Repr::Packed(Layout::NullableSumNode { sum_ty });
    }
    // Stage 3: a `T | Null` union where T is a sealed record → nullable pointer repr.
    if let Some(fields) = nullable_sealed_record(ty) {
        return Repr::Packed(Layout::NullableRecord { fields: fields.clone() });
    }
    // Stage 3 (Named-alias form): `Union([Named("T"), Null])` — a self-recursive named-alias where
    // `Named("T")` is the cycle-breaking opaque ref. By construction this IS a nullable sealed
    // pointer (the outer sealed Object seals only when all fields pass `is_sealed_heap_field`, which
    // accepts Named-alias nullables). Use empty fields since the physical value is a raw *sealed_T
    // pointer. Its fields are resolved from the alias registry (`Type::nullable_record_fields`, the
    // resolver `conv::boundary` and codegen use, so a same-layout crossing is an identity carry, #511);
    // an unresolvable alias keeps empty fields and callers needing them must handle Named separately.
    if is_named_nullable_union(ty) {
        let fields = Type::nullable_record_fields(ty).unwrap_or_default();
        return Repr::Packed(Layout::NullableRecord { fields });
    }
    if let Some(elem_fields) = sealed_array_elem(ty) {
        return Repr::Packed(Layout::PackedSealedArray {
            elem_layout: elem_fields.clone(),
        });
    }
    if let Some(fields) = sealed_fields(ty) {
        return Repr::Packed(Layout::PackedStruct { fields: fields.clone() });
    }
    if let Some(s) = ScalarTy::from_type(ty) {
        return Repr::FlatScalar(s);
    }
    Repr::boxed_opaque()
}

/// The repr the MakeObject DECIDE site (`codegen/mod.rs:1191`) actually produces. Codegen packs ONLY
/// when `sealed_scalar_fields(ty).is_some()` AND there are NO spreads AND every sealed field is
/// present in the literal (`all_present`). Field omission or a spread → the boxed `LinObject` path.
fn make_object_repr(ty: &Type, fields: &[(String, Temp)], spreads: &[Temp]) -> Repr {
    // UNBOXED SUM TYPE (unboxed-sumtype Stage 1 — LIVE): a MakeObject whose `ty` IS a Stage-1
    // eligible sum type and that has no spreads constructs a `SumNode` (codegen's MakeObject branch
    // reads this repr and calls `sumnode_construct`). A spread cannot be packed (unknown extra
    // fields) → fall through to the boxed object. Note: at a sum-construction site `ty` is the WHOLE
    // sum type (a `Type::Union`); the codegen branch resolves the variant from the discriminant
    // literal field's StrLit value.
    if sum_type_eligible(ty) && spreads.is_empty() {
        return Repr::Packed(Layout::SumNode { sum_ty: ty.clone() });
    }
    // Stage 3 NullableRecord: a MakeObject for a `T | Null` nullable union should never appear
    // in practice (unions are formed by phi/coerce), but guard here so the oracle doesn't false-fire.
    if nullable_sealed_record(ty).is_some() || nullable_sum(ty).is_some() {
        return Repr::boxed_opaque(); // fall-safe: no such MakeObject in practice
    }
    if let Some(sf) = sealed_fields(ty) {
        let all_present =
            spreads.is_empty() && sf.keys().all(|k| fields.iter().any(|(fk, _)| fk == k));
        if all_present {
            return Repr::Packed(Layout::PackedStruct { fields: sf.clone() });
        }
    }
    Repr::boxed_opaque()
}

/// The repr the MakeArray DECIDE site (`codegen/mod.rs:1399`) produces: a Packed SEALED array when
/// `sealed_array_elem(Array(elem)).is_some()`, otherwise a heap `LinArray` pointer (a flat-scalar
/// buffer when the element is a flat scalar, a boxed `Object[]` otherwise).
///
/// NOTE: a flat-scalar ARRAY is NOT `Repr::FlatScalar` — that variant is the single-unboxed-scalar
/// PRIMITIVE (a loop counter, a field value), not a contiguous buffer. The flat-array path is the
/// pre-existing `lin_flat_array_*` representation, orthogonal to the sealed packed-vs-boxed decision
/// this pass centralizes; in Stage 2 a non-sealed array temp is left as the fail-safe `Boxed(Opaque)`
/// (nothing asserts a more specific repr on an array temp — assume sites dispatch on the array TYPE,
/// not its repr). Conflating it with `FlatScalar` was an analysis bug the Stage-2 oracle surfaced on
/// `Float64[]` literals in stdlib (`nextPair`/`applyKey`).
fn make_array_repr(elem_ty: &Type) -> Repr {
    // Reconstruct the Array(elem) view the codegen predicate gates on.
    let arr_ty = Type::Array(Box::new(elem_ty.clone()));
    if let Some(elem_fields) = sealed_array_elem(&arr_ty) {
        return Repr::Packed(Layout::PackedSealedArray {
            elem_layout: elem_fields.clone(),
        });
    }
    Repr::boxed_opaque()
}

// ---------------------------------------------------------------------------
// The analysis
// ---------------------------------------------------------------------------

/// Two type-determined seeds that name the SAME physical pointer under different reprs (a packed
/// record vs its nullable form, a `*SumNode` vs its nullable form). Such an edge must not be
/// unified into one carry class: each side keeps its own repr and codegen needs no conversion.
fn seeds_same_pointer(a: &Repr, b: &Repr) -> bool {
    match (a, b) {
        (Repr::Packed(Layout::PackedStruct { fields: f1 }),
         Repr::Packed(Layout::NullableRecord { fields: f2 })) => same_record(f1, f2) || f2.is_empty(),
        (Repr::Packed(Layout::NullableRecord { fields: f1 }),
         Repr::Packed(Layout::PackedStruct { fields: f2 })) => same_record(f1, f2) || f1.is_empty(),
        // Two NullableRecord reprs: compatible if either has empty fields (Named alias).
        (Repr::Packed(Layout::NullableRecord { fields: f1 }),
         Repr::Packed(Layout::NullableRecord { fields: f2 })) => same_record(f1, f2) || f1.is_empty() || f2.is_empty(),
        // PERFORMANCE.md § Nullable sums: a `*SumNode` arg into a `S | Null` param is the same pointer.
        (Repr::Packed(Layout::SumNode { sum_ty: s1 }),
         Repr::Packed(Layout::NullableSumNode { sum_ty: s2 })) => Type::same_sum_tags(s1, s2),
        (Repr::Packed(Layout::NullableSumNode { sum_ty: s1 }),
         Repr::Packed(Layout::SumNode { sum_ty: s2 })) => Type::same_sum_tags(s1, s2),
        _ => false,
    }
}

/// The sealed-record shape a type is seeded with, without building a `Repr`: `(nullable, fields)`
/// for a full-field `P | Null` (NullableRecord) or a sealed `P` (PackedStruct). The Named-alias
/// nullable form (`Tree | Null`, empty fields) is deliberately NOT a shape: it cannot be checked
/// against a packed record's fields here.
fn record_shape(ty: &Type) -> Option<(bool, &IndexMap<String, Type>)> {
    if let Some(f) = nullable_sealed_record(ty) {
        return Some((true, f));
    }
    sealed_fields(ty).map(|f| (false, f))
}

/// `true` iff a carry edge between temps `a` and `b` joins a packed record `P` with its nullable form
/// `P | Null` (in EITHER direction) over the very same fields — the same pointer under two reprs
/// (PackedStruct vs NullableRecord). Such an edge must not be a carry edge: unifying would widen the
/// packed producer's `MakeObject` to NullableRecord (#367), or narrow a nullable value to a packed
/// one. Each side keeps its own repr; codegen needs no conversion (both are the raw pointer).
fn record_edge_split(func: &LinFunction, a: Temp, b: Temp) -> bool {
    let (Some(ta), Some(tb)) = (func.temp_types.get(&a), func.temp_types.get(&b)) else { return false };
    match (record_shape(ta), record_shape(tb)) {
        (Some((na, fa)), Some((nb, fb))) => na != nb && Type::same_layout(fa, fb),
        _ => false,
    }
}

/// Compute the per-temp representation table for one function. Single-pass union-find over carry
/// classes (shared `carry.rs`), seed each temp at its definite producer / param / type, fold per
/// class via the lattice join, then write the class repr back to every member.
///
/// Indexed by `Temp.0`; `result[t]` is the repr of temp `t`.
pub fn analyze(func: &LinFunction) -> Vec<Repr> {
    analyze_detailed(func).result
}

/// The analysis' intermediate products, kept so the declared-repr checker and the drift report can
/// compare what each producer DECLARED with what the carry-class join RESOLVED.
pub struct Analysis {
    /// Per temp: the repr its defining instruction / param declares by itself (`Unknown` for a pure
    /// carry def: `Phi`/`Copy`/`Bind`/carry `Coerce`, which takes its carry class's repr).
    pub declared: Vec<Repr>,
    /// Per temp: the carry-class root (temps in one class share one resolved repr).
    pub class_root: Vec<u32>,
    /// Per temp: the final repr (what `analyze` returns).
    pub result: Vec<Repr>,
}

/// [`analyze`] with its intermediate products.
pub fn analyze_detailed(func: &LinFunction) -> Analysis {
    let n = func.temp_count as usize;
    if n == 0 {
        return Analysis { declared: Vec::new(), class_root: Vec::new(), result: Vec::new() };
    }

    // STEP 1 — build carry classes (representation-preserving edges only).
    let mut uf = UnionFind::new(func.temp_count);
    // PERFORMANCE.md § Nullable sums: a `*SumNode` (`S`) flowing into a `S | Null` phi / copy (or back) is the same
    // pointer, but the two classes must stay apart: the nullable class is a NullableSumNode, while
    // the `S` producer (e.g. a SumNode `MakeObject` decide site) stays a SumNode. Such an edge is
    // not unified; codegen needs no conversion (both are raw node pointers). An `S`-typed carry def
    // cut off this way is seeded SumNode by type below.
    let ns_vs_sum = |a: Temp, b: Temp| -> bool {
        match (func.temp_types.get(&a), func.temp_types.get(&b)) {
            (Some(x), Some(y)) => {
                (nullable_sum(x).is_some() && sum_type_eligible(y))
                    || (sum_type_eligible(x) && nullable_sum(y).is_some())
            }
            _ => false,
        }
    };
    let mut split_sum_defs: Vec<Temp> = Vec::new();
    // Candidate packed/nullable record edges (see `record_edge_split`), decided after seeding.
    let mut pending_record_edges: Vec<(Temp, Temp)> = Vec::new();
    // Defs that are pure carries (never a producer): Phi / Copy / Bind / carry Coerce.
    let mut carry_defs: HashSet<Temp> = HashSet::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            match instr {
                Instruction::Phi { dst, .. } | Instruction::Copy { dst, .. } | Instruction::Bind { dst, .. } => {
                    carry_defs.insert(*dst);
                }
                Instruction::Coerce { dst, from_ty, to_ty, .. } if carry::coerce_is_carry(from_ty, to_ty) => {
                    carry_defs.insert(*dst);
                }
                // A `null` constant is a valid nullable-record value, not a boxed producer.
                Instruction::Const { dst, val: Const::Null } => {
                    carry_defs.insert(*dst);
                }
                _ => {}
            }
        }
    }
    for block in &func.blocks {
        for instr in &block.instructions {
            match instr {
                Instruction::Phi { dst, incomings, .. }
                    if incomings.iter().any(|(t, _)| ns_vs_sum(*dst, *t)) =>
                {
                    for (t, _) in incomings {
                        if ns_vs_sum(*dst, *t) {
                            split_sum_defs.push(*dst);
                        } else {
                            uf.union(*dst, *t);
                        }
                    }
                }
                // A packed `P` flowing into a `P | Null` phi (or the reverse) — typically the narrowed
                // arm of `if v == null then v else ...`, which reuses the packed `val` temp while the
                // other arm Coerces it — is the same pointer under two reprs (see `record_edge_split`).
                // Whether to leave such an edge out of the class is decided after seeding (STEP 2b), once the
                // packed side's ACTUAL repr is known: a `MakeObject` with a spread or a missing field is
                // boxed, not packed.
                Instruction::Phi { dst, incomings, .. }
                    if incomings.iter().any(|(t, _)| record_edge_split(func, *dst, *t)) =>
                {
                    for (t, _) in incomings {
                        if record_edge_split(func, *dst, *t) {
                            pending_record_edges.push((*dst, *t));
                        } else {
                            uf.union(*dst, *t);
                        }
                    }
                }
                // The same for a `Copy`/`Bind` between the two forms, so the packed producer is not
                // pulled back into the nullable class one hop away.
                Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. }
                    if record_edge_split(func, *dst, *src) =>
                {
                    pending_record_edges.push((*dst, *src));
                }
                Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } if ns_vs_sum(*dst, *src) => {
                    split_sum_defs.push(*dst);
                }
                other => carry::classify_carry_edges(other, &mut uf),
            }
        }
        if let Terminator::TailCall { args, .. } = &block.terminator {
            // Self-tail-call arg i carries into param i (next iteration), UNLESS they have
            // different repr seeds (e.g. Trip/PackedStruct arg → Trip|Null/NullableRecord
            // param). A PackedStruct arg passed to a NullableRecord param is a representation-
            // COMPATIBLE identity coerce — same raw ptr, no boxing — but their seeds differ,
            // and unifying the classes would propagate NullableRecord back to the arg's MakeObject
            // (oracle disagreement) or PackedStruct forward to the param (breaking null checks).
            // In these cases we intentionally BREAK the carry edge; the TCO back-edge store in
            // codegen handles the identity coerce transparently (both are raw `ptr` in LLVM).
            for (i, a) in args.iter().enumerate() {
                if let Some((p, param_ty)) = func.user_params().get(i) {
                    let arg_ty = func.temp_types.get(a);
                    let arg_seed = arg_ty.map(type_seed).unwrap_or(Repr::boxed_opaque());
                    let param_seed = type_seed(param_ty);
                    let repr_compat = seeds_same_pointer(&arg_seed, &param_seed);
                    if !repr_compat {
                        uf.union(*a, *p);
                    }
                }
            }
        }
    }

    // STEP 2 — seed per-temp local reprs at definite producers, params, and type evidence.
    let mut seeds: Vec<Repr> = vec![Repr::Unknown; n];

    // Params: seeded by their declared type (the assume sites dispatch on type, so this is the repr
    // codegen reads a param as). A boxed-ABI param (generic-T / union / AnyVal) seeds Boxed(Opaque).
    for (p, ty) in &func.params {
        if (p.0 as usize) < n {
            seeds[p.0 as usize] = type_seed(ty);
        }
    }

    for block in &func.blocks {
        for instr in &block.instructions {
            seed_instr(instr, func, &mut seeds);
        }
    }
    for t in split_sum_defs {
        let ty = func.temp_types.get(&t).cloned().unwrap_or(Type::Null);
        if sum_type_eligible(&ty) && matches!(seeds[t.0 as usize], Repr::Unknown) {
            seeds[t.0 as usize] = Repr::Packed(Layout::SumNode { sum_ty: ty });
        }
    }
    // STEP 2b — decide the candidate packed/nullable record edges. The rule is deliberately strict:
    // an edge is split (left out of the carry class) only when BOTH sides are confirmed after
    // seeding — the packed side's class resolves to PackedStruct, and the nullable side's class
    // resolves to a NullableRecord of the same layout, or is wholly unseeded with only pure carry
    // defs (incl. `null`), so it will be type-seeded NullableRecord. Anything else unifies, as it
    // did before: a boxed producer on either side must never meet a raw pointer without a conversion.
    let mut split_record_defs: Vec<Temp> = Vec::new();
    if !pending_record_edges.is_empty() {
        let mut class_seed: HashMap<u32, Repr> = HashMap::new();
        let mut bad_roots: HashSet<u32> = HashSet::new();
        for t in 0..func.temp_count {
            let root = uf.find_raw(t);
            if !matches!(seeds[t as usize], Repr::Unknown) {
                let e = class_seed.entry(root).or_insert(Repr::Unknown);
                *e = join(e, &seeds[t as usize]);
            } else if !carry_defs.contains(&Temp(t)) {
                bad_roots.insert(root);
            }
        }
        let mut to_union: Vec<(Temp, Temp)> = Vec::new();
        for &(a, b) in &pending_record_edges {
            let a_packed = func.temp_types.get(&a).and_then(record_shape).is_some_and(|(nullable, _)| !nullable);
            let (packed_side, null_side) = if a_packed { (a, b) } else { (b, a) };
            let (pr, nr) = (uf.find_raw(packed_side.0), uf.find_raw(null_side.0));
            let packed_ok = matches!(class_seed.get(&pr), Some(Repr::Packed(Layout::PackedStruct { .. })));
            let null_ok = match class_seed.get(&nr) {
                Some(Repr::Packed(Layout::NullableRecord { fields })) => func
                    .temp_types
                    .get(&packed_side)
                    .and_then(record_shape)
                    .is_some_and(|(_, pf)| Type::same_layout(fields, pf)),
                Some(_) => false,
                None => !bad_roots.contains(&nr),
            };
            if packed_ok && null_ok {
                split_record_defs.push(null_side);
            } else {
                to_union.push((a, b));
            }
        }
        for (a, b) in to_union {
            uf.union(a, b);
        }
    }
    // A def whose record edge was split off may be left with no seeded class member (`match u is Null
    // => u else => u`: both arms are the one packed temp): its repr is then its type's. Only when
    // every OTHER member of its class is a pure carry def, though: an unseeded non-carry member (a
    // union-receiver `Index` returning `Addr | Null`, a call) is a boxed producer that must not be
    // pulled into NullableRecord. A class that already has a seeded member keeps that one — seeding
    // the def too could disagree with it and trip the declared-vs-resolved check.
    if !split_record_defs.is_empty() {
        let mut seeded_roots: HashSet<u32> = HashSet::new();
        let mut bad_roots: HashSet<u32> = HashSet::new();
        for t in 0..func.temp_count {
            let root = uf.find_raw(t);
            if !matches!(seeds[t as usize], Repr::Unknown) {
                seeded_roots.insert(root);
            } else if !carry_defs.contains(&Temp(t)) {
                bad_roots.insert(root);
            }
        }
        for t in split_record_defs {
            let root = uf.find_raw(t.0);
            if matches!(seeds[t.0 as usize], Repr::Unknown)
                && !seeded_roots.contains(&root)
                && !bad_roots.contains(&root)
            {
                if let Some(ty) = func.temp_types.get(&t) {
                    seeds[t.0 as usize] = type_seed(ty);
                    seeded_roots.insert(root);
                }
            }
        }
    }
    // PERFORMANCE.md § Nullable sums: a `S | Null` value's representation is TYPE-DETERMINED. Seed the unseeded carry defs
    // (a `Phi` / `Copy` / `Bind` typed `S | Null`) too, so a class whose only seeded members are a
    // non-null `*SumNode` (an `if b then e else null` merge) is still a NullableSumNode — never a
    // SumNode that a null could reach.
    for t in 0..func.temp_count {
        if matches!(seeds[t as usize], Repr::Unknown) {
            if let Some(sum_ty) = func.temp_types.get(&Temp(t)).and_then(nullable_sum) {
                seeds[t as usize] = Repr::Packed(Layout::NullableSumNode { sum_ty });
            }
        }
    }

    let declared = seeds.clone();

    // STEP 3 — fold per-temp seeds into per-class reprs via the lattice join.
    let mut class_repr: HashMap<u32, Repr> = HashMap::new();
    for t in 0..func.temp_count {
        let s = &seeds[t as usize];
        if matches!(s, Repr::Unknown) {
            continue;
        }
        let root = uf.find_raw(t);
        let entry = class_repr.entry(root).or_insert(Repr::Unknown);
        *entry = join(entry, s);
    }

    // Write the class repr back to every member. A temp whose class has no seed defaults to
    // Boxed(Opaque) (fail safe).
    let mut result = vec![Repr::boxed_opaque(); n];
    for t in 0..func.temp_count {
        let root = uf.find_raw(t);
        if let Some(r) = class_repr.get(&root) {
            result[t as usize] = r.clone();
        }
    }
    let class_root = (0..func.temp_count).map(|t| uf.find_raw(t)).collect();
    Analysis { declared, class_root, result }
}

/// Seed the local repr of the temp(s) defined by one instruction (STEP 2). Only DEFINITE producers
/// and type-evident defs are seeded; everything else stays `Unknown` and inherits its class fold (or
/// fails safe to Boxed at the end).
fn seed_instr(instr: &Instruction, func: &LinFunction, seeds: &mut [Repr]) {
    let set = |seeds: &mut [Repr], t: Temp, r: Repr| {
        if (t.0 as usize) < seeds.len() {
            // A def's seed is authoritative for that temp; if two producers ever defined the same
            // temp (they don't in SSA) we would join, but SSA guarantees one def, so overwrite.
            seeds[t.0 as usize] = r;
        }
    };
    match instr {
        // ---- DEFINITE PACKED / FLATSCALAR producers ----
        Instruction::MakeObject { dst, ty, fields, spreads, .. } => {
            set(seeds, *dst, make_object_repr(ty, fields, spreads));
        }
        Instruction::MakeArray { dst, elem_ty, .. } => {
            set(seeds, *dst, make_array_repr(elem_ty));
        }
        // A whole sealed-record element read by Index yields a PACKED struct REGARDLESS of whether
        // the array is packed: a packed sealed array goes through `sealed_array_materialize_elem`
        // (data.rs:347), and a BOXED sealed-record array's `arr[i]` is unboxed via
        // `unbox_tagged_val_to_type` whose sealed-target arm PROJECTS the boxed LinObject into a
        // fresh packed struct (boxing.rs:365 -> sealed_project_from). So the discriminator is the
        // RESULT type, not the array repr. A flat element is FlatScalar.
        Instruction::Index { dst, obj_ty, key_ty, result_ty, .. } => {
            if sum_type_eligible(result_ty) {
                // UNBOXED SUM TYPE (Stage 3): an `obj[k]` / `arr[i]` whose RESULT is a sum type is
                // PROJECTED back into a fresh `*SumNode` by codegen — both the array arm
                // (`sumnode_project_from_boxed`, data.rs:422) and the object/AnyVal arm
                // (`unbox_tagged_val_to_type`'s sum arm, boxing.rs:474) materialize a packed node.
                // So the dst's repr is `Packed(SumNode)`, NOT the Boxed default the missing arm left
                // it at. Without this seed the dst folds to Boxed, and the IR lowering's union-result
                // `CloneBox` (lower.rs:3514) emits `lin_tagged_clone` on the raw `*SumNode` — reading
                // offsets 0/8 (refcount/desc) as a TaggedVal tag/payload → heap-buffer-overflow on the
                // later `lin_sumnode_release`. With the seed, the CloneBox codegen's SumNode guard
                // (mod.rs:925) instead bumps the node's refcount via `lin_rc_retain`. Twin of the
                // FieldGet sum arm below (the recursive-child read). The verify Index ASSUME site only
                // constrains the OBJECT operand, never the dst, so this seed cannot trip the oracle.
                set(seeds, *dst, Repr::Packed(Layout::SumNode { sum_ty: result_ty.clone() }));
            } else if let Some(sum_ty) = nullable_sum(result_ty) {
                // PERFORMANCE.md § Nullable sums: an `S | Null` result is PROJECTED by codegen into a raw nullable
                // `*SumNode` on every receiver path (`unbox_tagged_val_to_type` /
                // `finish_owned_box_result`), so the dst is a NullableSumNode.
                set(seeds, *dst, Repr::Packed(Layout::NullableSumNode { sum_ty }));
            } else if let Some(nrfields) = nullable_sealed_record(result_ty) {
                // Stage 3 NullableRecord: a `{String: T}` typed-map index returning `T | Null`
                // yields a nullable sealed pointer. Gated on obj_ty being Type::Map so a union-
                // object index (NestedPerson|Error → Addr|Null) keeps Boxed(Opaque) repr.
                // A `(T | Null)[]` element read is projected to the raw nullable struct too
                // (codegen's array arm, #187), so it is a NullableRecord as well.
                // A string-keyed read of a record with no packed layout (an open one, a generic wrapper `{ "v": T }` with
                // `T = P | Null`, or one holding a recursive child) is
                // projected the same way (the concrete open-object arm of `compile_ir_index`).
                // A string-keyed read of a UNION receiver (`person["addr"]` over `NP | Err`) is projected the same way
                // (codegen's tag-dispatch union read finishes with the raw nullable struct, #384), so it is a
                // NullableRecord too — never a boxed value that a packed record could meet at a phi unconverted.
                if index_receiver_is_map(obj_ty) || array_like_container(obj_ty) || crate::lower::is_sealed_scalar_repr(obj_ty) || crate::lower::is_nullable_sealed_record(obj_ty) || (matches!(obj_ty, Type::Object { .. }) && crate::rc_exact::open_object_key_ty(key_ty)) || union_nullable_record_read(obj_ty, key_ty, result_ty) || anyval_int_nullable_record_read(obj_ty, key_ty, result_ty) {
                    set(seeds, *dst, Repr::Packed(Layout::NullableRecord { fields: nrfields.clone() }));
                }
            } else if is_named_nullable_union(result_ty) && (array_like_container(obj_ty) || crate::lower::is_sealed_scalar_repr(obj_ty)) {
                set(seeds, *dst, type_seed(result_ty));
            } else if let Some(f) = sealed_fields(result_ty) {
                set(seeds, *dst, Repr::Packed(Layout::PackedStruct { fields: f.clone() }));
            } else if let Some(elem_fields) = sealed_array_elem(result_ty) {
                // An index into an outer container (e.g. `P[][]` → `nest[0]` : `P[]`) where the
                // RESULT is itself a packed sealed array. The outer array is a regular LinArray
                // (P[][] is not a packed sealed array — its elements are arrays, not scalar records).
                // `unbox_tagged_val_to_type` recognises the sealed-array target type and returns the
                // stored 0xFD pointer directly, so the result IS a PackedSealedArray. Without this
                // seed the dst folded to Boxed(Opaque), disagreeing with the old gate predicate at
                // the downstream SealedArrayFieldGet oracle check → debug panic, release UAF.
                set(seeds, *dst, Repr::Packed(Layout::PackedSealedArray {
                    elem_layout: elem_fields.clone(),
                }));
            } else if let Some(s) = ScalarTy::from_type(result_ty) {
                // Flat element read (only when the array is genuinely flat — but the result type
                // already encodes that for the assume site; the oracle checks the site precisely).
                if !matches!(obj_ty, Type::FixedArray(_)) {
                    set(seeds, *dst, Repr::FlatScalar(s));
                }
            }
        }
        // A field READ of a sealed record. A SCALAR field is a flat scalar; a NESTED-SEALED field
        // (KIND_SEALED) is stored as an 8-byte POINTER to the inner packed struct, so `sealed_field_get`
        // loads that pointer and the result is itself a Packed struct (e.g. `line["a"]` : Pt). Seed both
        // so a chained `line["a"]["x"]` reads t10 (the inner Pt) as Packed at the second FieldGet.
        // `SealedArrayFieldGet` (`arr[i]["f"]` on a packed element) reads the SAME struct slot, so it
        // seeds identically — notably a nullable-record field (`R | Null`) is a raw `*R` (#269).
        Instruction::FieldGet { dst, result_ty, .. } | Instruction::SealedArrayFieldGet { dst, result_ty, .. } => {
            if let Some(s) = ScalarTy::from_type(result_ty) {
                set(seeds, *dst, Repr::FlatScalar(s));
            } else if sum_type_eligible(result_ty) {
                // UNBOXED SUM TYPE (unboxed-sumtype Stage 2): a RECURSIVE child read yields a borrowed
                // interior `*SumNode` whose repr is the child sum type's SumNode layout — so a chained
                // `evalNode(node["left"])` reads the child as Packed(SumNode) and re-enters the switch.
                set(seeds, *dst, Repr::Packed(Layout::SumNode { sum_ty: result_ty.clone() }));
            } else if let Some(sum_ty) = nullable_sum(result_ty) {
                // PERFORMANCE.md § Nullable sums: an `S | Null` field read (off a boxed object) is projected into a raw
                // nullable `*SumNode`.
                set(seeds, *dst, Repr::Packed(Layout::NullableSumNode { sum_ty }));
            } else if let Some(nrfields) = nullable_sealed_record(result_ty) {
                // SEAL-FIELD NullableRecord: a sealed heap-field whose declared type is `T | Null`
                // (e.g. `rec["addr"]` where `addr: Addr | Null`). The physical slot is a nullable
                // `*T` pointer — same as the Map-index path. Seed it so a chained `rec["addr"]["x"]`
                // correctly classifies `rec["addr"]` as Packed(NullableRecord) at the inner FieldGet,
                // satisfying the repr oracle's NullableRecord exemption for the object operand.
                set(seeds, *dst, Repr::Packed(Layout::NullableRecord { fields: nrfields.clone() }));
            } else if is_named_nullable_union(result_ty) {
                // Named-alias nullable (self-recursive): `Named("Tree") | Null`. Physically a raw
                // nullable `*sealed_T` pointer, seeded as type_seed does (resolved fields, #511).
                set(seeds, *dst, type_seed(result_ty));
            } else if let Some(elem_fields) = sealed_array_elem(result_ty) {
                // A nested sealed-record-ARRAY field (KIND_ARRAY) is stored as an 8-byte owned pointer
                // to a packed `0xFE` element buffer; `sealed_field_get` loads that pointer and the
                // result is itself a PackedSealedArray (e.g. `trip["stopTimes"]` : StopTime[]). Seed it
                // so a chained `trip["stopTimes"][i]["arrivalTime"]` reads the array as Packed at the
                // Index — without this the dst folded to Boxed while the old gate predicate + codegen
                // read it packed (the repr.rs:1068 oracle disagreement → release-build segfault on the
                // RAPTOR Trip{stopTimes:StopTime[]} shape). Mirrors `type_seed`'s array arm.
                set(seeds, *dst, Repr::Packed(Layout::PackedSealedArray {
                    elem_layout: elem_fields.clone(),
                }));
            } else if let Some(f) = sealed_fields(result_ty) {
                set(seeds, *dst, Repr::Packed(Layout::PackedStruct { fields: f.clone() }));
            }
        }
        // A single field read of a BOXED `Object[]` element: the result repr is whatever its static
        // `result_ty` implies (scalar field → FlatScalar; a String/Array field → Boxed(Opaque); a
        // nested sealed record → PackedStruct). Seed it from the type exactly like any FieldGet.
        Instruction::BoxedArrayFieldGet { dst, result_ty, .. } => {
            set(seeds, *dst, type_seed(result_ty));
        }
        // Scalar arithmetic / comparison / constants → FlatScalar.
        Instruction::Const { dst, val } => {
            let s = match val {
                Const::Int(_, ty) | Const::Float(_, ty) => ScalarTy::from_type(ty),
                _ => None,
            };
            if let Some(s) = s {
                set(seeds, *dst, Repr::FlatScalar(s));
            }
        }
        Instruction::Binary { dst, ty, .. } => {
            if let Some(s) = ScalarTy::from_type(ty) {
                set(seeds, *dst, Repr::FlatScalar(s));
            }
        }
        Instruction::Unary { dst, ty, .. } => {
            if let Some(s) = ScalarTy::from_type(ty) {
                set(seeds, *dst, Repr::FlatScalar(s));
            }
        }
        // ---- Cross-boundary reads: BOXED seeds (the dynamic boundaries the type cannot see) ----
        // A Call return is seeded by its return type's repr (`type_seed`). For the oracle's purposes
        // the call DST is not itself an old-predicate decide site, so the type seed is acceptable as
        // long as the join does not contradict an assume site reading it (conservative).
        Instruction::Call { dst, ret_ty, .. } => {
            set(seeds, *dst, type_seed(ret_ty));
        }
        Instruction::CallIntrinsic { dst, ret_ty, .. } => {
            set(seeds, *dst, type_seed(ret_ty));
        }
        // Coerce: the dst's repr is its target type's repr (a repr-changing coerce is NOT a carry
        // edge, so dst is a fresh value seeded by to_ty). A carry coerce was already unified in
        // STEP 1 and dst inherits the class.
        Instruction::Coerce { dst, to_ty, from_ty, .. } => {
            if !carry::coerce_is_carry(from_ty, to_ty) {
                // A `S | Null` sum read at the narrowed type `Null` (a `match p is Null => p` arm) lowers to the
                // RAW null pointer (`conv_nullable_sum_source`), not a boxed `Null`: it is physically a
                // NullableSumNode, so it can merge with the `S | Null` arms of the result phi (#470).
                match (to_ty, nullable_sum(from_ty)) {
                    (Type::Null, Some(sum_ty)) => set(seeds, *dst, Repr::Packed(Layout::NullableSumNode { sum_ty })),
                    _ => set(seeds, *dst, type_seed(to_ty)),
                }
            }
        }
        // Box / Unbox: explicit representation changes. Box → Boxed; Unbox → the unboxed type repr.
        Instruction::Box { dst, .. } => set(seeds, *dst, Repr::boxed_opaque()),
        Instruction::Unbox { dst, result_ty, .. } => set(seeds, *dst, type_seed(result_ty)),
        // PURE CARRY edges define a temp that is an ALIAS of its source: its repr comes from the
        // source's class fold (STEP 1 already unified them), NOT from a fresh seed. Seeding them by
        // their declared type would inject a spurious seed that, if it differed from the carried
        // value's proven repr (e.g. a Copy of a Packed struct whose dst type_seed is also Packed but
        // for a Boxed-typed alias, or any imprecision), would JOIN as a CONFLICT and wrongly demote
        // the class. So leave Copy/Bind/Phi/carry-Coerce defs UNSEEDED — they inherit the class.
        Instruction::Copy { .. } | Instruction::Bind { .. } | Instruction::Phi { .. } => {}
        // Everything else that defines a temp: seed by the temp's recorded type (the fail-safe
        // type_seed). This covers EnvCapture, GlobalValGet, CellGet, ObjectRest, CloneBox, etc.
        other => {
            let (_uses, defs) = crate::liveness::instr_use_def(other);
            for d in defs {
                if matches!(seeds.get(d.0 as usize), Some(Repr::Unknown)) {
                    let ty = func.temp_types.get(&d).cloned().unwrap_or(Type::Null);
                    seeds[d.0 as usize] = type_seed(&ty);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Stage-2 ORACLE — repr == old-predicate at every DECIDE / ASSUME site.
// ---------------------------------------------------------------------------

/// Whether two types are one type, however a recursive alias in them is spelled: `Named`, or expanded
/// to any depth. A pair met again is taken to agree.
fn same_type(a: &Type, b: &Type, seen: &mut Vec<(Type, Type)>) -> bool {
    if a == b || seen.iter().any(|(x, y)| x == a && y == b) {
        return true;
    }
    seen.push((a.clone(), b.clone()));
    match (a, b) {
        (Type::Named(n), _) => Type::alias_body(n).is_some_and(|x| same_type(&x, b, seen)),
        (_, Type::Named(n)) => Type::alias_body(n).is_some_and(|y| same_type(a, &y, seen)),
        (Type::Object { fields: x, .. }, Type::Object { fields: y, .. }) => same_fields_in(x, y, seen),
        (Type::Array(x), Type::Array(y)) => same_type(x, y, seen),
        (Type::Union(x), Type::Union(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(x, y)| same_type(x, y, seen))
        }
        _ => false,
    }
}

fn same_fields_in(a: &IndexMap<String, Type>, b: &IndexMap<String, Type>, seen: &mut Vec<(Type, Type)>) -> bool {
    a.len() == b.len() && a.iter().all(|(n, x)| b.get(n).is_some_and(|y| same_type(x, y, seen)))
}

fn same_fields(a: &IndexMap<String, Type>, b: &IndexMap<String, Type>) -> bool {
    same_fields_in(a, b, &mut Vec::new())
}

/// Is `repr` a Packed struct with exactly `fields`?
fn is_packed_struct(repr: &Repr, fields: &IndexMap<String, Type>) -> bool {
    matches!(repr, Repr::Packed(Layout::PackedStruct { fields: f }) if same_fields(f, fields))
}

/// Is `repr` a nullable record pointer with exactly `fields`?
fn is_nullable_record(repr: &Repr, fields: &IndexMap<String, Type>) -> bool {
    repr.nullable_record_fields().is_some_and(|f| same_fields(f, fields))
}

/// Is `repr` a boxed dynamic value (`Boxed(_)`)? A FieldGet READ on a boxed value whose static
/// `obj_ty` is a sealed record is a VALID combination: the value is a `TaggedVal*` box wrapping the
/// record (e.g. a `Record | Null` binding assigned a union field-index result, which stays boxed),
/// and `compile_ir_field_get`'s boxed path projects it to a packed struct before reading the field.
/// So the read-side oracle/verifier must accept it (the WRITE side has no such projection path).
fn is_boxed(repr: &Repr) -> bool {
    matches!(repr, Repr::Boxed(_))
}

/// Is `repr` a Packed sealed array whose element layout is `elem_fields`?
fn is_packed_sealed_array(repr: &Repr, elem_fields: &IndexMap<String, Type>) -> bool {
    matches!(repr, Repr::Packed(Layout::PackedSealedArray { elem_layout, .. }) if same_fields(elem_layout, elem_fields))
}

/// Is `repr` a SumNode for sum type `sum_ty`?
fn is_sumnode(repr: &Repr, sum_ty: &Type) -> bool {
    matches!(repr, Repr::Packed(Layout::SumNode { sum_ty: s }) if Type::same_sum_tags(s, sum_ty))
}

/// The Stage-2 oracle: at every site where the OLD predicates decide a representation, assert the
/// new analysis AGREES. Debug-only (callers gate with `cfg(debug_assertions)`). A disagreement is
/// either a bug in the new analysis OR a latent bug in the old predicates — it must be reconciled
/// before Stage 3 trusts the table.
///
/// Returns the list of disagreements as human-readable strings (empty == agreement). Panicking is
/// the caller's choice (the pipeline driver does `debug_assert!(disagreements.is_empty())`).
pub fn oracle_check(func: &LinFunction, repr: &[Repr]) -> Vec<String> {
    let mut bad = Vec::new();
    let fname = func.name.clone().unwrap_or_else(|| format!("fn#{}", func.id.0));
    let report = |bad: &mut Vec<String>, site: &str, t: Temp, expect: &str, got: &Repr| {
        bad.push(format!(
            "{fname}: {site} on t{} — old predicate says {expect}, repr says {got:?}",
            t.0
        ));
    };

    for block in &func.blocks {
        for instr in &block.instructions {
            match instr {
                // DECIDE: MakeObject — packed-construct iff sealed + all_present + no spread.
                Instruction::MakeObject { dst, ty, fields, spreads, .. } => {
                    let expected = make_object_repr(ty, fields, spreads);
                    let r = &repr[dst.0 as usize];
                    match &expected {
                        Repr::Packed(Layout::PackedStruct { fields: f }) => {
                            if !is_packed_struct(r, f) {
                                report(&mut bad, "MakeObject(packed)", *dst, "Packed(struct)", r);
                            }
                        }
                        Repr::Packed(Layout::SumNode { sum_ty }) => {
                            // A SumNode MakeObject may be demoted to Boxed(Opaque) by the
                            // carry-class join when two different sum types merge via a Phi (e.g.
                            // a nested if/else whose inner branch uses a sub-union result type and
                            // whose outer branch uses the full union — the two different SumNode
                            // seeds are in the same carry class and join to Boxed). Codegen
                            // handles Boxed correctly for this site (takes the LinMap path), so
                            // Boxed is an acceptable conservative outcome here.
                            if !is_sumnode(r, sum_ty) {
                                report(&mut bad, "MakeObject(sumnode)", *dst, "Packed(SumNode)", r);
                            }
                        }
                        _ => {
                            if matches!(r, Repr::Packed(_)) {
                                report(&mut bad, "MakeObject(boxed)", *dst, "Boxed", r);
                            }
                        }
                    }
                }
                // DECIDE: MakeArray — packed SEALED array vs. a (flat or boxed) heap LinArray. Only
                // the packed-sealed-array decision is a sealed packed-vs-boxed call this pass owns;
                // the flat-vs-boxed-Object[] distinction is the orthogonal pre-existing flat-array
                // path (assume sites dispatch on the array TYPE), so the oracle only asserts the
                // sealed-array case is Packed and the non-sealed case is NOT Packed.
                Instruction::MakeArray { dst, elem_ty, .. } => {
                    let expected = make_array_repr(elem_ty);
                    let r = &repr[dst.0 as usize];
                    match &expected {
                        Repr::Packed(Layout::PackedSealedArray { elem_layout, .. }) => {
                            if !is_packed_sealed_array(r, elem_layout) {
                                report(&mut bad, "MakeArray(packed)", *dst, "Packed(sealed array)", r);
                            }
                        }
                        _ => {
                            if matches!(r, Repr::Packed(_)) {
                                report(&mut bad, "MakeArray(non-sealed)", *dst, "non-Packed", r);
                            }
                        }
                    }
                }
                // ASSUME: FieldGet — object is read as a packed struct iff sealed_scalar_fields.
                // STAGE 3 swaps this site to read `func.repr`; the oracle now checks BOTH directions
                // so the swap is provably byte identical: (forward) the old predicate ⇒ repr Packed,
                // AND (reverse) repr Packed-struct ⇒ the old predicate fired (else codegen would take
                // the packed path where it previously boxed).
                //
                // Heap-field SumNode Stage 3 extension: a sealed-variant obj_ty + Packed(SumNode)
                // repr is a VALID combination — it is a direct heap-field read from a narrowed match
                // arm where the lowerer passes the narrowed (sealed) variant type as obj_ty so
                // compile_ir_field_get can compute the correct variant-specific payload offset. The
                // object is NOT a packed struct (it is a SumNode), so the old check would false-fire.
                // We exempt this: if repr is Packed(SumNode), the sealed obj_ty is a valid narrowed
                // variant hint, and the sum_type_eligible path in the per-function verify (below)
                // covers the SumNode consistency. Only Packed(struct) requires the sealed obj_ty
                // invariant, so we additionally check !is_packed_struct to avoid the contradiction.
                Instruction::FieldGet { object, obj_ty, .. } => {
                    let r = &repr[object.0 as usize];
                    match sealed_fields(obj_ty) {
                        Some(f) => {
                            // Heap-field SumNode: a sealed obj_ty with Packed(SumNode) repr is the
                            // narrowed-variant hint from the lowerer — skip the struct check.
                            // NullableRecord: a sealed obj_ty with Packed(NullableRecord) repr is the
                            // non-null then-branch object — it is physically a raw sealed ptr, same
                            // as PackedStruct. compile_ir_field_get handles it identically.
                            // Boxed: a sealed obj_ty with a Boxed repr is a TaggedVal* box wrapping the
                            // record (a `Record|Null` binding assigned a union field-index result);
                            // compile_ir_field_get's boxed path projects it to a packed struct first.
                            if r.sumnode_sum_ty().is_none()
                                && !is_nullable_record(r, f)
                                && !is_packed_struct(r, f)
                                && !is_boxed(r)
                            {
                                report(&mut bad, "FieldGet(object packed)", *object, "Packed(struct)", r);
                            }
                        }
                        None => {
                            if r.packed_struct_fields().is_some() {
                                report(&mut bad, "FieldGet(object NOT predicate-packed)", *object, "non-Packed-struct", r);
                            }
                        }
                    }
                }
                // ASSUME: FieldSet — object is written as a packed struct iff sealed_scalar_fields
                // (mirrors FieldGet, both directions).
                Instruction::FieldSet { object, obj_ty, .. } => {
                    let r = &repr[object.0 as usize];
                    match sealed_fields(obj_ty) {
                        Some(f) => {
                            if !is_packed_struct(r, f) {
                                report(&mut bad, "FieldSet(object packed)", *object, "Packed(struct)", r);
                            }
                        }
                        None => {
                            if r.packed_struct_fields().is_some() {
                                report(&mut bad, "FieldSet(object NOT predicate-packed)", *object, "non-Packed-struct", r);
                            }
                        }
                    }
                }
                // ASSUME: SealedArrayFieldGet — array is read as a packed sealed array.
                Instruction::SealedArrayFieldGet { array, arr_ty, .. } => {
                    let r = &repr[array.0 as usize];
                    match sealed_array_elem(arr_ty) {
                        Some(ef) => {
                            if !is_packed_sealed_array(r, ef) {
                                report(&mut bad, "SealedArrayFieldGet(array packed)", *array, "Packed(sealed array)", r);
                            }
                        }
                        None => {
                            if r.packed_sealed_array_layout().is_some() {
                                report(&mut bad, "SealedArrayFieldGet(array NOT predicate-packed)", *array, "non-Packed-array", r);
                            }
                        }
                    }
                }
                // ASSUME: BoxedArrayFieldGet — the array is the BOXED `Object[]` representation, so it
                // must NOT carry a packed sealed-array repr (the lowerer only emits this when the
                // element record is boxed, i.e. `sealed_array_elem` returns None).
                Instruction::BoxedArrayFieldGet { array, .. } => {
                    let r = &repr[array.0 as usize];
                    if r.packed_sealed_array_layout().is_some() {
                        report(&mut bad, "BoxedArrayFieldGet(array NOT predicate-packed)", *array, "non-Packed-array", r);
                    }
                }
                // ASSUME: Index — object read as packed sealed array (whole-element materialize).
                // STAGE 3 swaps the sealed-array gate AND the sealed-record dynamic-key gate to repr;
                // check both directions for each (packed-array and packed-struct).
                Instruction::Index { object, obj_ty, .. } => {
                    let r = &repr[object.0 as usize];
                    match sealed_array_elem(obj_ty) {
                        Some(ef) => {
                            if !is_packed_sealed_array(r, ef) {
                                report(&mut bad, "Index(object packed array)", *object, "Packed(sealed array)", r);
                            }
                        }
                        None => {
                            if r.packed_sealed_array_layout().is_some() {
                                report(&mut bad, "Index(object NOT predicate-packed-array)", *object, "non-Packed-array", r);
                            }
                        }
                    }
                    // The sealed-record (dynamic non-literal key) gate: codegen reads
                    // `obj_repr.packed_struct_fields()`. Verify repr Packed-struct iff the type is a
                    // sealed record. (A sealed-record obj reaching Index is the `p[k]` runtime-key case.)
                    match sealed_fields(obj_ty) {
                        Some(f) => {
                            // A receiver narrowed from `R | Null` stays the raw nullable record.
                            if !is_packed_struct(r, f) && !is_nullable_record(r, f) {
                                report(&mut bad, "Index(object packed struct)", *object, "Packed(struct)", r);
                            }
                        }
                        None => {
                            if r.packed_struct_fields().is_some() {
                                report(&mut bad, "Index(object NOT predicate-packed-struct)", *object, "non-Packed-struct", r);
                            }
                        }
                    }
                }
                // DECIDE/ASSUME: Push — array operand repr (packed sealed array / flat); element
                // operand repr for a packed array is a Packed struct.
                //
                // ELEMENT REPR CAVEAT: the element must be checked BOTH ways. When a sealed-record
                // element reaches the Push via a `Coerce { sealed → TypeVar(< 9001) }` (a leftover
                // checker inference variable that was never zonked to the concrete type — e.g. the
                // inner `x` param of the stdlib flatMap body), codegen boxes it via `lin_box_record`
                // (TAG_RECORD) and routes through `lin_push_dyn`, which handles TAG_RECORD→0xFD
                // correctly. In that case `repr[elem]` is `Boxed(Opaque)` — agreeing with the
                // physical value — and the oracle must NOT fire. Gate: only assert packed elem when
                // the element's own static type is a sealed record (i.e. the type itself implies
                // packed). A TypeVar/union elem type means the dynamic push path is taken.
                Instruction::CallIntrinsic { intrinsic: Intrinsic::Push, args, .. } if args.len() >= 2 => {
                    let arr = args[0];
                    let arr_ty = func.temp_types.get(&arr).cloned().unwrap_or(Type::Null);
                    if let Some(ef) = sealed_array_elem(&arr_ty) {
                        let r = &repr[arr.0 as usize];
                        if !is_packed_sealed_array(r, ef) {
                            report(&mut bad, "Push(array packed)", arr, "Packed(sealed array)", r);
                        }
                        // Only assert packed element repr when the element's own static type is
                        // a sealed struct. A TypeVar/union element is physically boxed (codegen
                        // routes it through lin_push_dyn), so Boxed(Opaque) is correct for it.
                        let elem = args[1];
                        let elem_ty = func.temp_types.get(&elem).cloned().unwrap_or(Type::Null);
                        if sealed_fields(&elem_ty).is_some() {
                            let er = &repr[elem.0 as usize];
                            if !is_packed_struct(er, ef) {
                                report(&mut bad, "Push(elem packed struct)", elem, "Packed(struct)", er);
                            }
                        }
                    }
                }
                // NOTE: IndexSet is NOT oracled here. emit_map_set / emit_sealed_array_set decide the
                // SLOT storage purely from the container's element TYPE and COERCE the value operand
                // into it at the store (a flat-scalar slot coerces a boxed AnyVal value in; a sealed
                // array slot projects a representation-mismatched RHS via sealed_project_from). The
                // value operand therefore carries its own declared `val_ty` repr (no fixed packed/flat
                // operand requirement to assert), so there is no decide-site disagreement to check —
                // confirmed by the dijkstra `Map(Int64)` += and `Map(Neighbor[])` store sites where the
                // RHS arrives as an AnyVal/boxed temp and is coerced at the slot. (Stage 3 makes those
                // coercions explicit IR; today they are emitted inside emit_map_set.)
                _ => {}
            }
        }
    }
    bad
}

// ---------------------------------------------------------------------------
// Soundness verifier — repr each opcode REQUIRES of an operand == repr[operand].
// ---------------------------------------------------------------------------

/// DEBUG/TEST-only soundness gate (design soundness gate #1). Walks every instruction, computes the
/// repr each opcode REQUIRES of each operand, and returns any mismatch with `repr[operand]`.
///
/// LOAD-BEARING. Codegen reads `func.repr[operand]` (not the static `Type`) at every repr-consuming
/// site checked here to decide the packed vs boxed load/store/free/push. A violation (an operand an
/// opcode reads as packed whose `func.repr` is NOT the matching Packed layout) means codegen would
/// emit a packed access against a value that is not physically packed: a silent representation
/// mismatch / UAF. The `debug_assert!` in [`run`] turns that into a compile-time panic. This is the
/// formal statement of the design's "a mismatch is inexpressible" invariant.
///
/// COVERED OPCODES (every repr-consuming site): the READ assume sites `FieldGet` /
/// `SealedArrayFieldGet` / `Index` (packed constant-offset load), plus the WRITE/CONSUME sites
/// `Push` (the array operand + pushed element — the exact opcode the producer/consumer DRIFT bug
/// flowed through: a boxed array pushed where codegen reads packed → garbage stride → crash; its
/// element arrives as a standalone Packed struct from the monomorphized `push$T` body, so it IS
/// asserted) and the sealed-array `IndexSet` (array operand). The IndexSet RHS *value* and a
/// map/object store decide storage from the CONTAINER and COERCE the value at the slot
/// (`sealed_project_from` projects a boxed `arr[i] = { … }` literal in), so they carry their own
/// (often Boxed) repr and are NOT asserted. Returns the violations (empty == sound).
pub fn verify(func: &LinFunction, repr: &[Repr]) -> Vec<String> {
    let mut bad = Vec::new();
    let fname = func.name.clone().unwrap_or_else(|| format!("fn#{}", func.id.0));
    // PERFORMANCE.md § Nullable sums: a `S | Null` value is TYPE-DETERMINED to be a raw nullable `*SumNode` — every
    // defined temp (and param) of that type must carry a NullableSumNode repr. A Boxed one means a
    // producer hands a `TaggedVal*` to consumers that read a node pointer; a SumNode one means a
    // null could reach a consumer that does not null-check.
    {
        let ns_ok = |t: Temp| -> bool {
            matches!(repr.get(t.0 as usize), Some(Repr::Packed(Layout::NullableSumNode { .. })))
        };
        let mut defined: Vec<Temp> = func.params.iter().map(|(p, _)| *p).collect();
        for block in &func.blocks {
            for instr in &block.instructions {
                let (_uses, defs) = crate::liveness::instr_use_def(instr);
                defined.extend(defs);
            }
        }
        for t in defined {
            if func.temp_types.get(&t).is_some_and(|ty| nullable_sum(ty).is_some()) && !ns_ok(t) {
                bad.push(format!(
                    "{fname}: `S | Null` temp t{} must be NullableSumNode, has {:?}",
                    t.0, repr.get(t.0 as usize)
                ));
            }
        }
    }
    for block in &func.blocks {
        for instr in &block.instructions {
            match instr {
                Instruction::FieldGet { object, obj_ty, .. } => {
                    if sum_type_eligible(obj_ty) {
                        if !is_sumnode(&repr[object.0 as usize], obj_ty) {
                            bad.push(format!(
                                "{fname}: FieldGet requires Packed(SumNode) of t{}, has {:?}",
                                object.0, repr[object.0 as usize]
                            ));
                        }
                    } else if let Some(f) = sealed_fields(obj_ty) {
                        // Heap-field SumNode Stage 3: a sealed obj_ty + Packed(SumNode) repr is valid
                        // (the lowerer passes the narrowed variant as obj_ty so codegen can compute
                        // the correct variant-specific payload offset — not a Packed(struct) mismatch).
                        // NullableRecord: a sealed obj_ty + Packed(NullableRecord) repr is valid in a
                        // then-branch where non-null is guaranteed; the raw sealed ptr IS the struct.
                        // Boxed: a boxed object with a sealed obj_ty is projected to a packed struct
                        // by compile_ir_field_get before the field read (the union-field-index → boxed
                        // `Record|Null` binding case) — a valid, handled combination on the READ side.
                        if repr[object.0 as usize].sumnode_sum_ty().is_none()
                            && !is_nullable_record(&repr[object.0 as usize], f)
                            && !is_packed_struct(&repr[object.0 as usize], f)
                            && !is_boxed(&repr[object.0 as usize])
                        {
                            bad.push(format!(
                                "{fname}: FieldGet requires Packed(struct) of t{}, has {:?}",
                                object.0, repr[object.0 as usize]
                            ));
                        }
                    }
                }
                // FieldSet has the SAME object-repr obligation as FieldGet: the literal-key sealed
                // field write is only emitted for a sealed-scalar record, so the object operand must
                // carry the matching Packed(struct) repr.
                Instruction::FieldSet { object, obj_ty, .. } => {
                    if let Some(f) = sealed_fields(obj_ty) {
                        if !is_packed_struct(&repr[object.0 as usize], f) {
                            bad.push(format!(
                                "{fname}: FieldSet requires Packed(struct) of t{}, has {:?}",
                                object.0, repr[object.0 as usize]
                            ));
                        }
                    }
                }
                Instruction::SealedArrayFieldGet { array, arr_ty, .. } => {
                    if let Some(ef) = sealed_array_elem(arr_ty) {
                        if !is_packed_sealed_array(&repr[array.0 as usize], ef) {
                            bad.push(format!(
                                "{fname}: SealedArrayFieldGet(array packed) on t{} — old predicate says Packed(sealed array), repr says {:?}",
                                array.0, repr[array.0 as usize]
                            ));
                        }
                    }
                }
                Instruction::Index { object, obj_ty, .. } => {
                    if let Some(ef) = sealed_array_elem(obj_ty) {
                        if !is_packed_sealed_array(&repr[object.0 as usize], ef) {
                            bad.push(format!(
                                "{fname}: Index requires Packed(sealed array) of t{}, has {:?}",
                                object.0, repr[object.0 as usize]
                            ));
                        }
                    }
                }
                // PUSH — the opcode the producer/consumer drift bug flowed through (a BOXED array
                // pushed at a site that codegen reads as PACKED → garbage `elem_stride` → crash). The
                // codegen `Intrinsic::Push` reads `arg_reprs[0].packed_sealed_array_layout()` AND
                // `arg_reprs[1].packed_struct_fields()` to choose the packed fast path, so when the
                // array operand's TYPE is a packed sealed array its repr MUST be the matching
                // Packed(sealed array). The element operand must be Packed(struct) ONLY when its own
                // static type is a sealed record — a TypeVar/union element is physically boxed
                // (codegen routes it through lin_push_dyn), so Boxed(Opaque) is the correct repr and
                // must NOT be flagged. This mirrors the codegen's dual-repr check. This arm is the
                // structural proof the drift class is now inexpressible (a debug panic, not a UAF).
                Instruction::CallIntrinsic { intrinsic: Intrinsic::Push, args, .. } if args.len() >= 2 => {
                    let arr = args[0];
                    let arr_ty = func.temp_types.get(&arr).cloned().unwrap_or(Type::Null);
                    if let Some(ef) = sealed_array_elem(&arr_ty) {
                        if !is_packed_sealed_array(&repr[arr.0 as usize], ef) {
                            bad.push(format!(
                                "{fname}: Push requires Packed(sealed array) of t{}, has {:?}",
                                arr.0, repr[arr.0 as usize]
                            ));
                        }
                        // Only require packed element repr when the element's own static type is a
                        // sealed record. A TypeVar/union element goes through lin_push_dyn (boxed).
                        let elem = args[1];
                        let elem_ty = func.temp_types.get(&elem).cloned().unwrap_or(Type::Null);
                        if sealed_fields(&elem_ty).is_some()
                            && !is_packed_struct(&repr[elem.0 as usize], ef)
                        {
                            bad.push(format!(
                                "{fname}: Push element requires Packed(struct) of t{}, has {:?}",
                                elem.0, repr[elem.0 as usize]
                            ));
                        }
                    }
                }
                // INDEXSET — `arr[i] = v` over a packed sealed array. Codegen's sealed-array set path
                // (`emit_sealed_array_set`, dispatched on the ARRAY operand's repr) reads the array as
                // a packed buffer, so the array operand MUST be Packed(sealed array) when its type is
                // one — the assertion that the destination buffer codegen writes packed bytes into is
                // physically packed. The RHS VALUE is NOT asserted: like the map/object store,
                // `emit_sealed_array_set` COERCES the value into the slot (`sealed_project_from`
                // projects a boxed/AnyVal RHS into the packed element), so the value operand legitimately
                // carries its own (often Boxed) repr — `arr[i] = { … }` builds the literal via the
                // boxed object path and projects it at the store (confirmed by the
                // `sealed_array_index_set_in_callee` corpus test, whose RHS repr is Boxed).
                Instruction::IndexSet { object, obj_ty, .. } => {
                    if let Some(ef) = sealed_array_elem(obj_ty) {
                        if !is_packed_sealed_array(&repr[object.0 as usize], ef) {
                            bad.push(format!(
                                "{fname}: IndexSet requires Packed(sealed array) of t{}, has {:?}",
                                object.0, repr[object.0 as usize]
                            ));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    bad
}

/// Run the analysis for every function in a module and STORE the result on `func.repr`
/// (Stage 3: codegen consumes this table at every packed-vs-boxed DECIDE / ASSUME site).
///
/// In debug builds this ALSO runs the Stage-2 oracle (repr == old type predicate at every site
/// where the old predicates decide a representation) as a regression check that the swap changed
/// no decisions, and the soundness verifier (no opcode reads an operand whose required physical
/// repr differs from `func.repr[operand]`). Wired into the pipeline immediately before `rc_elide`,
/// so RC sees representation-stable IR.
pub fn run(module: &mut LinModule) {
    for func in &mut module.functions {
        let analysis = analyze_detailed(func);
        if std::env::var_os("LIN_REPR_DRIFT").is_some() {
            for line in drift_report(func, &analysis) {
                eprintln!("LIN_REPR_DRIFT {line} fn={}", func.name.as_deref().unwrap_or("?"));
            }
        }
        #[cfg(debug_assertions)]
        {
            let declared = declared_violations(func, &analysis);
            debug_assert!(
                declared.is_empty(),
                "repr DECLARED-vs-RESOLVED violation(s) (a producer's declared repr was changed by the carry-class join):\n{}",
                declared.join("\n")
            );
        }
        let repr = analysis.result;
        #[cfg(debug_assertions)]
        {
            let disagreements = oracle_check(func, &repr);
            debug_assert!(
                disagreements.is_empty(),
                "repr Stage-2 ORACLE disagreement(s) (new analysis != old predicate):\n{}",
                disagreements.join("\n")
            );
            let violations = verify(func, &repr);
            debug_assert!(
                violations.is_empty(),
                "repr verifier violation(s) (opcode-required repr != repr[operand]):\n{}",
                violations.join("\n")
            );
        }
        // Stage 3: codegen now reads this table.
        func.repr = repr;
    }
}

/// Whether a call of the named symbol takes and returns `Scalar | Null` and `Scalar | Object` as
/// register pairs: every Lin function, and a runtime function declared with such a result, which the
/// lowerer names `lin_pair_*`.
pub fn has_pair_abi(symbol: &str) -> bool {
    !symbol.starts_with("lin_") || symbol.starts_with("lin_pair_")
}

/// True for the scalar member types of a flat `Scalar | Null`.
pub fn is_flat_nullable_scalar(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Bool
            | Type::Int8 | Type::Int16 | Type::Int32 | Type::IntLit(_)
            | Type::UInt8 | Type::UInt16 | Type::UInt32
            | Type::Int64 | Type::UInt64
            | Type::Float32 | Type::Float64
    )
}

/// If `ty` is exactly `Scalar | Null` (either member order), the scalar member. This is the single
/// definition of which types use the flat `{ i1, i64 }` return ABI and may be held flat in a temp.
pub fn flat_nullable_scalar(ty: &Type) -> Option<&Type> {
    let Type::Union(vs) = ty else { return None };
    match vs.as_slice() {
        [Type::Null, s] | [s, Type::Null] if is_flat_nullable_scalar(s) => Some(s),
        _ => None,
    }
}

fn same_flat_scalar(a: Option<&Type>, b: Option<&Type>) -> bool {
    match (a.and_then(flat_nullable_scalar), b.and_then(flat_nullable_scalar)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// Temps that cannot remain flat given the current candidate set `flat`. Every definition of a flat
/// temp must be flat-capable (flat-return call, `Index` of a `{ K: Scalar }` map, `Coerce` from the
/// scalar or `Null`, `Const Null`, `Phi`, `Copy`/`Bind`/`CloneBox` of a same-scalar temp) and every use flat-aware (`IsType`,
/// `Coerce` to the scalar or `Null`, `==`/`!=` against `Null`, `Retain`/`Release`, `Return` from a
/// flat-returning function). Anything else, including instructions not listed here, is reported so
/// the temp is boxed once at its definition.
fn flat_violations(func: &LinFunction, instr: &Instruction, flat: &HashSet<Temp>, out: &mut Vec<Temp>) {
    let ty_of = |t: &Temp| func.temp_types.get(t);
    let is_null_ty = |t: &Temp| matches!(ty_of(t), Some(Type::Null));
    let f = |t: &Temp| flat.contains(t);
    match instr {
        Instruction::CloneBox { dst, src, .. } => {
            if f(dst) && !same_flat_scalar(ty_of(dst), ty_of(src)) {
                out.push(*dst);
            }
            if f(src) && !f(dst) {
                out.push(*src);
            }
        }
        Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => {
            if f(dst) != f(src) || (f(dst) && !same_flat_scalar(ty_of(dst), ty_of(src))) {
                out.push(*dst);
                out.push(*src);
            }
        }
        Instruction::Phi { dst, incomings, .. } => {
            for (t, _) in incomings {
                if f(dst) {
                    let ok = (f(t) && same_flat_scalar(ty_of(t), ty_of(dst))) || is_null_ty(t);
                    if !ok {
                        out.push(*dst);
                    }
                } else if f(t) {
                    out.push(*t);
                }
            }
        }
        Instruction::Const { dst, val } => {
            if f(dst) && !matches!(val, Const::Null) {
                out.push(*dst);
            }
        }
        Instruction::Coerce { dst, src, from_ty, to_ty } => {
            if f(dst) {
                let ok = flat_nullable_scalar(to_ty)
                    .map(|s| from_ty == s || matches!(from_ty, Type::Null))
                    .unwrap_or(false);
                if !ok {
                    out.push(*dst);
                }
            }
            if f(src) {
                let ok = flat_nullable_scalar(from_ty)
                    .map(|s| to_ty == s || matches!(to_ty, Type::Null))
                    .unwrap_or(false)
                    && same_flat_scalar(ty_of(src), Some(from_ty));
                if !ok {
                    out.push(*src);
                }
            }
        }
        Instruction::Call { dst, callee, args, ret_ty } => {
            if f(dst) {
                let ok = same_flat_scalar(ty_of(dst), Some(ret_ty))
                    && match callee {
                        CallTarget::Direct(_) => true,
                        CallTarget::Named(n) => has_pair_abi(n),
                        CallTarget::Indirect(_) => false,
                    };
                if !ok {
                    out.push(*dst);
                }
            }
            out.extend(args.iter().filter(|a| f(a)).copied());
            if let CallTarget::Indirect(t) = callee {
                if f(t) {
                    out.push(*t);
                }
            }
        }
        Instruction::Index { dst, object, key, obj_ty, result_ty, .. } => {
            if f(dst) {
                let ok = same_flat_scalar(ty_of(dst), Some(result_ty))
                    && matches!(obj_ty, Type::Map { value, .. } if flat_nullable_scalar(result_ty) == Some(&**value));
                if !ok {
                    out.push(*dst);
                }
            }
            out.extend([object, key].into_iter().filter(|t| f(t)).copied());
        }
        Instruction::IsType { val, ty, .. } => {
            if f(val) {
                let sc = ty_of(val).and_then(flat_nullable_scalar);
                if !(matches!(ty, Type::Null) || sc == Some(ty)) {
                    out.push(*val);
                }
            }
        }
        Instruction::Binary { lhs, rhs, op, .. } => {
            let eq = matches!(op, lin_parse::ast::BinOp::Eq | lin_parse::ast::BinOp::NotEq);
            if f(lhs) && !(eq && is_null_ty(rhs)) {
                out.push(*lhs);
            }
            if f(rhs) && !(eq && is_null_ty(lhs)) {
                out.push(*rhs);
            }
        }
        Instruction::Retain { .. } | Instruction::Release { .. } => {}
        other => {
            let (uses, defs) = crate::liveness::instr_use_def(other);
            out.extend(uses.into_iter().chain(defs).filter(|t| f(t)));
        }
    }
}

fn flat_terminator_violations(func: &LinFunction, term: &Terminator, flat: &HashSet<Temp>, out: &mut Vec<Temp>) {
    match term {
        Terminator::Return(Some(t)) => {
            let returns_flat = flat_nullable_scalar(&func.ret_ty).is_some();
            if flat.contains(t) && !(returns_flat && same_flat_scalar(func.temp_types.get(t), Some(&func.ret_ty))) {
                out.push(*t);
            }
        }
        Terminator::CondJump { cond: t, .. } | Terminator::Switch { val: t, .. } => {
            if flat.contains(t) {
                out.push(*t);
            }
        }
        Terminator::TailCall { args, .. } => out.extend(args.iter().filter(|a| flat.contains(a)).copied()),
        Terminator::Return(None) | Terminator::Jump(_) | Terminator::Unreachable => {}
    }
}

fn flat_candidates(func: &LinFunction) -> HashSet<Temp> {
    let params: HashSet<Temp> = func.params.iter().map(|(t, _)| *t).collect();
    let mut defined: HashSet<Temp> = HashSet::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            defined.extend(crate::liveness::instr_use_def(instr).1);
        }
    }
    func.temp_types
        .iter()
        .filter(|(t, ty)| flat_nullable_scalar(ty).is_some() && defined.contains(t) && !params.contains(t))
        .map(|(t, _)| *t)
        .collect()
}

fn flat_set_violations(func: &LinFunction, flat: &HashSet<Temp>) -> Vec<Temp> {
    let mut out = Vec::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            flat_violations(func, instr, flat, &mut out);
        }
        flat_terminator_violations(func, &block.terminator, flat, &mut out);
    }
    out
}

/// The `Scalar | Null` temps of `func` that may be held flat: the greatest set closed under the
/// rules in [`flat_violations`]. Dropping a temp can drop its Copy/Phi neighbours, so this iterates
/// to a fixpoint.
pub fn flat_nullable_temps(func: &LinFunction) -> HashSet<Temp> {
    let mut flat = flat_candidates(func);
    while !flat.is_empty() {
        let bad = flat_set_violations(func, &flat);
        if bad.is_empty() {
            break;
        }
        for t in bad {
            flat.remove(&t);
        }
    }
    flat
}

/// The flat proof [`mark_flat_nullable`] made still holds: every `FlatNullable` temp only meets flat-aware
/// definitions and uses. Run at the end of the pipeline, after every pass that rewrites the IR. A temp a later
/// pass removed outright (no definition and no use left, e.g. a box/unbox pair cancelled to a `Copy`) keeps its
/// stale `FlatNullable` entry, which nothing reads, so it is not a violation.
pub fn assert_flat_nullable(module: &LinModule) {
    let violations: Vec<String> = module.functions.iter().flat_map(|f| verify_flat_nullable_in(f, true)).collect();
    assert!(violations.is_empty(), "flat-nullable proof broken by a later pass:\n{}", violations.join("\n"));
}

/// Marks every provably-flat `Scalar | Null` temp as `Repr::FlatNullable`. Runs right after `repr::run`,
/// before any ownership pass (box-shell resolution, `rc_insert`, `rc_elide`), so representation is settled
/// before ownership; [`assert_flat_nullable`] re-checks the proof at the end of the pipeline. Codegen holds a temp as a `{ i1, i64 }`
/// aggregate iff `func.repr_of(t)` is `FlatNullable`; every other `Scalar | Null` temp is a boxed
/// `TaggedVal*`, produced once at its definition.
pub fn mark_flat_nullable(module: &mut LinModule) {
    for func in &mut module.functions {
        mark_flat_nullable_fn(func);
    }
}

/// [`mark_flat_nullable`] for one function. `rc_insert` re-runs it on a function it has rewritten
/// (`materialize_union_reads`), so a `Scalar | Null` clone of a boxed read is held flat, as the same
/// `CloneBox` emitted by the lowerer would have been.
pub fn mark_flat_nullable_fn(func: &mut LinFunction) {
    let flat = flat_nullable_temps(func);
    if flat.is_empty() {
        return;
    }
    if func.repr.len() < func.temp_count as usize {
        func.repr.resize(func.temp_count as usize, Repr::boxed_opaque());
    }
    for t in &flat {
        let scalar = func.temp_types.get(t).and_then(flat_nullable_scalar).cloned().unwrap();
        func.repr[t.0 as usize] = Repr::FlatNullable { scalar };
    }
    let violations = verify_flat_nullable(func);
    assert!(
        violations.is_empty(),
        "flat-nullable verifier violation(s):\n{}",
        violations.join("\n")
    );
}

/// The first instruction or terminator of `func` that is not flat-aware for the flat temp `t` (for the report).
fn flat_offender(func: &LinFunction, flat: &HashSet<Temp>, t: Temp) -> String {
    for block in &func.blocks {
        for instr in &block.instructions {
            let mut out = Vec::new();
            flat_violations(func, instr, flat, &mut out);
            if out.contains(&t) {
                return format!("{instr:?}");
            }
        }
        let mut out = Vec::new();
        flat_terminator_violations(func, &block.terminator, flat, &mut out);
        if out.contains(&t) {
            return format!("{:?}", block.terminator);
        }
    }
    "?".into()
}

/// Every temp an instruction or terminator of `func` defines or uses, plus its parameters.
fn mentioned_temps(func: &LinFunction) -> HashSet<Temp> {
    let mut out: HashSet<Temp> = func.params.iter().map(|(t, _)| *t).collect();
    for block in &func.blocks {
        for instr in &block.instructions {
            let (uses, defs) = crate::liveness::instr_use_def(instr);
            out.extend(uses.into_iter().chain(defs));
        }
        out.extend(crate::liveness::terminator_uses(&block.terminator));
    }
    out
}

/// Re-checks the flat-nullable invariant against the stored repr table: every `FlatNullable` temp
/// is a defined, non-parameter `Scalar | Null` temp and every definition and use of it is flat-aware.
pub fn verify_flat_nullable(func: &LinFunction) -> Vec<String> {
    verify_flat_nullable_in(func, false)
}

fn verify_flat_nullable_in(func: &LinFunction, skip_removed: bool) -> Vec<String> {
    let fname = func.name.clone().unwrap_or_else(|| format!("fn#{}", func.id.0));
    let flat: HashSet<Temp> = (0..func.temp_count)
        .map(Temp)
        .filter(|t| func.repr_of(*t).is_flat_nullable())
        .collect();
    let candidates = flat_candidates(func);
    let mentioned: HashSet<Temp> = if skip_removed { mentioned_temps(func) } else { HashSet::new() };
    let mut bad = Vec::new();
    for t in &flat {
        if !candidates.contains(t) && !(skip_removed && !mentioned.contains(t)) {
            bad.push(format!("{fname}: t{} is FlatNullable but is a parameter, undefined, or not Scalar | Null", t.0));
        }
    }
    let violating: HashSet<Temp> = flat_set_violations(func, &flat).into_iter().collect();
    for t in violating {
        // a boxed temp is reported too when it meets a flat one in a `Copy` / `Phi` / `CloneBox`
        let what = if flat.contains(&t) { "is FlatNullable but has a definition or use that is not flat-aware" } else { "is boxed but is joined to a FlatNullable temp" };
        bad.push(format!("{fname}: t{} {what}: {}", t.0, flat_offender(func, &flat, t)));
    }
    bad
}

/// True iff a temp of type `ty` and representation `repr` is held as a value that is not an LLVM pointer, so a
/// guarded release of it (`ReleaseIfDistinct`) emits nothing. The representation decides when it knows; `ty` is
/// only the fallback for a temp the analysis left `Unknown` / `Bottom`. Shared by `rc_insert` (not a use) and
/// codegen (skips the release), so the two cannot disagree on a scalar-typed temp that is held boxed.
pub fn held_as_non_pointer(repr: &Repr, ty: &Type) -> bool {
    match repr {
        Repr::FlatScalar(_) | Repr::FlatNullable { .. } => true,
        Repr::Boxed(_) | Repr::Packed(_) | Repr::FlatBox { .. } | Repr::Copy(_) => false,
        Repr::Unknown | Repr::Bottom => matches!(lin_check::classify::classify(ty), lin_check::classify::TypeClass::Scalar),
    }
}

/// True iff storing a temp of representation `repr` through `IndexSet` into a container of type `obj_ty` hands a
/// boxed union to `lin_map_set{,_int,_tagged_key}` (or the record setter) as is: those copy the tag and retain
/// the payload, so the caller keeps its box and `rc_insert` models the store as a borrow. Codegen's `emit_map_set`
/// must pass a union-typed box through and release only boxes it made itself; it asserts this on the same predicate.
pub fn map_store_borrows_boxed_union(obj_ty: &Type, repr: &Repr) -> bool {
    matches!(obj_ty, Type::Map { .. } | Type::Object { .. } | Type::Named(_)) && matches!(repr, Repr::Boxed(_))
}

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;

    #[test]
    fn held_as_non_pointer_follows_the_repr_before_the_type() {
        assert!(held_as_non_pointer(&Repr::FlatScalar(ScalarTy::I32), &Type::Int32));
        assert!(held_as_non_pointer(&Repr::FlatNullable { scalar: Type::Int32 }, &Type::Null));
        assert!(!held_as_non_pointer(&Repr::boxed_opaque(), &Type::Int32), "a scalar held boxed is a pointer");
        assert!(held_as_non_pointer(&Repr::Unknown, &Type::Int32));
        assert!(!held_as_non_pointer(&Repr::Unknown, &Type::Str));
    }

    #[test]
    fn a_boxed_value_stored_into_a_map_is_a_borrow() {
        let map = Type::Map { key: Box::new(Type::Str), value: Box::new(Type::Int32), name: None };
        assert!(map_store_borrows_boxed_union(&map, &Repr::boxed_opaque()));
        assert!(!map_store_borrows_boxed_union(&map, &Repr::FlatScalar(ScalarTy::I32)));
        assert!(!map_store_borrows_boxed_union(&Type::Array(Box::new(Type::Int32)), &Repr::boxed_opaque()));
    }

    fn pt_fields() -> IndexMap<String, Type> {
        let mut m = IndexMap::new();
        m.insert("x".into(), Type::Int32);
        m.insert("y".into(), Type::Int32);
        m
    }

    fn sealed(fields: IndexMap<String, Type>) -> Type {
        Type::Object { fields: fields.into(), sealed: true, name: None }
    }

    /// Build a single-block function from a list of instructions + a return temp.
    fn func_of(instrs: Vec<Instruction>, ret: Option<Temp>, temp_count: u32, params: Vec<(Temp, Type)>) -> LinFunction {
        let mut temp_types = HashMap::new();
        for (t, ty) in &params {
            temp_types.insert(*t, ty.clone());
        }
        LinFunction {
            id: FuncId(0),
            name: Some("t".into()),
            params,
            is_closure: false,
            ret_ty: Type::Null,
            boxed_return: false,
            param_conventions: Vec::new(),
            ret_convention: Convention::Own,
            blocks: vec![BasicBlock {
                id: BlockId(0),
                label: None,
                instructions: instrs,
                terminator: Terminator::Return(ret),
                span: None,
                instr_spans: Vec::new(),
            }],
            temp_types,
            temp_count,
            intrinsic_slots: HashMap::new(),
            repr: Vec::new(),
            coverage_origin: None,
            substr_fuse: HashMap::new(),
            getset_fuse: Default::default(),
            rc_inserted: false,
            read_parent: std::collections::HashMap::new(),
            tco_exact_slots: Vec::new(),
            consumed_global_slots: Vec::new(),
            alias_boxes: Default::default(),
            borrowed_record_lists: Default::default(),
            ret_may_alias: false,
            rc_taken: Default::default(),
            never_frozen: Default::default(),
            checked_writes: Default::default(),
            interleaved_loops: Default::default(),
        }
    }

    /// A self-tail-call in a CLOSURE: params are `[env, n]` but the call's args are `[n']`. The arg
    /// must be unified with `n` (user param 0), not with the env pointer (stage 4 finding: the carry
    /// edges were off by one for closures, so a scalar counter was joined with the boxed env).
    fn closure_tail_loop(is_closure: bool) -> LinFunction {
        let mut f = func_of(
            vec![Instruction::Const { dst: Temp(2), val: Const::Int(1, Type::Int32) }],
            None,
            3,
            if is_closure {
                vec![(Temp(0), Type::Null), (Temp(1), Type::Int32)]
            } else {
                vec![(Temp(1), Type::Int32)]
            },
        );
        f.is_closure = is_closure;
        f.temp_types.insert(Temp(2), Type::Int32);
        f.blocks[0].terminator = Terminator::TailCall { args: vec![Temp(2)], fresh: vec![] };
        f
    }

    #[test]
    fn closure_tail_call_args_map_to_user_params_not_the_env() {
        for is_closure in [false, true] {
            let f = closure_tail_loop(is_closure);
            let a = analyze_detailed(&f);
            assert_eq!(a.result[1], Repr::FlatScalar(ScalarTy::I32), "counter param, closure={is_closure}");
            assert_eq!(a.result[2], Repr::FlatScalar(ScalarTy::I32), "tail arg, closure={is_closure}");
            if is_closure {
                assert_ne!(a.class_root[0], a.class_root[2], "env pointer must not join the counter's class");
            }
            assert!(declared_violations(&f, &a).is_empty());
        }
    }

    // ---- #367: a packed record meeting its nullable form across a carry edge ----

    fn rec_pn() -> (Type, Type) {
        let p = sealed(pt_fields());
        (p.clone(), Type::Union(vec![p, Type::Null]))
    }

    /// The one predicate codegen, repr and the lowerer share (#384): `Type::Union` receivers (incl. map unions), non-numeric
    /// keys, a `P | Null` result — and nothing else (a generic/Named receiver stays boxed, a numeric key is another arm).
    #[test]
    fn union_nullable_record_read_scope() {
        let (p, pn) = rec_pn();
        let u = Type::Union(vec![p.clone(), Type::Str]);
        let map_union = Type::Union(vec![Type::Map { key: Box::new(Type::Str), value: Box::new(pn.clone()), name: None }, Type::Null]);
        let lit_keys = Type::Union(vec![Type::StrLit("a".into()), Type::StrLit("b".into())]);
        assert!(union_nullable_record_read(&u, &Type::Str, &pn));
        assert!(union_nullable_record_read(&map_union, &Type::Str, &pn));
        assert!(union_nullable_record_read(&u, &lit_keys, &pn));
        assert!(union_nullable_record_read(&u, &Type::TypeVar(u32::MAX), &pn));
        assert!(!union_nullable_record_read(&u, &Type::Int32, &pn), "numeric key is another arm");
        assert!(!union_nullable_record_read(&Type::TypeVar(7), &Type::Str, &pn), "non-Union boxed receiver");
        assert!(!union_nullable_record_read(&u, &Type::Str, &p), "result must be P | Null");
    }

    /// #563: `anyval[i]` read at `P | Null` is projected by codegen (`finish_owned_box_result`), so its
    /// dst is a NullableRecord, not the Boxed default (whose release is `lin_tagged_release`).
    #[test]
    fn anyval_int_key_nullable_record_read_is_a_nullable_record() {
        let (p, pn) = rec_pn();
        let any = Type::TypeVar(u32::MAX);
        assert!(anyval_int_nullable_record_read(&any, &Type::Int64, &pn));
        assert!(!anyval_int_nullable_record_read(&any, &Type::Str, &pn), "a string key is another arm");
        assert!(!anyval_int_nullable_record_read(&any, &Type::Int64, &p), "result must be P | Null");
        assert!(!anyval_int_nullable_record_read(&Type::Array(Box::new(pn.clone())), &Type::Int64, &pn), "an array receiver is another arm");
        let instrs = vec![
            Instruction::Const { dst: Temp(1), val: Const::Int(0, Type::Int64) },
            Instruction::Index { dst: Temp(2), object: Temp(0), key: Temp(1), obj_ty: any.clone(), key_ty: Type::Int64, result_ty: pn.clone(), nonneg: false, proven_inbounds: false },
        ];
        let f = with_types(func_of(instrs, Some(Temp(2)), 3, vec![(Temp(0), any.clone())]), &[(0, any), (1, Type::Int64), (2, pn)]);
        let a = analyze_detailed(&f);
        assert!(matches!(a.result[2], Repr::Packed(Layout::NullableRecord { .. })), "{:?}", a.result);
    }

    /// Temps 0, 1: Int32 constants; temp 2: the packed `MakeObject` of `p`.
    fn packed_prologue(p: &Type) -> Vec<Instruction> {
        vec![
            Instruction::Const { dst: Temp(0), val: Const::Int(1, Type::Int32) },
            Instruction::Const { dst: Temp(1), val: Const::Int(2, Type::Int32) },
            Instruction::MakeObject {
                dst: Temp(2),
                fields: vec![("x".into(), Temp(0)), ("y".into(), Temp(1))],
                spreads: vec![],
                computed_fields: vec![],
                order: vec![],
                ty: p.clone(),
                stack: false,
            },
        ]
    }

    fn with_types(mut f: LinFunction, types: &[(u32, Type)]) -> LinFunction {
        for (t, ty) in types {
            f.temp_types.insert(Temp(*t), ty.clone());
        }
        f
    }

    fn assert_packed_and_nullable(f: &LinFunction, packed: u32, nullable: u32) {
        let a = analyze_detailed(f);
        assert!(declared_violations(f, &a).is_empty(), "{:?}", declared_violations(f, &a));
        assert!(matches!(a.result[packed as usize], Repr::Packed(Layout::PackedStruct { .. })), "{:?}", a.result);
        assert!(matches!(a.result[nullable as usize], Repr::Packed(Layout::NullableRecord { .. })), "{:?}", a.result);
    }

    /// `match u is Null => u else => u`: BOTH incomings of the nullable phi are the one packed temp.
    #[test]
    fn nullable_phi_over_the_same_packed_temp_keeps_both_reprs() {
        let (p, pn) = rec_pn();
        let mut instrs = packed_prologue(&p);
        instrs.push(Instruction::Phi { dst: Temp(3), ty: pn.clone(), incomings: vec![(Temp(2), BlockId(0)), (Temp(2), BlockId(1))] });
        let f = with_types(func_of(instrs, Some(Temp(3)), 4, vec![]), &[(0, Type::Int32), (1, Type::Int32), (2, p), (3, pn)]);
        assert_packed_and_nullable(&f, 2, 3);
    }

    /// `if v == null then v else v`: the packed temp on one arm, its `Coerce` to the nullable form
    /// on the other.
    #[test]
    fn nullable_phi_over_packed_and_its_coerce_keeps_both_reprs() {
        let (p, pn) = rec_pn();
        let mut instrs = packed_prologue(&p);
        instrs.push(Instruction::Coerce { dst: Temp(3), src: Temp(2), from_ty: p.clone(), to_ty: pn.clone() });
        instrs.push(Instruction::Phi { dst: Temp(4), ty: pn.clone(), incomings: vec![(Temp(2), BlockId(0)), (Temp(3), BlockId(1))] });
        let f = with_types(func_of(instrs, Some(Temp(4)), 5, vec![]), &[(0, Type::Int32), (1, Type::Int32), (2, p), (3, pn.clone()), (4, pn)]);
        assert_packed_and_nullable(&f, 2, 4);
    }

    /// The reverse direction: a `P | Null` incoming (an uncoerced narrowed arm) into a phi typed `P`.
    #[test]
    fn packed_phi_over_a_nullable_incoming_keeps_both_reprs() {
        let (p, pn) = rec_pn();
        let mut instrs = packed_prologue(&p);
        instrs.push(Instruction::Phi { dst: Temp(4), ty: p.clone(), incomings: vec![(Temp(3), BlockId(0)), (Temp(2), BlockId(1))] });
        let f = with_types(
            func_of(instrs, Some(Temp(4)), 5, vec![(Temp(3), pn)]),
            &[(0, Type::Int32), (1, Type::Int32), (2, p.clone()), (4, p)],
        );
        assert_packed_and_nullable(&f, 4, 3);
        let a = analyze_detailed(&f);
        assert!(matches!(a.result[2], Repr::Packed(Layout::PackedStruct { .. })));
    }

    /// A `Copy`/`Bind` between the two forms must not pull the `MakeObject` into the nullable class.
    #[test]
    fn copy_and_bind_between_packed_and_nullable_keep_both_reprs() {
        let (p, pn) = rec_pn();
        for bind in [false, true] {
            let mut instrs = packed_prologue(&p);
            instrs.push(if bind {
                Instruction::Bind { dst: Temp(3), src: Temp(2), ty: pn.clone() }
            } else {
                Instruction::Copy { dst: Temp(3), src: Temp(2) }
            });
            let f = with_types(func_of(instrs, Some(Temp(3)), 4, vec![]), &[(0, Type::Int32), (1, Type::Int32), (2, p.clone()), (3, pn.clone())]);
            assert_packed_and_nullable(&f, 2, 3);
        }
    }

    /// A nullable side whose class is seeded with an EMPTY-field (Named-alias) NullableRecord cannot be
    /// confirmed to share the packed record's layout, so the edge is not split (unified, as before).
    #[test]
    fn split_phi_is_not_seeded_when_its_class_already_has_a_seed() {
        let (p, pn) = rec_pn();
        let named_nullable = Type::Union(vec![Type::Named("Tree".into()), Type::Null]);
        let mut instrs = packed_prologue(&p);
        instrs.push(Instruction::Phi { dst: Temp(4), ty: pn, incomings: vec![(Temp(2), BlockId(0)), (Temp(3), BlockId(1))] });
        let f = with_types(
            func_of(instrs, Some(Temp(4)), 5, vec![(Temp(3), named_nullable)]),
            &[(0, Type::Int32), (1, Type::Int32), (2, p), (4, rec_pn().1)],
        );
        let a = analyze_detailed(&f);
        assert_eq!(a.class_root[2], a.class_root[4], "not split: unified as before");
    }

    /// The Named-alias nullable form (empty fields) is not provably the same layout as an arbitrary
    /// packed record, so it is NOT split off: it keeps its previous carry behaviour.
    #[test]
    fn record_edge_split_ignores_the_named_alias_form_and_different_fields() {
        let (p, pn) = rec_pn();
        let named_nullable = Type::Union(vec![Type::Named("Tree".into()), Type::Null]);
        let mut other = IndexMap::new();
        other.insert("z".to_string(), Type::Int32);
        let q = sealed(other);
        let mut f = func_of(vec![], None, 4, vec![]);
        for (t, ty) in [(0u32, p), (1, pn), (2, named_nullable), (3, q)] {
            f.temp_types.insert(Temp(t), ty);
        }
        assert!(record_edge_split(&f, Temp(0), Temp(1)));
        assert!(record_edge_split(&f, Temp(1), Temp(0)));
        assert!(!record_edge_split(&f, Temp(0), Temp(2)), "named alias is unverifiable");
        assert!(!record_edge_split(&f, Temp(1), Temp(3)), "different fields");
        assert!(!record_edge_split(&f, Temp(0), Temp(0)), "same form");
    }

    /// A `P`-typed `MakeObject` that is NOT packed (a missing field here, as a spread would be) is
    /// boxed: its edge to the nullable form must keep the old unified behaviour, never become a raw
    /// NullableRecord read of a boxed object.
    #[test]
    fn boxed_make_object_is_not_split_from_its_nullable_phi() {
        let (p, pn) = rec_pn();
        let instrs = vec![
            Instruction::Const { dst: Temp(0), val: Const::Int(1, Type::Int32) },
            Instruction::MakeObject {
                dst: Temp(1),
                fields: vec![("x".into(), Temp(0))], // `y` missing -> boxed object
                spreads: vec![],
                computed_fields: vec![],
                order: vec![],
                ty: p.clone(),
                stack: false,
            },
            Instruction::Phi { dst: Temp(2), ty: pn.clone(), incomings: vec![(Temp(1), BlockId(0)), (Temp(1), BlockId(1))] },
        ];
        let f = with_types(func_of(instrs, Some(Temp(2)), 3, vec![]), &[(0, Type::Int32), (1, p), (2, pn)]);
        let a = analyze_detailed(&f);
        assert!(matches!(a.declared[1], Repr::Boxed(_)), "{:?}", a.declared);
        assert_eq!(a.result[1], a.result[2], "boxed producer and phi stay one class");
        assert!(!matches!(a.result[2], Repr::Packed(Layout::NullableRecord { .. })), "{:?}", a.result);
    }

    /// An unseeded non-carry member (a union-receiver `Index` returning `P | Null`, boxed) must not be
    /// pulled into NullableRecord by type-seeding a split phi.
    #[test]
    fn split_phi_is_not_type_seeded_over_a_boxed_producer() {
        let (p, pn) = rec_pn();
        let mut instrs = packed_prologue(&p);
        instrs.push(Instruction::Const { dst: Temp(3), val: Const::Str("addr".into()) });
        instrs.push(Instruction::Index {
            dst: Temp(5),
            object: Temp(4),
            key: Temp(3),
            obj_ty: Type::TypeVar(7),
            key_ty: Type::Str,
            result_ty: pn.clone(),
            nonneg: false,
            proven_inbounds: false,
        });
        instrs.push(Instruction::Phi { dst: Temp(6), ty: pn.clone(), incomings: vec![(Temp(2), BlockId(0)), (Temp(5), BlockId(1))] });
        let f = with_types(
            func_of(instrs, Some(Temp(6)), 7, vec![(Temp(4), Type::TypeVar(7))]),
            &[(0, Type::Int32), (1, Type::Int32), (2, p), (3, Type::Str), (5, pn.clone()), (6, pn)],
        );
        let a = analyze_detailed(&f);
        assert!(declared_violations(&f, &a).is_empty(), "{:?}", declared_violations(&f, &a));
        assert!(!matches!(a.result[6], Repr::Packed(Layout::NullableRecord { .. })), "{:?}", a.result);
        assert!(!matches!(a.result[5], Repr::Packed(Layout::NullableRecord { .. })), "{:?}", a.result);
    }

    /// Reverse direction with a BOXED nullable side (a boxed read returning `P | Null`):
    /// the packed-typed phi must unify with it, never split.
    #[test]
    fn packed_phi_over_a_boxed_nullable_producer_is_not_split() {
        let (p, pn) = rec_pn();
        let mut instrs = packed_prologue(&p);
        instrs.push(Instruction::Const { dst: Temp(3), val: Const::Str("addr".into()) });
        instrs.push(Instruction::Index {
            dst: Temp(5), object: Temp(4), key: Temp(3),
            obj_ty: Type::TypeVar(7), key_ty: Type::Str,
            result_ty: pn.clone(), nonneg: false, proven_inbounds: false,
        });
        instrs.push(Instruction::Phi { dst: Temp(6), ty: p.clone(), incomings: vec![(Temp(5), BlockId(0)), (Temp(2), BlockId(1))] });
        let f = with_types(
            func_of(instrs, Some(Temp(6)), 7, vec![(Temp(4), Type::TypeVar(7))]),
            &[(0, Type::Int32), (1, Type::Int32), (2, p.clone()), (3, Type::Str), (5, pn), (6, p)],
        );
        let a = analyze_detailed(&f);
        assert_eq!(a.class_root[5], a.class_root[6], "boxed nullable and packed phi stay one class");
        assert_eq!(a.class_root[2], a.class_root[6]);
    }

    #[test]
    fn declared_violation_is_reported_when_the_join_overrides_a_producer() {
        // Two producers declaring different reprs in one carry class (a phi over a scalar and a
        // boxed value): the join demotes the scalar, which the checker must report.
        let mut f = func_of(
            vec![
                Instruction::Const { dst: Temp(0), val: Const::Int(1, Type::Int32) },
                Instruction::Phi { dst: Temp(2), incomings: vec![(Temp(0), BlockId(0)), (Temp(1), BlockId(0))], ty: Type::Int32 },
            ],
            Some(Temp(2)),
            3,
            vec![(Temp(1), Type::Union(vec![Type::Int32, Type::Null]))],
        );
        f.temp_types.insert(Temp(0), Type::Int32);
        f.temp_types.insert(Temp(2), Type::Int32);
        let a = analyze_detailed(&f);
        assert!(!declared_violations(&f, &a).is_empty(), "{:?}", a.result);
    }

    #[test]
    fn make_object_sealed_all_present_is_packed() {
        let pt = sealed(pt_fields());
        let instrs = vec![
            Instruction::Const { dst: Temp(0), val: Const::Int(1, Type::Int32) },
            Instruction::Const { dst: Temp(1), val: Const::Int(2, Type::Int32) },
            Instruction::MakeObject {
                dst: Temp(2),
                fields: vec![("x".into(), Temp(0)), ("y".into(), Temp(1))],
                spreads: vec![],
                computed_fields: vec![],
                order: vec![],
                ty: pt.clone(),
                stack: false,
            },
        ];
        let f = func_of(instrs, Some(Temp(2)), 3, vec![]);
        let repr = analyze(&f);
        assert!(matches!(repr[2], Repr::Packed(Layout::PackedStruct { .. })));
        assert!(oracle_check(&f, &repr).is_empty());
        assert!(verify(&f, &repr).is_empty());
    }

    fn shape_union() -> Type {
        // type Shape = { kind: "circle", r: Int32 } | { kind: "square", side: Int32 }
        let mut circle = IndexMap::new();
        circle.insert("kind".into(), Type::StrLit("circle".into()));
        circle.insert("r".into(), Type::Int32);
        let mut square = IndexMap::new();
        square.insert("kind".into(), Type::StrLit("square".into()));
        square.insert("side".into(), Type::Int32);
        Type::Union(vec![
            Type::Object { fields: circle.into(), sealed: true, name: None },
            Type::Object { fields: square.into(), sealed: true, name: None },
        ])
    }

    #[test]
    fn sum_type_gate_accepts_scalar_variants() {
        assert!(super::sum_type_eligible(&shape_union()));
        assert_eq!(super::sum_type_discriminant_of(&shape_union()).as_deref(), Some("kind"));
    }

    #[test]
    fn sum_type_gate_accepts_heap_field_variant() {
        // Stage 3: a variant with a String (eligible heap) field is now SumNode-eligible.
        // The gate admits String/Array/nested-sealed fields; the descriptor drop walk and
        // materializer handle heap-field RC. Only truly ineligible fields (union/Named-non-self/
        // unsupported heap types) fall back to boxed.
        let mut a = IndexMap::new();
        a.insert("kind".into(), Type::StrLit("a".into()));
        a.insert("name".into(), Type::Str);
        let mut b = IndexMap::new();
        b.insert("kind".into(), Type::StrLit("b".into()));
        b.insert("n".into(), Type::Int32);
        let u = Type::Union(vec![
            Type::Object { fields: a.into(), sealed: true, name: None },
            Type::Object { fields: b.into(), sealed: true, name: None },
        ]);
        assert!(super::sum_type_eligible(&u), "String-field variant is eligible (Stage 3)");
        assert_eq!(super::sum_type_discriminant_of(&u).as_deref(), Some("kind"));
    }

    #[test]
    fn sum_type_gate_rejects_non_sealed_heap_field_variant() {
        // A variant with a non-sealed Union/TypeVar field is still ineligible (not an is_sealed_field).
        let mut a = IndexMap::new();
        a.insert("kind".into(), Type::StrLit("a".into()));
        a.insert("data".into(), Type::TypeVar(0)); // generic/unknown type — not packable
        let mut b = IndexMap::new();
        b.insert("kind".into(), Type::StrLit("b".into()));
        b.insert("n".into(), Type::Int32);
        let u = Type::Union(vec![
            Type::Object { fields: a.into(), sealed: true, name: None },
            Type::Object { fields: b.into(), sealed: true, name: None },
        ]);
        assert!(!super::sum_type_eligible(&u), "TypeVar/generic field must keep union boxed");
    }

    #[test]
    fn sum_type_gate_rejects_no_distinct_discriminant() {
        // No shared distinct StrLit key → boxed.
        let mut a = IndexMap::new();
        a.insert("x".into(), Type::Int32);
        let mut b = IndexMap::new();
        b.insert("y".into(), Type::Int32);
        let u = Type::Union(vec![
            Type::Object { fields: a.into(), sealed: true, name: None },
            Type::Object { fields: b.into(), sealed: true, name: None },
        ]);
        assert!(!super::sum_type_eligible(&u));
    }

    /// The canonical recursive `Ast` union as it reaches the gate (the checker leaves the recursive
    /// child as `Named("Ast")`): `Num | BinOp` with `BinOp.left/right : Named("Ast")`. Registered
    /// as the sum alias `Ast`, as the checker does for every top-level alias (a recursive sum is
    /// only eligible when its self-name names it, #163).
    fn ast_union() -> Type {
        let ast = ast_union_unregistered();
        assert!(Type::register_sum_alias("Ast", &ast));
        ast
    }

    fn ast_union_unregistered() -> Type {
        let mut num = IndexMap::new();
        num.insert("kind".into(), Type::StrLit("num".into()));
        num.insert("value".into(), Type::Int32);
        let mut binop = IndexMap::new();
        binop.insert("kind".into(), Type::StrLit("op".into()));
        binop.insert("left".into(), Type::Named("Ast".into()));
        binop.insert("right".into(), Type::Named("Ast".into()));
        Type::Union(vec![
            Type::Object { fields: num.into(), sealed: true, name: None },
            Type::Object { fields: binop.into(), sealed: true, name: None },
        ])
    }

    #[test]
    fn sum_type_gate_accepts_recursive_self_child() {
        // Stage 2: a self-recursive sum type (recursive `Named` children) is eligible, with self-name
        // `Ast` detected env-free as the unique `Named` appearing in a variant field.
        let ast = ast_union();
        assert!(super::sum_type_eligible(&ast), "recursive sum type must be eligible");
        assert_eq!(super::sum_type_discriminant_of(&ast).as_deref(), Some("kind"));
        assert_eq!(super::sum_recursive_self_name(&ast).as_deref(), Some("Ast"));
    }

    #[test]
    fn sum_type_gate_admits_recursive_sub_union() {
        // #163: a sub-union whose `Named` children name a DIFFERENT sum (`Neg | Add` of
        // `Ex = Num | Neg | Add`) is not a sum of its own layout: it stays boxed.
        let leaf = |k: &str| {
            let mut f = IndexMap::new();
            f.insert("k".into(), Type::StrLit(k.into()));
            f
        };
        let mut num = leaf("num");
        num.insert("v".into(), Type::Int32);
        let mut neg = leaf("neg");
        neg.insert("x".into(), Type::Named("Ex163".into()));
        let mut add = leaf("add");
        add.insert("l".into(), Type::Named("Ex163".into()));
        add.insert("r".into(), Type::Named("Ex163".into()));
        let obj = |f: IndexMap<String, Type>| Type::Object { fields: f.into(), sealed: true, name: None };
        let ex = Type::Union(vec![obj(num), obj(neg.clone()), obj(add.clone())]);
        assert!(Type::register_sum_alias("Ex163", &ex));
        assert!(super::sum_type_eligible(&ex));
        let op = Type::Union(vec![obj(neg), obj(add)]);
        assert!(super::sum_type_eligible(&op), "a recursive sub-union shares its sum layout");
        assert!(Type::same_sum_tags(&op, &ex));
    }

    #[test]
    fn sum_type_gate_rejects_two_distinct_named_children() {
        // Mutual recursion / a foreign Named alongside the self-reference → >1 distinct Named name →
        // `sum_recursive_self_name` is None → those Named fields fail the scalar check → boxed.
        let mut a = IndexMap::new();
        a.insert("kind".into(), Type::StrLit("a".into()));
        a.insert("next".into(), Type::Named("A".into()));
        let mut b = IndexMap::new();
        b.insert("kind".into(), Type::StrLit("b".into()));
        b.insert("other".into(), Type::Named("B".into())); // a SECOND distinct Named
        let u = Type::Union(vec![
            Type::Object { fields: a.into(), sealed: true, name: None },
            Type::Object { fields: b.into(), sealed: true, name: None },
        ]);
        assert!(super::sum_recursive_self_name(&u).is_none(), "two distinct Names → no self-name");
        assert!(!super::sum_type_eligible(&u), "ambiguous recursion must be boxed (fail-safe)");
    }

    #[test]
    fn sum_type_recursive_param_is_sumnode() {
        // A recursive sum-typed PARAM seeds Packed(SumNode); the recursive-child FieldGet result
        // (typed as the child sum type) also seeds Packed(SumNode) so the recursion re-enters the
        // SumNode path. (Layout key is the whole canonical recursive union.)
        let ast = ast_union();
        let instrs = vec![Instruction::FieldGet {
            dst: Temp(1),
            object: Temp(0),
            field: "left".into(),
            obj_ty: ast.clone(),
            result_ty: ast.clone(),
        }];
        let f = func_of(instrs, Some(Temp(1)), 2, vec![(Temp(0), ast.clone())]);
        let repr = analyze(&f);
        assert!(
            matches!(&repr[0], Repr::Packed(Layout::SumNode { sum_ty }) if sum_ty == &ast),
            "recursive sum param must be Packed(SumNode), got {:?}", repr[0]
        );
        assert!(
            matches!(&repr[1], Repr::Packed(Layout::SumNode { sum_ty }) if sum_ty == &ast),
            "recursive child FieldGet result must be Packed(SumNode), got {:?}", repr[1]
        );
    }

    #[test]
    fn sum_type_seed_live_packs_construction() {
        // STAGE 1 (LIVE): the SumNode seed is enabled and the call ABI wired. A sum-type construction
        // (a sealed-variant literal of an eligible sum type, no spread) is labelled `Packed(SumNode)`
        // so codegen emits `sumnode_construct`. The gate itself is proven by
        // `sum_type_gate_accepts_scalar_variants`.
        let shape = shape_union();
        let instrs = vec![
            Instruction::Const { dst: Temp(0), val: Const::Int(5, Type::Int32) },
            Instruction::Const { dst: Temp(1), val: Const::Str("circle".into()) },
            Instruction::MakeObject {
                dst: Temp(2),
                fields: vec![("kind".into(), Temp(1)), ("r".into(), Temp(0))],
                spreads: vec![],
                computed_fields: vec![],
                order: vec![],
                ty: shape.clone(),
                stack: false,
            },
        ];
        let f = func_of(instrs, Some(Temp(2)), 3, vec![]);
        let repr = analyze(&f);
        assert!(
            matches!(&repr[2], Repr::Packed(Layout::SumNode { sum_ty }) if sum_ty == &shape),
            "seed live: sum literal must be Packed(SumNode), got {:?}",
            repr[2]
        );
        // Oracle + verify must hold with the live seed.
        assert!(oracle_check(&f, &repr).is_empty());
        assert!(verify(&f, &repr).is_empty());
    }

    #[test]
    fn sum_type_param_is_sumnode_and_fieldget_verifies() {
        // A sum-typed PARAM is seeded Packed(SumNode) (the callee reads it as a SumNode pointer — the
        // call ABI). A FieldGet on it (after narrowing, obj_ty is the sum type) requires SumNode of
        // the same type, which verify proves.
        let shape = shape_union();
        let instrs = vec![Instruction::FieldGet {
            dst: Temp(1),
            object: Temp(0),
            field: "r".into(),
            obj_ty: shape.clone(),
            result_ty: Type::Int32,
        }];
        let f = func_of(instrs, Some(Temp(1)), 2, vec![(Temp(0), shape.clone())]);
        let repr = analyze(&f);
        assert!(
            matches!(&repr[0], Repr::Packed(Layout::SumNode { sum_ty }) if sum_ty == &shape),
            "sum param must be Packed(SumNode), got {:?}",
            repr[0]
        );
        assert!(verify(&f, &repr).is_empty(), "FieldGet on a SumNode param must verify");
    }

    #[test]
    fn make_object_field_omitted_is_boxed() {
        // A sealed type whose literal OMITS a field → codegen boxes; repr must agree (not Packed).
        let pt = sealed(pt_fields());
        let instrs = vec![
            Instruction::Const { dst: Temp(0), val: Const::Int(1, Type::Int32) },
            Instruction::MakeObject {
                dst: Temp(1),
                fields: vec![("x".into(), Temp(0))], // "y" omitted
                spreads: vec![],
                computed_fields: vec![],
                order: vec![],
                ty: pt,
                stack: false,
            },
        ];
        let f = func_of(instrs, Some(Temp(1)), 2, vec![]);
        let repr = analyze(&f);
        assert!(!matches!(repr[1], Repr::Packed(_)), "omitted-field literal must not be Packed");
        assert!(oracle_check(&f, &repr).is_empty());
    }

    #[test]
    fn flat_scalar_array_is_not_flatscalar_repr() {
        // A Float64[] literal is a heap LinArray buffer, NOT the single-scalar FlatScalar repr.
        let instrs = vec![
            Instruction::Const { dst: Temp(0), val: Const::Float(1.0, Type::Float64) },
            Instruction::Const { dst: Temp(1), val: Const::Float(2.0, Type::Float64) },
            Instruction::MakeArray { dst: Temp(2), elements: vec![Temp(0), Temp(1)], spreads: vec![], elem_ty: Type::Float64 },
        ];
        let f = func_of(instrs, Some(Temp(2)), 3, vec![]);
        let repr = analyze(&f);
        assert!(!matches!(repr[2], Repr::FlatScalar(_)), "flat array temp must not be FlatScalar");
        assert!(!matches!(repr[2], Repr::Packed(_)), "flat (non-sealed) array must not be Packed");
        assert!(oracle_check(&f, &repr).is_empty());
    }

    #[test]
    fn packed_carries_through_copy() {
        let pt = sealed(pt_fields());
        let instrs = vec![
            Instruction::Const { dst: Temp(0), val: Const::Int(1, Type::Int32) },
            Instruction::Const { dst: Temp(1), val: Const::Int(2, Type::Int32) },
            Instruction::MakeObject {
                dst: Temp(2),
                fields: vec![("x".into(), Temp(0)), ("y".into(), Temp(1))],
                spreads: vec![],
                computed_fields: vec![],
                order: vec![],
                ty: pt.clone(),
                stack: false,
            },
            Instruction::Copy { dst: Temp(3), src: Temp(2) },
            Instruction::FieldGet { dst: Temp(4), object: Temp(3), field: "x".into(), obj_ty: pt, result_ty: Type::Int32 },
        ];
        let f = func_of(instrs, Some(Temp(4)), 5, vec![]);
        let repr = analyze(&f);
        // The copied temp carries the packed repr, so the FieldGet object operand is Packed.
        assert!(matches!(repr[3], Repr::Packed(Layout::PackedStruct { .. })));
        assert!(matches!(repr[4], Repr::FlatScalar(ScalarTy::I32)));
        assert!(oracle_check(&f, &repr).is_empty());
        assert!(verify(&f, &repr).is_empty());
    }

    #[test]
    fn nested_sealed_field_read_is_packed() {
        // line["a"] where Line = { a: Pt, b: Pt } yields a Packed Pt struct (KIND_SEALED ptr load).
        let pt = sealed(pt_fields());
        let mut line_f = IndexMap::new();
        line_f.insert("a".into(), pt.clone());
        line_f.insert("b".into(), pt.clone());
        let line = sealed(line_f);
        let instrs = vec![
            Instruction::FieldGet { dst: Temp(1), object: Temp(0), field: "a".into(), obj_ty: line.clone(), result_ty: pt.clone() },
            Instruction::FieldGet { dst: Temp(2), object: Temp(1), field: "x".into(), obj_ty: pt, result_ty: Type::Int32 },
        ];
        let f = func_of(instrs, Some(Temp(2)), 3, vec![(Temp(0), line)]);
        let repr = analyze(&f);
        assert!(matches!(repr[1], Repr::Packed(Layout::PackedStruct { .. })), "nested sealed field read must be Packed");
        assert!(oracle_check(&f, &repr).is_empty());
        assert!(verify(&f, &repr).is_empty());
    }

    #[test]
    fn verify_catches_push_repr_drift() {
        // THE structural proof the producer/consumer DRIFT class is now a debug panic, not a silent
        // UAF: a `Push` whose array operand's TYPE is a packed sealed array but whose actual repr is
        // Boxed (the calc-lexer `scan(.., [])` shape — a boxed `[]` flowing into a packed `T[]` param)
        // is flagged by `verify`. Construct that exact mismatch by HAND (a param typed `Pt[]` but
        // seeded Boxed) and assert verify reports it. Before the verify extension this site was a
        // blind spot — the bug was only catchable under ASan at runtime.
        let pt = sealed(pt_fields());
        let arr_ty = Type::Array(Box::new(pt.clone()));
        let instrs = vec![
            // t1 = a fresh packed Pt element to push.
            Instruction::Const { dst: Temp(1), val: Const::Int(1, Type::Int32) },
            Instruction::Const { dst: Temp(2), val: Const::Int(2, Type::Int32) },
            Instruction::MakeObject {
                dst: Temp(3),
                fields: vec![("x".into(), Temp(1)), ("y".into(), Temp(2))],
                spreads: vec![],
                computed_fields: vec![],
                order: vec![],
                ty: pt.clone(),
                stack: false,
            },
            Instruction::CallIntrinsic {
                dst: Temp(4),
                intrinsic: Intrinsic::Push,
                args: vec![Temp(0), Temp(3)],
                ret_ty: Type::Null,
            },
        ];
        let f = func_of(instrs, None, 5, vec![(Temp(0), arr_ty.clone())]);
        // Hand-build a repr table where the ARRAY operand t0 is wrongly Boxed (the drift) while the
        // pushed element t3 is correctly Packed.
        let mut repr = analyze(&f);
        repr[0] = Repr::boxed_opaque();
        let violations = verify(&f, &repr);
        assert!(
            violations.iter().any(|v| v.contains("Push requires Packed(sealed array) of t0")),
            "verify must flag the boxed-array Push drift, got: {violations:?}"
        );
        // And the well-typed analysis result (t0 seeded Packed from its param type) is clean.
        let clean = analyze(&f);
        assert!(verify(&f, &clean).is_empty(), "well-typed Push must verify clean");
    }

    fn int_or_null() -> Type {
        Type::Union(vec![Type::Int32, Type::Null])
    }

    fn flat_fn(instrs: Vec<Instruction>, ret: Option<Temp>, types: &[(u32, Type)], ret_ty: Type) -> LinFunction {
        let mut f = func_of(instrs, ret, types.len() as u32, vec![]);
        for (t, ty) in types {
            f.temp_types.insert(Temp(*t), ty.clone());
        }
        f.ret_ty = ret_ty;
        f
    }

    fn flat_call(dst: u32) -> Instruction {
        Instruction::Call {
            dst: Temp(dst),
            callee: CallTarget::Direct(FuncId(7)),
            args: vec![],
            ret_ty: int_or_null(),
        }
    }

    fn mark(f: &mut LinFunction) -> HashSet<Temp> {
        let flat = flat_nullable_temps(f);
        f.repr = vec![Repr::boxed_opaque(); f.temp_count as usize];
        for t in &flat {
            f.repr[t.0 as usize] = Repr::FlatNullable { scalar: Type::Int32 };
        }
        flat
    }

    #[test]
    fn flat_predicate_accepts_either_member_order_only() {
        assert_eq!(flat_nullable_scalar(&int_or_null()), Some(&Type::Int32));
        assert_eq!(flat_nullable_scalar(&Type::Union(vec![Type::Null, Type::Float64])), Some(&Type::Float64));
        assert!(flat_nullable_scalar(&Type::Union(vec![Type::Int32, Type::Str, Type::Null])).is_none());
        assert!(flat_nullable_scalar(&Type::Union(vec![Type::Int32, Type::Int64])).is_none());
        assert!(flat_nullable_scalar(&Type::Union(vec![Type::Str, Type::Null])).is_none());
        assert!(flat_nullable_scalar(&Type::Int32).is_none());
    }

    #[test]
    fn flat_call_returned_from_flat_fn_is_flat() {
        let mut f = flat_fn(vec![flat_call(0)], Some(Temp(0)), &[(0, int_or_null())], int_or_null());
        assert!(mark(&mut f).contains(&Temp(0)));
        assert!(verify_flat_nullable(&f).is_empty());
    }

    #[test]
    fn flat_call_returned_from_non_flat_fn_is_boxed() {
        let wide = Type::Union(vec![Type::Int32, Type::Str, Type::Null]);
        let mut f = flat_fn(vec![flat_call(0)], Some(Temp(0)), &[(0, int_or_null())], wide);
        assert!(mark(&mut f).is_empty());
    }

    #[test]
    fn flat_call_used_as_call_argument_is_boxed() {
        let instrs = vec![
            flat_call(0),
            Instruction::Call {
                dst: Temp(1),
                callee: CallTarget::Named("g".into()),
                args: vec![Temp(0)],
                ret_ty: Type::Int32,
            },
        ];
        let mut f = flat_fn(instrs, Some(Temp(1)), &[(0, int_or_null()), (1, Type::Int32)], Type::Int32);
        assert!(mark(&mut f).is_empty());
    }

    #[test]
    fn flat_call_compared_with_null_and_is_checked_stays_flat() {
        let instrs = vec![
            flat_call(0),
            Instruction::Const { dst: Temp(1), val: Const::Null },
            Instruction::Binary {
                dst: Temp(2),
                op: lin_parse::ast::BinOp::NotEq,
                lhs: Temp(0),
                rhs: Temp(1),
                operand_ty: int_or_null(),
                ty: Type::Bool,
            },
            Instruction::IsType { dst: Temp(3), val: Temp(0), ty: Type::Int32 },
            Instruction::Release { val: Temp(0), ty: int_or_null() },
        ];
        let types = [(0, int_or_null()), (1, Type::Null), (2, Type::Bool), (3, Type::Bool)];
        let mut f = flat_fn(instrs, Some(Temp(2)), &types, Type::Bool);
        assert!(mark(&mut f).contains(&Temp(0)));
    }

    fn map_of(value: Type) -> Type {
        Type::Map { key: Box::new(Type::Str), value: Box::new(value), name: None }
    }

    fn map_index(dst: u32, obj_ty: Type) -> Instruction {
        Instruction::Index {
            dst: Temp(dst),
            object: Temp(8),
            key: Temp(9),
            obj_ty,
            key_ty: Type::Str,
            result_ty: int_or_null(),
            nonneg: false,
            proven_inbounds: false,
        }
    }

    fn null_check(dst: u32, lhs: u32, null: u32) -> Vec<Instruction> {
        vec![
            Instruction::Const { dst: Temp(null), val: Const::Null },
            Instruction::Binary {
                dst: Temp(dst),
                op: lin_parse::ast::BinOp::NotEq,
                lhs: Temp(lhs),
                rhs: Temp(null),
                operand_ty: int_or_null(),
                ty: Type::Bool,
            },
        ]
    }

    #[test]
    fn map_index_compared_with_null_is_flat() {
        let mut instrs = vec![map_index(0, map_of(Type::Int32))];
        instrs.extend(null_check(2, 0, 1));
        let types = [(0, int_or_null()), (1, Type::Null), (2, Type::Bool)];
        let mut f = flat_fn(instrs, Some(Temp(2)), &types, Type::Bool);
        assert!(mark(&mut f).contains(&Temp(0)));
        assert!(verify_flat_nullable(&f).is_empty());
    }

    #[test]
    fn map_index_with_a_different_value_type_is_boxed() {
        let mut instrs = vec![map_index(0, map_of(Type::Int64))];
        instrs.extend(null_check(2, 0, 1));
        let types = [(0, int_or_null()), (1, Type::Null), (2, Type::Bool)];
        let mut f = flat_fn(instrs, Some(Temp(2)), &types, Type::Bool);
        assert!(mark(&mut f).is_empty());
    }

    #[test]
    fn map_index_of_a_non_map_is_boxed() {
        let mut instrs = vec![map_index(0, Type::Array(Box::new(Type::Int32)))];
        instrs.extend(null_check(2, 0, 1));
        let types = [(0, int_or_null()), (1, Type::Null), (2, Type::Bool)];
        let mut f = flat_fn(instrs, Some(Temp(2)), &types, Type::Bool);
        assert!(mark(&mut f).is_empty());
    }

    #[test]
    fn map_index_used_as_call_argument_is_boxed() {
        let instrs = vec![
            map_index(0, map_of(Type::Int32)),
            Instruction::Call {
                dst: Temp(1),
                callee: CallTarget::Named("g".into()),
                args: vec![Temp(0)],
                ret_ty: Type::Int32,
            },
        ];
        let mut f = flat_fn(instrs, Some(Temp(1)), &[(0, int_or_null()), (1, Type::Int32)], Type::Int32);
        assert!(mark(&mut f).is_empty());
    }

    #[test]
    fn flat_call_in_arithmetic_or_wider_coerce_is_boxed() {
        let wide = Type::Union(vec![Type::Int32, Type::Str, Type::Null]);
        let instrs = vec![
            flat_call(0),
            Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: int_or_null(), to_ty: wide.clone() },
        ];
        let mut f = flat_fn(instrs, Some(Temp(1)), &[(0, int_or_null()), (1, wide.clone())], wide);
        assert!(mark(&mut f).is_empty());
    }

    #[test]
    fn phi_of_boxed_neighbour_demotes_the_whole_component() {
        let types = [(0, int_or_null()), (1, int_or_null()), (2, int_or_null())];
        let instrs = vec![
            flat_call(0),
            Instruction::Call {
                dst: Temp(1),
                callee: CallTarget::Indirect(Temp(9)),
                args: vec![],
                ret_ty: int_or_null(),
            },
            Instruction::Phi { dst: Temp(2), ty: int_or_null(), incomings: vec![(Temp(0), BlockId(0)), (Temp(1), BlockId(0))] },
        ];
        let mut f = flat_fn(instrs, Some(Temp(2)), &types, int_or_null());
        assert!(mark(&mut f).is_empty());
    }

    #[test]
    fn flat_param_is_never_flat() {
        let mut f = func_of(vec![], Some(Temp(0)), 1, vec![(Temp(0), int_or_null())]);
        f.ret_ty = int_or_null();
        assert!(mark(&mut f).is_empty());
    }

    #[test]
    fn verifier_rejects_flat_temp_with_non_flat_aware_use() {
        let instrs = vec![
            flat_call(0),
            Instruction::Call {
                dst: Temp(1),
                callee: CallTarget::Named("g".into()),
                args: vec![Temp(0)],
                ret_ty: Type::Int32,
            },
        ];
        let mut f = flat_fn(instrs, Some(Temp(1)), &[(0, int_or_null()), (1, Type::Int32)], Type::Int32);
        f.repr = vec![Repr::boxed_opaque(); 2];
        f.repr[0] = Repr::FlatNullable { scalar: Type::Int32 };
        assert_eq!(verify_flat_nullable(&f).len(), 1);
    }

    #[test]
    fn end_of_pipeline_check_ignores_a_removed_temp_but_not_a_dangling_use() {
        let types = [(0, int_or_null()), (1, Type::Int32)];
        let coerce = Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: int_or_null(), to_ty: Type::Int32 };
        let mut f = flat_fn(vec![flat_call(0), coerce.clone()], Some(Temp(1)), &types, Type::Int32);
        assert_eq!(mark(&mut f), HashSet::from([Temp(0)]));
        // A later pass removes the temp outright: its stale FlatNullable entry is unread.
        let mut removed = f.clone();
        removed.blocks[0].instructions.clear();
        removed.blocks[0].terminator = Terminator::Return(None);
        assert_eq!(verify_flat_nullable(&removed).len(), 1);
        assert!(verify_flat_nullable_in(&removed, true).is_empty());
        // A pass that drops the definition but keeps a use still breaks the proof.
        let mut dangling = f.clone();
        dangling.blocks[0].instructions = vec![coerce];
        assert_eq!(verify_flat_nullable_in(&dangling, true).len(), 1);
    }
}

/// The ONE predicate for a read that codegen's tag-dispatch union arm hands back as a raw nullable record: a `Type::Union`
/// receiver (maps, records, `Null` — including `{ String: P | Null } | Null`), a non-numeric key (a string, a literal union
/// or `AnyVal`, `rc_exact::open_object_key_ty`) and a `P | Null` result. Codegen's projection gate, the repr seed, the
/// lowerer's owned registration and `is_raw_nullable_ptr_expr` all use it, so they cannot disagree (#384).
pub fn union_nullable_record_read(obj_ty: &Type, key_ty: &Type, result_ty: &Type) -> bool {
    matches!(obj_ty, Type::Union(_))
        && crate::rc_exact::open_object_key_ty(key_ty)
        && nullable_sealed_record(result_ty).is_some()
}

/// True for an `Index` of an `AnyVal` receiver at a numeric key whose result is `R | Null`. Codegen's
/// `AnyVal` int-key arm reads an owned box (`lin_union_get_int`) and `finish_owned_box_result`
/// PROJECTS it into a fresh raw nullable struct (or null), so the dst is a NullableRecord, never a
/// box. An array pattern over a boxed element (`is { "kids": [k0, _] }` over a recursive record,
/// #563) produced one: the dst folded to Boxed, so its release was `lin_tagged_release` on the raw
/// struct pointer (a heap use-after-free the ownership verifiers cannot see: the +1 itself was right).
pub fn anyval_int_nullable_record_read(obj_ty: &Type, key_ty: &Type, result_ty: &Type) -> bool {
    obj_ty.is_any_val()
        && !lin_check::classify::classify(key_ty).is_boxed_union()
        && key_ty.is_numeric()
        && nullable_sealed_record(result_ty).is_some()
}

/// An array (or fixed array) `Index` receiver, also behind a union whose only other member is `Null`
/// (`t["children"]` over a `Tree | Error`, #713). Codegen's array arm reads an element of such a
/// receiver at its result type (projecting a `T | Null` element box into the raw nullable struct),
/// so the repr seed, the lowerer's `is_raw_nullable_ptr_expr` and codegen share this predicate.
pub fn array_like_container(ty: &Type) -> bool {
    match ty {
        Type::Array(_) | Type::FixedArray(_) => true,
        Type::Union(vs) => vs.iter().any(|v| matches!(v, Type::Array(_))) && vs.iter().all(|v| matches!(v, Type::Array(_) | Type::Null)),
        _ => false,
    }
}

/// A recursive record's own array field (`Array(Named(n))`) crossing into a packed array of `n`'s
/// layout (#710). The field's storage is not fixed by its type (a literal / `fromJson` builds a
/// tagged 0xFF array, a combinator result keeps its pointer-backed 0xFD form), so the boundary is a
/// `SealedArrayBox` conversion; codegen converts a tagged source IN PLACE so the field and the packed
/// param / alias keep one buffer (a write through either is visible through both).
pub fn named_record_array_into_packed(from: &Type, to: &Type) -> bool {
    match from {
        Type::Array(e) => match e.as_ref() {
            Type::Named(n) => matches!(Type::sealed_array_elem(to), Some(f) if Type::record_alias_has_layout(n, f)),
            _ => false,
        },
        _ => false,
    }
}

/// True when an `Index` receiver of this static type is a typed `{ K: V }` map, or a union made only
/// of maps / arrays / `Null` that contains one (e.g. `{ K: V } | Null` after safe-access). Codegen reads
/// a `T | Null` result out of such a receiver as a fresh +1 raw sealed pointer (PERFORMANCE.md § Nullable records). A union that
/// also has an object/record member keeps the boxed representation.
pub fn index_receiver_is_map(ty: &Type) -> bool {
    match ty {
        Type::Map { .. } => true,
        Type::Union(vs) => {
            vs.iter().any(|v| matches!(v, Type::Map { .. }))
                && vs.iter().all(|v| matches!(v, Type::Map { .. } | Type::Array(_) | Type::FixedArray(_) | Type::Null))
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Declared-repr drift report (simplification stage 4)
// ---------------------------------------------------------------------------

fn repr_kind(r: &Repr) -> String {
    match r {
        Repr::Unknown => "Unknown".into(),
        Repr::Packed(Layout::PackedStruct { .. }) => "PackedStruct".into(),
        Repr::Packed(Layout::PackedSealedArray { .. }) => "PackedSealedArray".into(),
        Repr::Packed(Layout::SumNode { .. }) => "SumNode".into(),
        Repr::Packed(Layout::NullableRecord { .. }) => "NullableRecord".into(),
        Repr::Packed(Layout::NullableSumNode { .. }) => "NullableSumNode".into(),
        Repr::Boxed(_) => "Boxed".into(),
        Repr::FlatScalar(s) => format!("FlatScalar({:?})", s),
        Repr::FlatNullable { .. } => "FlatNullable".into(),
        Repr::FlatBox { .. } => "FlatBox".into(),
        Repr::Copy(_) => "Copy".into(),
        Repr::Bottom => "Bottom".into(),
    }
}

fn instr_kind(i: &Instruction) -> String {
    let d = format!("{:?}", i);
    d.split(|c: char| !c.is_alphanumeric()).next().unwrap_or("?").to_string()
}

/// One line per temp whose resolved repr is not explained by "its producer declared it":
///   `overridden <Producer> declared=<K> resolved=<K>` : a producer's declaration was changed by the
///   carry-class join;
///   `typed <Producer> type_seed=<K> resolved=<K>` : the temp's static-type repr differs from the
///   resolved one (the flow-sensitive cases of the plan, section 2.2).
pub fn drift_report(func: &LinFunction, a: &Analysis) -> Vec<String> {
    let mut producer: HashMap<Temp, String> = HashMap::new();
    for (p, _) in &func.params {
        producer.insert(*p, "Param".to_string());
    }
    for b in &func.blocks {
        for i in &b.instructions {
            let (_u, defs) = crate::liveness::instr_use_def(i);
            for d in defs {
                producer.insert(d, instr_kind(i));
            }
        }
    }
    let mut out = Vec::new();
    for t in 0..func.temp_count as usize {
        let temp = Temp(t as u32);
        let who = producer.get(&temp).cloned().unwrap_or_else(|| "?".to_string());
        let (dec, res) = (&a.declared[t], &a.result[t]);
        if !matches!(dec, Repr::Unknown) && dec != res {
            let members: Vec<String> = (0..func.temp_count as usize)
                .filter(|m| a.class_root[*m] == a.class_root[t])
                .map(|m| {
                    format!(
                        "t{}:{}:{}",
                        m,
                        producer.get(&Temp(m as u32)).map(|s| s.as_str()).unwrap_or("?"),
                        repr_kind(&a.declared[m])
                    )
                })
                .collect();
            out.push(format!(
                "overridden {who} declared={} resolved={} class=[{}]",
                repr_kind(dec),
                repr_kind(res),
                members.join(" ")
            ));
        }
        if let Some(ty) = func.temp_types.get(&temp) {
            let ts = type_seed(ty);
            if &ts != res {
                out.push(format!("typed {who} type_seed={} resolved={}", repr_kind(&ts), repr_kind(res)));
            }
        }
    }
    out
}

/// The declared-repr checker (simplification stage 4). A temp's repr is DECLARED by its producer
/// (`Analysis::declared`: an instruction's result, a param's type) or, for a pure carry def, inherited
/// from its carry class. The carry-class join may only FILL IN inherited temps; it must never change
/// what a producer declared. Every temp whose resolved repr differs from its (non-`Unknown`) declared
/// repr is returned. (A class mixing unboxed scalars of different widths used to be exempt; the
/// lowerer now emits an explicit numeric `Coerce` where such values merge, #299.)
pub fn declared_violations(func: &LinFunction, a: &Analysis) -> Vec<String> {
    let mut out = Vec::new();
    for t in 0..func.temp_count as usize {
        let (dec, res) = (&a.declared[t], &a.result[t]);
        let same_sum = matches!((dec, res), (Repr::Packed(Layout::SumNode { sum_ty: d }), Repr::Packed(Layout::SumNode { sum_ty: r })) if Type::same_sum_tags(d, r));
        // One record type can be declared with a union's members in another order.
        let same_record = matches!(
            (dec, res),
            (Repr::Packed(Layout::PackedStruct { fields: d }), Repr::Packed(Layout::PackedStruct { fields: r }))
                if d.len() == r.len() && d.iter().all(|(key, ty)| r.get(key).is_some_and(|other| ty.is_same_type(other)))
        );
        if matches!(dec, Repr::Unknown) || dec == res || same_sum || same_record {
            continue;
        }
        out.push(format!(
            "fn {}: t{} declared {} but resolved {}",
            func.name.as_deref().unwrap_or("?"),
            t,
            repr_kind(dec),
            repr_kind(res)
        ));
    }
    out
}
