//! The lowerer's conversion table (simplification stage 5, step 1).
//!
//! "Does crossing from static type A to static type B change the runtime representation, and if so
//! what kind of conversion is it?" used to be five separate bool predicates (`type_repr_differs`,
//! `scalar_numeric_repr_differs`, `int_width_repr_differs`, `flat_scalar_array_repr_differs`,
//! `anon_object_slot_repr_differs`) whose rows were only visible as `return true` sites in a 150-line
//! cascade. Here every row has a NAME ([`ConvKind`]), the whole matrix is one function ([`plan`])
//! and the old predicates are one-line queries on it. (The frozen pre-stage-5 predicates it was checked
//! against, `conv_legacy.rs`, were deleted in stage 8 once the table had shipped; `LIN_CONV_DRIFT=1`
//! still makes codegen panic on a conversion the table does not name.)
//!
//! What this is NOT yet: the table does not drive codegen. Codegen's `compile_ir_coerce` still
//! re-derives what to do from `(from_ty, to_ty)`; the later steps make lowering emit one explicit
//! instruction per [`ConvKind`] so codegen only executes it.

use super::*;

/// What a representation-changing crossing is. Every `Some(kind)` is a row the old cascade answered
/// `true` for; `None` is "same physical representation, the value carries unchanged".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ConvKind {
    // ---- scalar numerics (unboxed machine values) ----
    /// int <-> float, or Float32 <-> Float64.
    NumCast,
    /// integer of a different bit width (sext/zext/trunc).
    IntResize,
    // ---- flat scalar arrays ----
    /// A fresh dest-strided buffer with each element converted (flat array of another element type,
    /// a fixed array, or an `AnyVal` array materialised as flat).
    FlatArrayRestride,
    // ---- records ----
    /// Unsealed object -> unsealed object of a different field set: project-copy.
    AnonObjectProject,
    /// Sealed scalar record <-> boxed object / union (materialise or project).
    SealedRecordBox,
    /// Sealed record to a sealed record of a different layout: re-project.
    SealedRecordReproject,
    /// Sealed-record array <-> boxed-element array.
    SealedArrayBox,
    /// `T[] -> U[]` where `U` contains a packed (sealed) structure and `T != U`: the outer array is
    /// rebuilt element-wise, each element re-coerced from its boxed view into `U` (the type-erased
    /// boxed-fallback results of `partition`/`groupBy`/`chunk`). Found by the codegen identity
    /// checker: the lowerer's predicates never named it, codegen did it anyway.
    NestedArrayReproject,
    /// A record held as a map going into other field types: a copy, then whatever else the crossing
    /// needs. See [`crate::map_copy`].
    MapCopy,
    /// A function value called at other record field types: a new function that copies what passes
    /// through it. See [`crate::map_copy::function_copy`].
    FunctionCopy,
    // ---- nullable records (`T | Null` as a raw nullable pointer) ----
    /// Nullable record -> boxed union / AnyVal (null-guarded box).
    NullableRecordBox,
    /// Boxed union / AnyVal -> nullable record (project, null-guarded).
    NullableRecordProject,
    /// Nullable record of one layout -> nullable record of another.
    NullableRecordReproject,
    /// `Named("T") | Null` (self-recursive alias) <-> boxed union.
    NamedNullableBox,
    // ---- sums (`*SumNode`) ----
    /// Sum <-> non-sum slot, or two sums with different node layouts: re-project.
    SumReproject,
    /// `S | Null` (raw nullable `*SumNode`) <-> anything with different tags / a boxed form.
    NullableSumConv,
    // ---- boxed unions ----
    /// A flat `Scalar | Null` ({ i1, i64 }) -> a boxed union / AnyVal.
    FlatUnionBox,
    /// A boxed union / AnyVal -> a flat `Scalar | Null` ({ i1, i64 }).
    FlatUnionUnbox,
    /// Concrete -> `TaggedVal*` (union / AnyVal / generic): O(1) for every kind. A fresh box.
    Box,
    /// Boxed union -> boxed union holding some of its numbers as another type: a new box.
    NumberRetag,
    /// `TaggedVal*` (union / AnyVal / generic) -> concrete: checked unbox / projection. What the
    /// result owns depends on the target (see [`Ownership`]).
    Unbox,
}

/// What the RESULT of a conversion owns, in reference-counting terms, stated once per row (`rc_insert`'s
/// `conv_def` reads it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ownership {
    /// An unboxed scalar / no reference involved.
    Value,
    /// A new independent +1 (a fresh box, projection, materialisation or restrided buffer). The
    /// source keeps its own reference.
    Fresh,
    /// Aliases the source's payload with NO new reference (an unbox to a heap pointer inside the
    /// source box): the source must outlive the result, or the caller takes its own reference.
    Borrowed,
}

