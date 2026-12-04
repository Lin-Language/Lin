//! FROZEN pre-stage-5 copies of the lowerer's conversion predicates, verbatim, used only by the
//! `LIN_CONV_DRIFT=1` gate (see `conv.rs`): every query the lowerer makes is answered by both these
//! and the table in `conv.rs`, and any disagreement panics. Delete this file (and the hook) once the
//! table has been the sole implementation for a release, like `classify_drift`.

use super::*;
use lin_check::types::Type;

fn is_flat_union_scalar_nullable(ty: &Type) -> bool {
    crate::repr::flat_nullable_scalar(ty).is_some()
}

pub(crate) fn legacy_type_repr_differs(from: &Type, to: &Type) -> bool {
    // ADR-099 NullableSumNode: `S | Null` is a raw nullable `*SumNode`. Between it and `S` (or
    // another `S | Null`) with the SAME tag assignment, `Null`, or the recursive `Named` alias, the
    // pointer carries unchanged. Anything else (a boxed union / Json, a variant record, a sum with a
    // different tag layout) is a real conversion (box / project).
    if is_nullable_sum(from) || is_nullable_sum(to) {
        if matches!(from, Type::Null | Type::Named(_)) || matches!(to, Type::Null | Type::Named(_)) {
            return false;
        }
        return !Type::same_sum_tags(from, to);
    }
    // A sealed scalar record flowing into (or out of) a `Named` type reference: same physical
    // representation (an opaque struct ptr), no conversion. `Named` is treated as union-ish by
    // `is_union_ty` (recursive types are boxed), which would otherwise box/materialize the sealed
    // struct here — see the matching guard + rationale in `lower_coerce_arg`. For Stage 1 a
    // `Named` that a sealed value is compatible with resolves to that sealed Object.
    if (is_sealed_scalar_repr(from) && matches!(to, Type::Named(_)))
        || (is_sealed_scalar_repr(to) && matches!(from, Type::Named(_)))
    {
        return false;
    }
    // UNBOXED SUM TYPE (unboxed-sumtype Stage 1): a value whose type is a Stage-1-eligible sum type
    // is physically a `SumNode*` (the seed). Crossing into a NON-sum slot (Json wildcard, a
    // differently-shaped union, an unsealed object, a concrete variant record) is a representation
    // change — the codegen Coerce materializes/projects the node. The reverse (a Json/boxed/variant
    // source into a sum slot) is likewise a change. When BOTH sides are the SAME sum type there is no
    // change (the SumNode pointer carries verbatim — `from == to` short-circuits via the equal-type
    // checks the callers already do; here we only fire on a genuine mismatch).
    // A sum value flowing into (or out of) a `Named` type reference is the SELF-RECURSIVE-call case
    // (the callee reads the SAME `Named` param consistently as a SumNode — its body's match/FieldGet
    // resolve `Named` to the sum Union). Same physical representation (a SumNode pointer), no
    // conversion — mirrors the sealed-scalar-record `Named` pass-through guard above. Without this,
    // `eligible(sum)=true != eligible(Named)=false` would wrongly materialize the node at the
    // recursive call (the recursive sum-param crash).
    if (crate::repr::sum_type_eligible(from) && matches!(to, Type::Named(_)))
        || (crate::repr::sum_type_eligible(to) && matches!(from, Type::Named(_)))
    {
        return false;
    }
    if crate::repr::sum_type_eligible(from) != crate::repr::sum_type_eligible(to) {
        return true;
    }
    // Two sums with DIFFERENT node layouts (a sub-union `B | C` of `A | B | C`: variant tags are
    // positional) — a `*SumNode` of one is not a `*SumNode` of the other: re-project (#163).
    if crate::repr::sum_type_eligible(from) && !Type::same_sum_tags(from, to) {
        return true;
    }
    // Stage 3: NullableRecord boundary. A nullable sealed ptr (`T | Null`) and a sealed struct
    // (`T`) or Null have the SAME physical layout on the nullable side (raw ptr). The boundary
    // only fires when one side is NullableRecord and the other is some BOXED/union type (e.g.
    // a bare `Union` that is NOT a nullable sealed record). sealed → NullableRecord and
    // Null → NullableRecord are IDENTITY (no coerce needed); NullableRecord → union/Json IS a
    // change (needs boxing via the null-guarded TAG_RECORD path).
    // Mirror: `is_nullable_sealed_record` is excluded from `is_union_ty`, so the union arm below
    // does NOT fire for `T | Null`. We only need to coerce when NullableRecord meets a boxed slot.
    //
    // IMPORTANT: return false EARLY for the identity cases (sealed↔NullableRecord and Null↔NullableRecord).
    // Without an early return the sealed-mismatch check below (is_sealed_scalar_repr(from) !=
    // is_sealed_scalar_repr(to)) would fire for `Trip → Trip|Null` and wrongly emit a coerce.
    if is_nullable_sealed_record(from) || is_nullable_sealed_record(to) {
        // One side is NullableRecord. Determine whether a coerce is needed.
        if is_nullable_sealed_record(from) && !is_nullable_sealed_record(to) {
            // NullableRecord → sealed T (identity) or Null (identity): no coerce.
            if is_sealed_scalar_repr(to) || matches!(to, Type::Null) {
                return false;
            }
            // NullableRecord → Json/union/boxed: box with null-guard.
            return true;
        }
        if !is_nullable_sealed_record(from) && is_nullable_sealed_record(to) {
            // sealed T → NullableRecord (identity) or Null → NullableRecord (identity): no coerce. Stage 7:
            // a sealed record with a DIFFERENT layout than the destination's record is re-projected.
            if matches!(from, Type::Null) {
                return false;
            }
            if is_sealed_scalar_repr(from) {
                return match (crate::repr::sealed_fields(from), crate::repr::nullable_sealed_record(to)) {
                    (Some(a), Some(b)) => !(Type::same_layout(a, b)),
                    _ => true,
                };
            }
            // Json/union/boxed → NullableRecord: project.
            return true;
        }
        // Both NullableRecord. Same layout: same repr, no coerce. DIFFERENT record layouts
        // (`{v,s} | Null` -> `{s} | Null`, width subtyping): the raw pointer cannot be reinterpreted
        // (field offsets differ) — re-project into the destination layout.
        return !matches!((crate::repr::nullable_sealed_record(from), crate::repr::nullable_sealed_record(to)), (Some(a), Some(b)) if Type::same_layout(a, b));
    }
    // Named-alias NullableRecord boundary: `Union([Named("T"), Null])` where `Named("T")` is the
    // cycle-breaking opaque ref for a self-recursive sealed record type. Physically this IS a raw
    // nullable sealed-struct pointer — same physical representation as the resolved NullableRecord
    // and as the sealed struct itself. `is_union_ty` returns true for any `Union`, so without this
    // guard the union arm below would fire for `Tree → Union([Named("Tree"),Null])` and wrap the
    // sealed struct in a boxed map — a UAF/segfault on field access or RC.
    //   sealed(T) → Named-alias-nullable : identity (same ptr)
    //   Null       → Named-alias-nullable : identity (null ptr)
    //   Named-alias-nullable → Named-alias-nullable : identity
    //   Named-alias-nullable → sealed(T) : identity
    //   Named-alias-nullable → Null      : identity
    //   Named-alias-nullable → union/Json/boxed : needs coerce (box with null-guard)
    //   boxed/union → Named-alias-nullable       : needs coerce (project/materialize)
    if crate::repr::is_named_nullable_union(from) || crate::repr::is_named_nullable_union(to) {
        let from_nan = crate::repr::is_named_nullable_union(from);
        let to_nan = crate::repr::is_named_nullable_union(to);
        if from_nan && !to_nan {
            // Named-alias-nullable → sealed T or Null: identity.
            if is_sealed_scalar_repr(to) || matches!(to, Type::Null) { return false; }
            if is_nullable_sealed_record(to) { return false; }
            // → union/boxed: coerce.
            return true;
        }
        if !from_nan && to_nan {
            // sealed T → Named-alias-nullable: identity.
            if is_sealed_scalar_repr(from) || matches!(from, Type::Null) { return false; }
            if is_nullable_sealed_record(from) { return false; }
            // boxed/union → Named-alias-nullable: coerce.
            return true;
        }
        // Both Named-alias-nullable: same repr.
        return false;
    }
    // FLAT-UNION scalar-nullable boundary (VA.1 CPR). A `Scalar | Null` union is passed/returned BY
    // VALUE as a flat `{ i1, i64 }` struct, NOT a boxed `TaggedVal*`. So it has a DIFFERENT physical
    // repr from a boxed union / Json / `TypeVar` wildcard (a heap ptr). Both are `is_union_ty`, so the
    // union arm below MISSES this (true != true → false). Without a Coerce here, a `.for`/combinator
    // callback whose inferred `UInt32 | Null` body flows into the AnyVal callback ABI returned the raw
    // `{ i1, i64 }` into a `ptr` signature — an LLVM "return type does not match" verify failure (the
    // RAPTOR `addTransfer` callback). Codegen's Coerce boxes the flat union to a `TaggedVal*` (or
    // unboxes on the reverse edge). A flat union meeting a CONCRETE scalar/heap type is already caught
    // by the union arm (`is_union_ty` differs), so this only adds the flat-vs-boxed-union case.
    if is_flat_union_scalar_nullable(from) != is_flat_union_scalar_nullable(to) {
        return true;
    }
    // The union/Json box boundary.
    if is_union_ty(from) != is_union_ty(to) {
        return true;
    }
    // The sealed scalar-record boundary (sealed-records Stage 1). A sealed scalar struct and a
    // boxed `LinObject` (an unsealed object literal, or — via the union arm above already — a
    // Json value) are physically DIFFERENT representations even though `Type`'s PartialEq treats
    // them as structurally equal (it ignores `sealed`). So whenever exactly one side is a sealed
    // scalar record, a `Coerce` must be inserted: codegen's `compile_ir_coerce` then PROJECTS a
    // boxed source into a fresh sealed struct (Object→sealed) or MATERIALIZES a sealed struct into
    // a boxed LinObject (sealed→Object). When BOTH sides are the same sealed scalar record there
    // is no repr difference (no coercion). (sealed↔union is already covered by the union arm.)
    if is_sealed_scalar_repr(from) != is_sealed_scalar_repr(to) {
        return true;
    }
    // Both sealed scalar records but a DIFFERENT field layout (e.g. a wider sealed type projected
    // to a narrower one): their physical layouts differ, so re-project. `Type` PartialEq compares
    // the field maps, so `from != to` here means a different shape.
    if is_sealed_scalar_repr(from) && is_sealed_scalar_repr(to) && !from.layout_eq(to) {
        return true;
    }
    // The sealed-record ARRAY boundary (sealed-records Stage 3). A packed sealed-scalar array
    // (`Pt[]`, elem_tag 0xFE contiguous unboxed buffer) and a BOXED array of the same shape (an
    // `Object[]` of boxed `LinObject`s — e.g. a combinator result `pts.map(p => { ... })` whose
    // lambda returns an UNSEALED object literal) are physically DIFFERENT representations, even
    // though their `Type`s compare equal (PartialEq ignores `sealed`). Without a `Coerce` here, a
    // boxed `Object[]` bound to a `Pt[]`-annotated slot is read by downstream packed-dispatched ops
    // (index / `.for` / field read) as a contiguous struct buffer → garbage (the `7 7` mis-read).
    // Codegen's `compile_ir_coerce` already PROJECTS a boxed array into a fresh packed buffer
    // (`sealed_array_project_owned`) / MATERIALIZES a packed array to a tagged `Object[]`
    // (`sealed_array_to_tagged`) for exactly this Coerce — this arm just makes the lowerer emit it.
    // Gate: exactly one side is a packed sealed-scalar array AND the other is a BOXED-element array
    // (unsealed Object / Json / union / TypeVar / Map element). Mirrors `param_elem_is_boxed_repr`
    // (the function-ARGUMENT boundary's trigger) so a `Named`-element array (a self-recursive alias
    // the callee reads as the SAME packed struct) and same-shape packed↔packed arrays pass through
    // unchanged — and matches codegen's `sealed_array_elem(_).is_some()` XOR gate EXACTLY.
    if is_sealed_scalar_array(from) && param_elem_is_boxed_repr(to) {
        return true;
    }
    if param_elem_is_boxed_repr(from) && is_sealed_scalar_array(to) {
        return true;
    }
    false
}