impl ConvKind {
    /// The ownership of this conversion's result for the crossing `from -> to`. Depends on the target
    /// only for [`ConvKind::Unbox`], which projects (fresh) into packed layouts but aliases (borrowed)
    /// for a plain heap payload, and for [`ConvKind::SealedArrayBox`], which builds a new array except
    /// when a packed sealed array is passed through as the same `AnyVal[]` (borrowed).
    pub fn ownership(self, from: &Type, to: &Type) -> Ownership {
        use ConvKind::*;
        match self {
            NumCast | IntResize => Ownership::Value,
            // Boxing a non-refcounted payload (a scalar, `Null`, a literal) makes a cached/immortal
            // box: nothing to release. Boxing a heap payload makes a fresh box.
            Box => {
                if is_rc_type(from) { Ownership::Fresh } else { Ownership::Value }
            }
            // A flat `Scalar | Null` unwrapped to its scalar is a value; into a boxed union it boxes.
            FlatUnionBox => {
                if is_union_ty(to) { Ownership::Fresh } else { Ownership::Value }
            }
            Unbox => {
                if to.is_flat_scalar() || matches!(to, Type::Bool | Type::Null) {
                    Ownership::Value
                } else if is_sealed_scalar_repr(to) || is_sealed_scalar_array(to) || crate::repr::sum_type_eligible(to) {
                    // A packed record / record array / sum is always PROJECTED out of the box into a new
                    // value, even when `to` is a member of the source union (`Date | Error -> Date`): the
                    // box may hold the boxed form, so the result is a fresh +1, never an alias. (The
                    // exact ownership verifier found the table calling this narrowing an alias while the
                    // runtime allocates.)
                    Ownership::Fresh
                } else if matches!(to, Type::Object { .. }) {
                    // An UNSEALED object target (an open `{}`, the structural `Error`, a spread result):
                    // the box may hold a packed `TAG_RECORD` (every anonymous record literal is packed,
                    // stage 7 / D2) or a `TAG_MAP`; `lin_to_map` hands back a +1 `LinMap` either way
                    // (a retain for the map, a materialisation for the record), never an alias.
                    Ownership::Fresh
                } else if matches!(to, Type::Map { .. }) {
                    // A typed-map target: a `TAG_MAP` box is unboxed and retained, any other (a packed record held
                    // in an `AnyVal`) is materialised by `lin_to_map`: a +1 map on every path.
                    Ownership::Fresh
                } else if is_nullable_narrowing(from, to) {
                    // `X | Null -> X`: the box already holds an `X`; the result is that payload.
                    Ownership::Borrowed
                } else if matches!(to, Type::Array(e) if e.is_flat_scalar()) {
                    // An `AnyVal` source: `lin_array_as_flat` returns a +1 array of the target kind
                    // (#154). A generic `TypeVar(n)` source (an unresolved lambda param, e.g. the
                    // `a` of `withLock(box, a => push(a, 1))`) is a plain `lin_unbox_ptr` of the
                    // box's array: a borrow of the box's own reference (#309).
                    if from.is_any_val() { Ownership::Fresh } else { Ownership::Borrowed }
                } else if is_sealed_scalar_repr(to)
                    || is_sealed_scalar_array(to)
                    || crate::repr::sum_type_eligible(to)
                    || matches!(to, Type::Map { .. })
                    || is_nullable_sealed_record(to)
                    || is_nullable_sum(to)
                    || crate::repr::is_named_nullable_union(to)
                {
                    Ownership::Fresh
                } else {
                    Ownership::Borrowed
                }
            }
            FlatUnionUnbox => Ownership::Value,
            // A packed sealed-record array handed to an `AnyVal[]` (generic `T[]`) target is passed THROUGH as the
            // same array (every runtime array primitive dispatches on `elem_tag`; a throwaway copy would drop a
            // callee's `push`): no new reference. Every other crossing builds a new array (`sealed_array_project_owned`
            // retains or rebuilds, `sealed_array_to_tagged` copies): a fresh +1.
            SealedArrayBox => {
                if is_sealed_scalar_array(from) && matches!(to, Type::Array(e) if matches!(e.as_ref(), Type::TypeVar(_))) {
                    Ownership::Borrowed
                } else {
                    Ownership::Fresh
                }
            }
            _ => Ownership::Fresh,
        }
    }
}

/// A resolved crossing: what it is and what its result owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConvPlan {
    pub kind: ConvKind,
    pub result: Ownership,
}

/// [`plan`] with the result's ownership.
pub fn convert(from: &Type, to: &Type) -> Option<ConvPlan> {
    plan(from, to).map(|kind| ConvPlan { kind, result: kind.ownership(from, to) })
}

/// The coerced value IS its source: no conversion at all (`plan` is `None`), or a packed sealed-record array handed to
/// an `AnyVal[]`, which codegen passes through as the same array with no new reference. The ownership passes treat the
/// two as one class.
pub fn aliases_source(from: &Type, to: &Type) -> bool {
    plan_aliases_source(convert(from, to))
}

/// [`aliases_source`] of a crossing already resolved.
pub fn plan_aliases_source(plan: Option<ConvPlan>) -> bool {
    match plan {
        None => true,
        Some(p) => p.kind == ConvKind::SealedArrayBox && p.result == Ownership::Borrowed,
    }
}

/// `from` is `X | Null` (or a wider union containing `to`) and `to` is one of its non-null members.
fn is_nullable_narrowing(from: &Type, to: &Type) -> bool {
    match from {
        Type::Union(ms) => ms.iter().any(|m| !matches!(m, Type::Null) && m == to),
        _ => false,
    }
}

/// Whether a written-out record of type `from` going into a slot typed by a recursive record's name
/// has to be boxed.
pub(crate) fn boxes_into_name(from: &Type, to: &Type) -> bool {
    matches!(from, Type::Object { .. })
        && matches!(to, Type::Named(n) if !Type::is_sum_alias_name(n)
            && (Type::named_record_fields(n).is_some() || matches!(Type::alias_body(n), Some(Type::Object { .. }))))
}

/// The `type_repr_differs` half: the crossings that make another value. `None` = identity.
pub(crate) fn boundary(from: &Type, to: &Type) -> Option<ConvKind> {
    if crate::map_copy::map_record_copy(from, to).is_some()
        || crate::map_copy::sum_list_relayout(from, to).is_some()
        || crate::map_copy::tuple_relayout(from, to)
        || crate::map_copy::sum_widens(from, to)
    {
        return Some(ConvKind::MapCopy);
    }
    if crate::map_copy::function_copy(from, to).is_some() {
        return Some(ConvKind::FunctionCopy);
    }
    representation(from, to)
}