pub(crate) fn legacy_scalar_numeric_repr_differs(from: &Type, to: &Type) -> bool {
    if !from.is_numeric() || !to.is_numeric() {
        return false;
    }
    // Int vs float: representation differs. Float vs float: differs only across widths
    // (Float32 vs Float64). Int vs int width changes are handled separately by
    // `int_width_repr_differs` (this predicate stays focused on the int↔float / float-width
    // boundary, since a flat-int array's element type matches its members and must NOT be
    // re-strided here).
    from.is_float() != to.is_float() || (from.is_float() && to.is_float() && from != to)
}

pub(crate) fn legacy_int_width_repr_differs(from: &Type, to: &Type) -> bool {
    from.is_integer()
        && to.is_integer()
        && from.bit_width() != to.bit_width()
}

pub(crate) fn legacy_flat_scalar_array_repr_differs(from: &Type, to: &Type) -> bool {
    if let (Type::FixedArray(_), Type::Array(te)) = (from, to) {
        return te.is_flat_scalar();
    }
    // AnyVal -> flat scalar array: `lin_array_as_flat` yields a fresh +1 array (#154).
    if let (true, Type::Array(te)) = (from.is_any_val(), to) {
        return te.is_flat_scalar();
    }
    if let (Type::Array(fe), Type::Array(te)) = (from, to) {
        return fe.is_flat_scalar() && te.is_flat_scalar() && fe != te;
    }
    false
}

pub(crate) fn legacy_anon_object_slot_repr_differs(from: &Type, to: &Type) -> bool {
    matches!((from, to),
        (Type::Object { sealed: false, fields: ff, .. }, Type::Object { sealed: false, fields: tf, .. })
        if ff != tf && !tf.is_empty())
}