/// The box / project / re-layout boundary between pointer-ish representations. A call argument
/// that the callee only reads is shared wherever this is `None`.
pub(crate) fn representation(from: &Type, to: &Type) -> Option<ConvKind> {
    use ConvKind::*;
    // PERFORMANCE.md § Nullable sums NullableSumNode: `S | Null` is a raw nullable `*SumNode`. Between it and `S` (or
    // another `S | Null`) with the SAME tag assignment, `Null`, or the recursive `Named` alias, the
    // pointer carries unchanged. Anything else (a boxed union / AnyVal, a variant record, a sum with a
    // different tag layout) is a real conversion (box / project).
    if is_nullable_sum(from) || is_nullable_sum(to) {
        if matches!(from, Type::Null | Type::Named(_)) || matches!(to, Type::Null | Type::Named(_)) {
            return None;
        }
        return if Type::same_sum_tags(from, to) { None } else { Some(NullableSumConv) };
    }
    // A value typed by a recursive record's name alone is held boxed: a written-out record going
    // there (a parameter or element typed by the name) enters a box that shares it.
    if boxes_into_name(from, to) {
        return Some(Box);
    }
    // A sealed scalar record flowing into (or out of) a `Named` type reference: same physical
    // representation (an opaque struct ptr), no conversion.
    if (is_sealed_scalar_repr(from) && matches!(to, Type::Named(_)))
        || (is_sealed_scalar_repr(to) && matches!(from, Type::Named(_)))
    {
        return None;
    }
    // A sum value flowing into (or out of) a `Named` type reference is the self-recursive-call case:
    // same physical representation (a SumNode pointer), no conversion.
    if (crate::repr::sum_type_eligible(from) && matches!(to, Type::Named(_)))
        || (crate::repr::sum_type_eligible(to) && matches!(from, Type::Named(_)))
    {
        return None;
    }
    if crate::repr::sum_type_eligible(from) != crate::repr::sum_type_eligible(to) {
        return Some(SumReproject);
    }
    // Two sums with DIFFERENT node layouts (a sub-union `B | C` of `A | B | C`: variant tags are
    // positional): re-project (#163).
    if crate::repr::sum_type_eligible(from) && !Type::same_sum_tags(from, to) {
        return Some(SumReproject);
    }
    // Stage 3 NullableRecord boundary. sealed -> NullableRecord and Null -> NullableRecord are
    // IDENTITY; NullableRecord -> union/AnyVal boxes; union/AnyVal -> NullableRecord projects.
    if is_nullable_sealed_record(from) || is_nullable_sealed_record(to) {
        // A nullable record against the self-recursive `Named("T") | Null` form of a record (#511): both are
        // raw nullable struct pointers. Resolve `T`'s layout with the resolver codegen uses
        // (`Type::nullable_record_fields`): the same layout is the same pointer, a different one (a
        // reordered `NodeR | Null`, #495) is re-projected. Checked first: the arms below do not know the
        // `Named` form and called it a box or a projection whatever the layouts.
        let named_side = crate::repr::is_named_nullable_union(from) || crate::repr::is_named_nullable_union(to);
        // An alias that does not resolve falls through to the arms below, as before.
        if named_side {
            if let (Some(a), Some(b)) = (Type::nullable_record_fields(from), Type::nullable_record_fields(to)) {
                let shared = Type::same_layout(&a, &b) && crate::anon_safety::declared_alike(from, to);
                return if shared { None } else { Some(NullableRecordReproject) };
            }
        }
        if is_nullable_sealed_record(from) && !is_nullable_sealed_record(to) {
            if is_sealed_scalar_repr(to) || matches!(to, Type::Null) {
                return None;
            }
            return Some(NullableRecordBox);
        }
        if !is_nullable_sealed_record(from) && is_nullable_sealed_record(to) {
            if matches!(from, Type::Null) {
                return None;
            }
            // A sealed record with EXACTLY the destination's layout is the same pointer. One with a
            // different layout (width subtyping, or a literal that omitted nullable fields) cannot be
            // reinterpreted — its field offsets differ — so it is re-projected (stage 7).
            if is_sealed_scalar_repr(from) {
                return if same_record_layout(from, to) { None } else { Some(NullableRecordProject) };
            }
            return Some(NullableRecordProject);
        }
        // Both NullableRecord. Same layout: same repr. DIFFERENT record layouts (width subtyping):
        // the raw pointer cannot be reinterpreted (field offsets differ) -- re-project.
        return if !matches!((crate::repr::nullable_sealed_record(from), crate::repr::nullable_sealed_record(to)), (Some(a), Some(b)) if Type::same_layout(a, b)) {
            Some(NullableRecordReproject)
        } else {
            None
        };
    }
    // Named-alias NullableRecord boundary: `Union([Named("T"), Null])` for a self-recursive sealed
    // record is physically a raw nullable sealed-struct pointer; identity against sealed / Null /
    // nullable records / itself, a box/project against anything boxed. "Identity" here means the
    // same pointer REPRESENTATION: a sealed source whose layout differs from `T`'s (a narrower or
    // reordered record) is still re-projected into a fresh `T` by codegen's `compile_ir_coerce`
    // (#481), because `T`'s layout is only known there (`named_records`). Such a crossing is not
    // visible in this table, so it is never treated as a borrow-forwarding alias by a pass that
    // needs ownership: the lowerer registers it through the slot-store paths.
    if crate::repr::is_named_nullable_union(from) || crate::repr::is_named_nullable_union(to) {
        let from_nan = crate::repr::is_named_nullable_union(from);
        let to_nan = crate::repr::is_named_nullable_union(to);
        if from_nan && !to_nan {
            if is_sealed_scalar_repr(to) || matches!(to, Type::Null) {
                return None;
            }
            if is_nullable_sealed_record(to) {
                return None;
            }
            return Some(NamedNullableBox);
        }
        if !from_nan && to_nan {
            if is_sealed_scalar_repr(from) || matches!(from, Type::Null) {
                return None;
            }
            if is_nullable_sealed_record(from) {
                return None;
            }
            return Some(NamedNullableBox);
        }
        return None;
    }
    // FLAT-UNION scalar-nullable boundary (VA.1 CPR): a `Scalar | Null` is passed/returned BY VALUE
    // as a flat `{ i1, i64 }`, not a boxed `TaggedVal*`; the union arm below misses flat-vs-boxed
    // because both are `is_union_ty`.
    if is_flat_union_scalar_nullable(from) != is_flat_union_scalar_nullable(to) {
        return Some(if is_flat_union_scalar_nullable(from) { FlatUnionBox } else { FlatUnionUnbox });
    }
    // The union/AnyVal box boundary: concrete -> boxed is a Box, boxed -> concrete an Unbox.
    if is_union_ty(from) != is_union_ty(to) {
        return Some(if is_union_ty(to) { Box } else { Unbox });
    }
    // The sealed scalar-record boundary: exactly one side sealed => materialise / project.
    if is_sealed_scalar_repr(from) != is_sealed_scalar_repr(to) {
        return Some(SealedRecordBox);
    }
    // Both sealed scalar records but a DIFFERENT field layout: re-project.
    if is_sealed_scalar_repr(from) && is_sealed_scalar_repr(to) && !from.layout_eq(to) {
        return Some(SealedRecordReproject);
    }
    // A recursive record's own array field (`Array(Named("Tree"))`) into a packed `Tree[]` (#710):
    // codegen retains a buffer that is already packed and converts a tagged one in place.
    if crate::repr::named_record_array_into_packed(from, to) {
        return Some(SealedArrayBox);
    }
    // The sealed-record ARRAY boundary: a packed sealed-scalar array vs a boxed-element array.
    if is_sealed_scalar_array(from) && param_elem_is_boxed_repr(to) {
        return Some(SealedArrayBox);
    }
    if param_elem_is_boxed_repr(from) && is_sealed_scalar_array(to) {
        return Some(SealedArrayBox);
    }
    // Two packed sealed-record arrays whose element layouts differ (a view `{ "w": Int32 }[]` of a
    // wider `{ "v", "w" }[]`): the buffer cannot be reinterpreted (field offsets differ), so the
    // outer array is rebuilt element-wise like any other nested re-projection.
    if let (Some(a), Some(b)) = (Type::sealed_array_elem(from), Type::sealed_array_elem(to)) {
        if !Type::same_layout(a, b) {
            return Some(NestedArrayReproject);
        }
    }
    None
}

/// `from` (a sealed record) has exactly the field names, order and types of the record behind the
/// nullable-record `to`.
fn same_record_layout(from: &Type, to: &Type) -> bool {
    match (crate::repr::sealed_fields(from), crate::repr::nullable_sealed_record(to)) {
        (Some(a), Some(b)) => Type::same_layout(a, b),
        _ => false,
    }
}

/// int <-> float, or a float width change. (Integer width changes are [`int_width`].)
pub(crate) fn numeric(from: &Type, to: &Type) -> Option<ConvKind> {
    if !from.is_numeric() || !to.is_numeric() {
        return None;
    }
    if from.is_float() != to.is_float() || (from.is_float() && to.is_float() && from != to) {
        Some(ConvKind::NumCast)
    } else {
        None
    }
}

/// Both integers of a different bit width.
pub(crate) fn int_width(from: &Type, to: &Type) -> Option<ConvKind> {
    // A bare integer-literal type is held as an `Int32`.
    let slot = |t: &Type| if matches!(t, Type::IntLit(_)) { Type::Int32 } else { t.clone() };
    let (from, to) = (&slot(from), &slot(to));
    if from.is_integer() && to.is_integer() && from.bit_width() != to.bit_width() {
        Some(ConvKind::IntResize)
    } else {
        None
    }
}

/// Flat scalar arrays of different element types (and fixed / `AnyVal` arrays into a flat array).
pub(crate) fn flat_array(from: &Type, to: &Type) -> Option<ConvKind> {
    // A tuple never is the list it flows into: a list can grow, so it is a new one.
    let differs = if lin_check::compat::list_slot_for(from, to).is_some() {
        true
    } else if let (true, Type::Array(te)) = (from.is_any_val(), to) {
        te.is_flat_scalar()
    } else if let (Type::Array(fe), Type::Array(te)) = (from, to) {
        fe.is_flat_scalar() && te.is_flat_scalar() && fe != te
    } else {
        false
    };
    if differs { Some(ConvKind::FlatArrayRestride) } else { None }
}

/// Both unsealed objects with different field sets (D3b anon-slot widen). An EMPTY target `{}` is
/// the open/top object type: a widen, never a projection.
pub(crate) fn anon_object(from: &Type, to: &Type) -> Option<ConvKind> {
    if matches!((from, to),
        (Type::Object { sealed: false, fields: ff, .. }, Type::Object { sealed: false, fields: tf, .. })
        if ff != tf && !tf.is_empty())
    {
        Some(ConvKind::AnonObjectProject)
    } else {
        None
    }
}


/// `M | Null` -> `M` (a null-narrowing of a map the type already says is a map): codegen unboxes the payload
/// of a `TAG_MAP` box and retains it, so the result is +1 like the map `lin_to_map` materialises for any other
/// source. The predicate only selects codegen's tag-dispatching arm (it compares the member types structurally,
/// so a map `name` is part of the test exactly as it is for codegen); ownership does not depend on it.
pub fn map_narrowing_is_bare_unbox(from: &Type, to: &Type) -> bool {
    match (to, from) {
        (Type::Map { .. }, Type::Union(members)) => {
            members.iter().all(|m| matches!(m, Type::Null) || m == to) && members.iter().any(|m| m == to)
        }
        _ => false,
    }
}

/// The whole matrix: the first family that says the crossing changes representation. The families
/// are mutually exclusive in practice (numeric vs pointer-ish), the order only matters for naming.
pub fn plan(from: &Type, to: &Type) -> Option<ConvKind> {
    if lin_check::compat::number_retags(from, to) != 0 {
        return Some(ConvKind::NumberRetag);
    }
    if lin_check::compat::list_slot_for(from, to).is_some() {
        return Some(ConvKind::FlatArrayRestride);
    }
    boundary(from, to)
        .or_else(|| numeric(from, to))
        .or_else(|| int_width(from, to))
        .or_else(|| flat_array(from, to))
        .or_else(|| anon_object(from, to))
        .or_else(|| nested_array(from, to))
}

/// Does `ty` contain a packed sealed structure anywhere a container would store it packed?
/// (The one definition; codegen's `ty_contains_sealed` delegates here.)
pub fn contains_sealed(ty: &Type) -> bool {
    if Type::sealed_array_elem(ty).is_some() || Type::sealed_fields(ty).is_some() {
        return true;
    }
    match ty {
        Type::Array(t) | Type::Iterator(t) | Type::Shared(t) => contains_sealed(t),
        Type::Map { value: t, .. } => contains_sealed(t),
        // PERFORMANCE.md § Nullable sums: a `S | Null` value is a raw `*SumNode` / null, stored BOXED in a container.
        Type::Union(_) if Type::nullable_sum(ty).is_some() => false,
        Type::FixedArray(ts) | Type::Union(ts) => ts.iter().any(contains_sealed),
        _ => false,
    }
}

/// See [`ConvKind::NestedArrayReproject`].
pub(crate) fn nested_array(from: &Type, to: &Type) -> Option<ConvKind> {
    if let (Type::Array(inner_to), Type::Array(inner_from)) = (to, from) {
        if contains_sealed(inner_to)
            && inner_from.as_ref() != inner_to.as_ref()
            && !inner_from.layout_eq(inner_to)
            && !Type::nested_sum_array_passthrough(inner_from, inner_to)
        {
            return Some(ConvKind::NestedArrayReproject);
        }
    }
    None
}

// ---- repr x type: the conversions that depend on the SOURCE temp's physical representation ----

/// The conversions whose applicability depends on the source temp's representation (what the repr
/// pass proved it physically is), not just its static type: a `*SumNode`, a raw nullable record
/// pointer, a boxed value statically typed as a raw-pointer alias. Codegen's `Coerce` used to find
/// them with a hand-ordered `if` chain; [`repr_conversions`] is that chain's static guards, as data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ReprConv {
    /// A `Named("T") | Null` the repr pass proves BOXED, going to a plain boxed destination: it
    /// already IS the box, forward it (re-wrapping would box a box, #181).
    NamedBoxedPassthrough,
    /// Source is a raw nullable `*SumNode` (PERFORMANCE.md § Nullable sums).
    NullableSumSource,
    /// Destination is `S | Null` (a raw nullable `*SumNode`).
    NullableSumTarget,
    /// Source is a raw nullable sealed-record pointer (or a packed struct typed as one).
    NullableRecordSource,
    /// Destination is a nullable record (`T | Null` / `Named | Null`).
    NullableRecordTarget,
    /// Source is a `*SumNode`.
    SumNodeSource,
    /// Destination is a sum type (project / reconstruct a node).
    SumTarget,
}

/// The ordered list of repr-dependent conversions whose STATIC guard holds for a crossing from a
/// source of representation `src` and static type `from` to `to`. Order is the order codegen tries
/// them; an executor may still decline at runtime (a guard on the LLVM value's shape) and let the
/// next one, and finally the type-driven cascade, run.
pub fn repr_conversions(src: &crate::repr::Repr, from: &Type, to: &Type) -> Vec<ReprConv> {
    use crate::repr::Repr;
    use lin_check::classify::{classify, is_named_nullable_union};
    let mut out = Vec::new();
    let to_is_boxed_union = classify(to).is_boxed_union_codegen();
    if is_named_nullable_union(from)
        && matches!(src, Repr::Boxed(_))
        && (matches!(to, Type::TypeVar(_))
            || (to_is_boxed_union
                && !crate::repr::sum_type_eligible(to)
                && crate::repr::nullable_sum(to).is_none()
                && crate::repr::nullable_sealed_record(to).is_none()
                && !is_named_nullable_union(to)))
    {
        out.push(ReprConv::NamedBoxedPassthrough);
    }
    if src.nullable_sumnode_sum_ty().is_some() {
        out.push(ReprConv::NullableSumSource);
    }
    if crate::repr::nullable_sum(to).is_some() {
        out.push(ReprConv::NullableSumTarget);
    }
    let nr_like_src = src.nullable_record_fields().is_some()
        || (src.packed_struct_fields().is_some()
            && (crate::repr::nullable_sealed_record(from).is_some() || is_named_nullable_union(from)));
    if nr_like_src {
        out.push(ReprConv::NullableRecordSource);
    }
    if crate::repr::nullable_sealed_record(to).is_some() || is_named_nullable_union(to) {
        out.push(ReprConv::NullableRecordTarget);
    }
    if src.sumnode_sum_ty().is_some() {
        out.push(ReprConv::SumNodeSource);
    }
    if crate::repr::sum_type_eligible(to) {
        out.push(ReprConv::SumTarget);
    }
    out
}

/// `NullableRecordTarget` on a packed sealed-struct source whose layout is exactly the destination record's: codegen
/// hands back the SAME pointer (no new reference). A different layout is re-projected into a fresh struct. Shared by
/// codegen's executor and by `rc_insert`, so the two cannot drift.
/// The destination record is resolved by `Type::nullable_record_fields`: the inline `{..} | Null` form or a
/// self-recursive `Named("T") | Null` alias (#495), so a reordered/narrower source into the alias form is a
/// re-projection here too, not an identity.
pub fn nullable_record_target_is_identity(src: &crate::repr::Repr, to: &Type) -> bool {
    src.packed_struct_fields().is_some_and(|sf| Type::nullable_record_fields(to).is_none_or(|tf| Type::same_layout(sf, &tf)))
}

/// Whether a crossing the type table calls a fresh projection (`SealedRecordBox`, `NullableRecordProject`,
/// `SumReproject`, `NullableSumConv`) really builds a new +1 value for a source of representation `src`. The first
/// repr-dependent conversion codegen tries decides: none (the type-driven cascade builds the value), a sum target
/// (`sumnode_project_from_boxed`), a nullable record target that re-projects, a nullable sum target that projects
/// (`conv_nullable_sum_target`), a `*SumNode` source materialised or re-projected out of its node
/// (`conv_sumnode_source`), or a nullable `*SumNode` source narrowed out of its node
/// (`conv_nullable_sum_source`). Every other repr conversion may carry the same pointer (a no-op sum carry, a
/// nullable record re-typed, a boxed passthrough), so it is not modelled.
pub fn repr_projection_is_fresh(src: &crate::repr::Repr, from: &Type, to: &Type) -> bool {
    match repr_conversions(src, from, to).first() {
        None | Some(ReprConv::SumTarget) => true,
        Some(ReprConv::NullableRecordTarget) => !matches!(from, Type::Null) && !nullable_record_target_is_identity(src, to),
        Some(ReprConv::NullableSumTarget) => nullable_sum_target_is_fresh(src, from, to),
        Some(ReprConv::SumNodeSource) => sumnode_source_is_fresh(src, to),
        Some(ReprConv::NullableSumSource) => nullable_sum_source_is_fresh(src, from, to),
        Some(_) => false,
    }
}

/// `conv_nullable_sum_source`: a destination of the same tag layout (`S | Null`, `S`, the recursive `Named` alias) is
/// the SAME node pointer and `Null` is the null constant; every other destination builds a fresh +1 value that only
/// reads the node — a sealed variant record is `sumnode_project_to_sealed` (the match-arm narrowing), an unsealed
/// object / map is materialised, another sum or nullable-sum layout is re-projected through a transient box codegen
/// releases, and a boxed destination is `box_nullable_sumnode` (that last one reaches `union_def` and
/// `repr_box_is_fresh` instead, which agrees).
fn nullable_sum_source_is_fresh(src: &crate::repr::Repr, from: &Type, to: &Type) -> bool {
    let Some(sum) = src.nullable_sumnode_sum_ty() else { return false };
    !Type::same_sum_tags(from, to) && !Type::same_sum_tags(sum, to) && !matches!(to, Type::Named(_) | Type::Null)
}

/// `conv_nullable_sum_target`: the same pointer for a `*SumNode` of the destination's tag layout, the recursive `Named`
/// alias or `Null`; every other source (a boxed union / generic, an unsealed object, a sealed variant, a node of another
/// layout) is projected into a fresh +1 node (or null), the source only read.
fn nullable_sum_target_is_fresh(src: &crate::repr::Repr, from: &Type, to: &Type) -> bool {
    let Some(to_sum) = crate::repr::nullable_sum(to) else { return false };
    !matches!(from, Type::Null | Type::Named(_)) && !src.sumnode_sum_ty().is_some_and(|s| Type::same_sum_tags(s, &to_sum))
}

/// `conv_sumnode_source` into a map, an unsealed object, a boxed union / generic or a sum of another tag layout: the
/// node is materialised (and re-projected or boxed) into a fresh +1 value, the node only read. A sealed variant target
/// (the match-arm narrowing) is `sumnode_project_to_sealed`, a fresh +1 struct that retains the fields it copies. The
/// same sum is carried as is.
fn sumnode_source_is_fresh(src: &crate::repr::Repr, to: &Type) -> bool {
    let Some(sum) = src.sumnode_sum_ty() else { return false };
    if to == sum {
        return false;
    }
    if crate::repr::sealed_fields(to).is_some() {
        return true;
    }
    matches!(to, Type::Map { .. } | Type::Object { .. } | Type::TypeVar(_))
        || lin_check::classify::classify(to).is_boxed_union_codegen()
        || (crate::repr::sum_type_eligible(to) && !Type::same_sum_tags(sum, to))
}

/// `Named("T") -> T` (a sealed record): the type table calls it the identity (the same struct pointer), but codegen
/// always hands back a fresh +1. A `Named` value the repr pass holds BOXED (an element read out of a `T[]` with boxed
/// elements) goes through the type-driven cascade, `sealed_project_from_hint`, which builds a fresh struct or retains the
/// record a `TAG_RECORD` box holds. A source that is already the raw struct pointer gets the identity plus a retain
/// (the `Coerce` arm of `compile_module_from_ir`). Either way the source keeps its own reference. (Codegen's identity checker
/// exempts the crossing for this reason.)
pub fn named_record_projection_is_fresh(from: &Type, to: &Type) -> bool {
    matches!(from, Type::Named(_)) && crate::repr::sealed_fields(to).is_some()
}

/// A nullable record (`T | Null` / `Named("T") | Null`) the repr pass holds BOXED (an element read out of a boxed
/// `T[] | Null`, `lin_array_get_tagged`) narrowed into its sealed record `T`: the type table calls it the identity (the
/// raw nullable pointer), but no repr conversion applies to a box, so codegen's type-driven cascade projects it
/// (`sealed_project_from_hint`: a fresh struct, or the `TAG_RECORD` payload retained). The result is a fresh +1 and
/// the box keeps its own reference (#578). Shared by `rc_insert` and `rc_exact`.
pub fn nullable_record_projection_is_fresh(src: &crate::repr::Repr, from: &Type, to: &Type) -> bool {
    matches!(src, crate::repr::Repr::Boxed(_))
        && (crate::repr::nullable_sealed_record(from).is_some() || lin_check::classify::is_named_nullable_union(from))
        && crate::repr::sealed_fields(to).is_some()
}

/// Whether a crossing from a raw nullable record or a raw nullable sum node (by the source's representation `src`) into a
/// boxed destination (a boxed union, `AnyVal` or a generic) builds a NEW box that owns its own reference, leaving the
/// source's reference with the source. It follows the order of codegen's executors (`match.rs`):
/// - `conv_nullable_record_source`: a nullable-record or `Named | Null` destination is re-projected or carried, a sealed
///   record or `Null` destination is carried; anything else is `box_nullable_record` (`lin_box_record` retains the struct,
///   or the null box);
/// - `conv_nullable_sum_source`: the same tag layout or the `Named` alias is carried, `Null` and a sealed variant are
///   not boxes; a boxed union / generic destination that is not itself a sum or nullable sum is `box_nullable_sumnode`, a
///   fresh +1 box (or null).
pub fn repr_box_is_fresh(src: &crate::repr::Repr, from: &Type, to: &Type) -> bool {
    use lin_check::classify::{classify, is_named_nullable_union};
    let to_boxed = matches!(to, Type::TypeVar(_)) || classify(to).is_boxed_union_codegen();
    if !to_boxed {
        return false;
    }
    match repr_conversions(src, from, to).first() {
        Some(ReprConv::NullableRecordSource) => crate::repr::nullable_sealed_record(to).is_none() && !is_named_nullable_union(to),
        Some(ReprConv::NullableSumSource) => {
            let sum = src.nullable_sumnode_sum_ty();
            !Type::same_sum_tags(from, to)
                && !sum.is_some_and(|s| Type::same_sum_tags(s, to))
                && !matches!(to, Type::Named(_))
                && crate::repr::nullable_sum(to).is_none()
                && !crate::repr::sum_type_eligible(to)
        }
        _ => false,
    }
}

/// `Scalar | Null` held as the flat `{ i1, i64 }` aggregate.
fn is_flat_union_scalar_nullable(ty: &Type) -> bool {
    crate::repr::flat_nullable_scalar(ty).is_some()
}

// ---- the drift gate -------------------------------------------------------------------------

fn trace_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LIN_CONV_TRACE").is_some())
}

/// With `LIN_CONV_TRACE=1`: print one `LIN_CONV <family> <kind>` line per query (aggregate with
/// `sort | uniq -c` to get the matrix a corpus actually exercises).
pub(crate) fn trace_query(family: &str, got: Option<ConvKind>) {
    if trace_enabled() {
        if let Some(k) = got {
            eprintln!("LIN_CONV {family} {k:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;

    fn rec(fields: &[(&str, Type)], sealed: bool) -> Type {
        let mut m = IndexMap::new();
        for (k, t) in fields {
            m.insert(k.to_string(), t.clone());
        }
        Type::Object { fields: m.into(), sealed, name: None }
    }

    #[test]
    fn scalar_rows() {
        assert_eq!(plan(&Type::Int32, &Type::Int32), None);
        assert_eq!(plan(&Type::Int32, &Type::Float64), Some(ConvKind::NumCast));
        assert_eq!(plan(&Type::Float32, &Type::Float64), Some(ConvKind::NumCast));
        assert_eq!(plan(&Type::Int8, &Type::Int32), Some(ConvKind::IntResize));
        assert_eq!(plan(&Type::Int32, &Type::UInt32), None, "same width, signedness only");
    }

    #[test]
    fn array_and_object_rows() {
        let u8a = Type::Array(Box::new(Type::UInt8));
        let i32a = Type::Array(Box::new(Type::Int32));
        assert_eq!(plan(&u8a, &i32a), Some(ConvKind::FlatArrayRestride));
        assert_eq!(plan(&i32a, &i32a), None);
        let a = rec(&[("x", Type::Int32)], false);
        let b = rec(&[("y", Type::Int32)], false);
        assert_eq!(plan(&a, &b), Some(ConvKind::AnonObjectProject));
        assert_eq!(plan(&a, &rec(&[], false)), None, "an empty target is the open object type: a widen");
    }

    #[test]
    fn union_box_row() {
        let u = Type::Union(vec![Type::Str, Type::Bool]);
        assert_eq!(plan(&Type::Str, &u), Some(ConvKind::Box));
        assert_eq!(plan(&u, &Type::Str), Some(ConvKind::Unbox));
        assert_eq!(convert(&Type::Str, &u).unwrap().result, Ownership::Fresh);
        assert_eq!(convert(&u, &Type::Str).unwrap().result, Ownership::Borrowed);
        assert_eq!(convert(&u, &Type::Int32).unwrap().result, Ownership::Value);
        assert_eq!(plan(&u, &u), None);
    }
}

/// One `LIN_CONV_COERCE <kind|identity>` line per `Coerce` in the lowered module: which named
/// conversion each emitted `Coerce` is according to the table (`identity` = the lowerer emitted a
/// `Coerce` the table calls a no-op: a carry coerce, e.g. a record widened to `T | Null`). The
/// aggregate over a corpus is the matrix of conversions codegen actually has to implement.
pub fn coerce_report(module: &crate::ir::LinModule) -> Vec<String> {
    let mut out = Vec::new();
    for f in &module.functions {
        for b in &f.blocks {
            for i in &b.instructions {
                if let crate::ir::Instruction::Coerce { from_ty, to_ty, .. } = i {
                    let k = match plan(from_ty, to_ty) {
                        Some(k) => format!("{k:?}"),
                        None => "identity".to_string(),
                    };
                    out.push(format!("LIN_CONV_COERCE {k}"));
                }
            }
        }
    }
    out
}
