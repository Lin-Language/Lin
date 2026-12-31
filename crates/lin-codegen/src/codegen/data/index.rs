use super::super::builder_ext::BuilderExt;
use inkwell::values::BasicValueEnum;
use inkwell::{AddressSpace, IntPredicate};
use lin_common::tags::{TAG_ARRAY, TAG_INT32, TAG_INT64, TAG_MAP, TAG_RECORD, TAG_STR, TAG_SUMNODE, TAG_UINT64};
use lin_check::types::Type;
use super::super::Codegen;
use super::super::types::SlotStore;

/// Returns `true` when `ty` is an integer-literal union (e.g. `DayOfWeek = 0|1|…|6`),
/// meaning its runtime representation is a boxed `TaggedVal*` wrapping a small int.
fn key_ty_is_int_literal_union(ty: &Type) -> bool {
    matches!(ty, Type::Union(vs) if vs.iter().all(|v| matches!(v, Type::IntLit(_))))
}

/// If `fields` is a sealed record whose keys are exactly `"0"`, `"1"`, …, `"N-1"` (all
/// decimal digit strings starting at 0, contiguous) and all values share the same SCALAR type
/// (non-heap), return `(base_offset, slot_size_bytes, field_type)`.
/// This shape arises from `{ IntLitUnion: V }` expansion (e.g. `{ DayOfWeek: Boolean }`).
fn sealed_seq_int_key_layout(fields: &indexmap::IndexMap<String, Type>) -> Option<(u64, u64, Type)> {
    if fields.is_empty() { return None; }
    // All keys must be exactly "0", "1", ..., "N-1".
    for (i, k) in fields.keys().enumerate() {
        if k != &i.to_string() { return None; }
    }
    // All values must share the same scalar type (no heap fields — those need retain).
    let mut it = fields.values();
    let first_ty = it.next().unwrap().clone();
    if Codegen::field_slot(&first_ty).is_heap() { return None; } // heap field
    for ty in it {
        if ty != &first_ty { return None; }
    }
    // Slot size via bit_width (scalars only at this point).
    let slot_sz = first_ty.bit_width().map(|b| (b as u64) / 8).unwrap_or(1).max(1);
    // Verify that the real layout is exactly SEALED_HEADER + i * slot_sz for each field.
    // (Always true for uniform scalars with no alignment gap, but guard defensively.)
    let base = Codegen::SEALED_HEADER;
    for (i, (k, _)) in fields.iter().enumerate() {
        let expected = base + i as u64 * slot_sz;
        let (actual, _) = Codegen::sealed_field_layout(fields, k);
        if actual != expected { return None; }
    }
    Some((base, slot_sz, first_ty))
}

/// A record layout's descriptor, and the fields it places.
pub(crate) type FieldLayout<'ctx> = (inkwell::values::PointerValue<'ctx>, indexmap::IndexMap<String, Type>);

const PREFETCH_DISTANCE: u64 = 16;

/// A map the lookups of a walked list's elements go to, and its hint.
pub(crate) struct HintedMap<'a, 'ctx> {
    pub(crate) map: HintedMapValue<'ctx>,
    pub(crate) hint: &'a lin_ir::ir::LookupHint,
}

pub(crate) enum HintedMapValue<'ctx> {
    Value(BasicValueEnum<'ctx>),
    /// The global the map is bound in, null until the binding is initialised.
    Global(inkwell::values::PointerValue<'ctx>),
}

struct PrefetchWalk<'ctx> {
    data: inkwell::values::PointerValue<'ctx>,
    idx: inkwell::values::IntValue<'ctx>,
    len: inkwell::values::IntValue<'ctx>,
    done: inkwell::basic_block::BasicBlock<'ctx>,
}

impl<'ctx> Codegen<'ctx> {

    /// An array container, also behind a union whose only other member is `Null` (#713): its element
    /// reads go through the same element-type arms (the predicate the repr seed shares).
    pub(crate) fn array_like_container(ty: &Type) -> bool {
        lin_ir::repr::array_like_container(ty)
    }

    /// The sealed-field map of a `T | Null` value's raw representation: the resolved fields for a
    /// resolved nullable sealed record, EMPTY for the self-recursive `Named | Null` form (whose
    /// layout is only known to the struct's own descriptor). `None` for any other type.
    pub(crate) fn nr_like_fields(ty: &Type) -> Option<indexmap::IndexMap<String, Type>> {
        if let Some(f) = Self::nullable_sealed_record_type(ty) {
            Some(f.clone())
        } else if Self::is_named_nullable_union(ty) {
            Some(indexmap::IndexMap::new())
        } else {
            None
        }
    }

    /// Project a BORROWED boxed `T | Null` (`TaggedVal*`, or null) into the raw nullable struct
    /// pointer (a fresh +1, or null). A resolved record is re-projected field by field; the
    /// self-recursive `Named` form (empty `fields`) was boxed as TAG_RECORD (`box_nullable_record`),
    /// so its payload IS the struct: unwrap it and retain.
    pub(crate) fn project_nr_from_box(
        &mut self,
        tagged: BasicValueEnum<'ctx>,
        fields: &indexmap::IndexMap<String, Type>,
    ) -> BasicValueEnum<'ctx> {
        self.project_nr_from_box_or_map(tagged, fields, None)
    }

    /// [`Self::project_nr_from_box`]; for the self-recursive form (empty `fields`), a box that is
    /// not a TAG_RECORD (a `fromJson` map) is projected at `map_fields`, the alias's resolved
    /// layout, when given (instead of trapping). A TAG_RECORD box is still unwrapped as is.
    pub(crate) fn project_nr_from_box_or_map(
        &mut self,
        tagged: BasicValueEnum<'ctx>,
        fields: &indexmap::IndexMap<String, Type>,
        map_fields: Option<&indexmap::IndexMap<String, Type>>,
    ) -> BasicValueEnum<'ctx> {
        if !fields.is_empty() {
            return self.nullable_record_from_borrowed_tagged(tagged, fields);
        }
        let ptr_ty_local = self.context.ptr_type(AddressSpace::default());
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let is_null = self.emit_tagged_is_null(tagged.into_pointer_value());
        let hit_bb = self.context.append_basic_block(llvm_fn, "nrn_hit");
        let merge_bb = self.context.append_basic_block(llvm_fn, "nrn_merge");
        self.builder.conditional_branch(is_null, merge_bb, hit_bb);
        let miss_pred = self.builder.get_insert_block().unwrap();
        self.builder.position_at_end(hit_bb);
        // Only a TAG_RECORD box wraps the struct itself. Anything else (a materialized TAG_MAP, a
        // AnyVal value) cannot be re-projected without the record's field layout — trap rather than
        // misread the payload as a sealed struct.
        let tag = self.builder.call(self.rt.get_tag, &[tagged.into()], "nrn_tag")
            .try_as_basic_value().unwrap_basic().into_int_value();
        let is_rec = self.builder.int_compare(inkwell::IntPredicate::EQ, tag,
            self.context.i8_type().const_int(lin_common::tags::TAG_RECORD as u64, false), "nrn_isrec");
        let rec_bb = self.context.append_basic_block(llvm_fn, "nrn_rec");
        let bad_bb = self.context.append_basic_block(llvm_fn, "nrn_bad");
        self.builder.conditional_branch(is_rec, rec_bb, bad_bb);
        self.builder.position_at_end(bad_bb);
        let map_proj = match map_fields {
            Some(mf) => {
                let p = self.sealed_project_from_hint(tagged, &Type::TypeVar(u32::MAX), mf, Some(mf));
                let pred = self.builder.get_insert_block().unwrap();
                self.builder.unconditional_branch(merge_bb);
                Some((p, pred))
            }
            None => {
                let msg = self.compile_string_lit("internal error: recursive nullable record held a non-record box");
                let no_loc = self.context.ptr_type(inkwell::AddressSpace::default()).const_null();
                self.builder.call(self.rt.panic, &[msg.into(), no_loc.into()], "");
                self.builder.unreachable();
                None
            }
        };
        self.builder.position_at_end(rec_bb);
        let payload = self.builder.call(self.rt.unbox_ptr, &[tagged.into()], "nrn_payload")
            .try_as_basic_value().unwrap_basic();
        self.emit_rc_retain_inline(payload.into_pointer_value());
        let hit_pred = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(merge_bb);
        let phi = self.builder.phi(ptr_ty_local, "nrn_phi");
        phi.add_incoming(&[(&ptr_ty_local.const_null(), miss_pred), (&payload, hit_pred)]);
        if let Some((p, pred)) = map_proj {
            phi.add_incoming(&[(&p, pred)]);
        }
        phi.as_basic_value()
    }

    /// Convert a BORROWED `TaggedVal*` read out of a map slot into the raw `T | Null` representation
    /// (PERFORMANCE.md § Nullable records): a null pointer (missing key) OR a stored `TAG_NULL` becomes a null raw pointer
    /// without being dereferenced; any other value is projected into a fresh +1 sealed struct.
    pub(crate) fn nullable_record_from_borrowed_tagged(
        &mut self,
        tagged: BasicValueEnum<'ctx>,
        fields: &indexmap::IndexMap<String, Type>,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty_local = self.context.ptr_type(AddressSpace::default());
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let is_null = self.emit_tagged_is_null(tagged.into_pointer_value());
        let hit_bb = self.context.append_basic_block(llvm_fn, "nr_mget_hit");
        let merge_bb = self.context.append_basic_block(llvm_fn, "nr_mget_merge");
        self.builder.conditional_branch(is_null, merge_bb, hit_bb);
        let miss_pred = self.builder.get_insert_block().unwrap();
        self.builder.position_at_end(hit_bb);
        let projected = self.sealed_project_from_hint(tagged, &Type::TypeVar(u32::MAX), fields, Some(fields));
        let hit_pred = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(merge_bb);
        let phi = self.builder.phi(ptr_ty_local, "nr_mget_phi");
        phi.add_incoming(&[(&ptr_ty_local.const_null(), miss_pred), (&projected, hit_pred)]);
        phi.as_basic_value()
    }
    /// Coerce an IR value to a raw heap pointer (LinObject*/LinArray*/LinString*): if the
    /// static type is a union (boxed TaggedVal*) OR the value isn't already a pointer, unbox
    /// it; otherwise pass through. Used by the dynamic object/array helper intrinsics.
    pub(crate) fn ir_as_raw_ptr(&mut self, v: BasicValueEnum<'ctx>, ty: &Type) -> BasicValueEnum<'ctx> {
        if Self::is_union_type(ty) || !v.is_pointer_value() {
            self.builder.call(self.rt.unbox_ptr, &[v.into()], "ir_raw_ptr").try_as_basic_value().unwrap_basic()
        } else {
            v
        }
    }

    /// Normalise an array-length argument to i64: unbox a boxed Int32 if needed, then
    /// sign-extend. Used by the array-allocate helpers.
    pub(crate) fn ir_n_to_i64(&mut self, n: Option<BasicValueEnum<'ctx>>, n_ty: Option<&Type>) -> inkwell::values::IntValue<'ctx> {
        let i64_ty = self.context.i64_type();
        let Some(n) = n else { return i64_ty.const_zero() };
        if n.is_pointer_value() {
            let n_i32 = self.builder.call(self.rt.unbox_int32, &[n.into()], "ir_n_unbox").try_as_basic_value().unwrap_basic().into_int_value();
            return self.builder.int_s_extend(n_i32, i64_ty, "ir_n64");
        }
        if n.is_int_value() {
            let _ = n_ty;
            self.builder.int_s_extend_or_bit_cast(n.into_int_value(), i64_ty, "ir_n64")
        } else {
            i64_ty.const_zero()
        }
    }

    /// Finish an index whose runtime read produced an OWNED +1 `TaggedVal*` (`res`, possibly null).
    /// A union result is that box as-is. A concrete result is unboxed, a heap payload is retained so
    /// it outlives the box, and the box is released — otherwise the box would leak every evaluation.
    pub(crate) fn finish_owned_box_result(&mut self, res: BasicValueEnum<'ctx>, result_ty: &Type) -> BasicValueEnum<'ctx> {
        if let Some(sum_ty) = Self::nullable_sum_type(result_ty) {
            // PERFORMANCE.md § Nullable sums: owned box -> raw `S | Null` (a fresh +1 node, or null); drop the box.
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            let projected = self.project_nullable_sumnode(res, &Type::TypeVar(u32::MAX), &sum_ty, llvm_fn);
            self.builder.call(self.rt.tagged_release, &[res.into()], "");
            return projected;
        }
        if let Some(fields) = Self::nullable_sealed_record_type(result_ty) {
            // Owned box -> raw `T | Null` (PERFORMANCE.md § Nullable records): project (fresh +1 struct, or null), drop the box.
            let fields = fields.clone();
            let projected = self.nullable_record_from_borrowed_tagged(res, &fields);
            self.builder.call(self.rt.tagged_release, &[res.into()], "");
            return projected;
        }
        if Self::is_union_type(result_ty) {
            return res;
        }
        let unboxed = self.unbox_tagged_val_to_type(res, result_ty);
        // An object result is already a fresh +1 (a sealed record is projected or aliased with a
        // retain, an open object is `lin_union_force_to_map`'s +1 map): retaining it again leaked
        // every record element an array pattern read out of a boxed `R[]` (#539).
        if Self::result_is_heap_pointer(result_ty) && !matches!(result_ty, Type::Object { .. }) && unboxed.is_pointer_value() {
            self.emit_rc_retain_inline(unboxed.into_pointer_value());
        }
        self.builder.call(self.rt.tagged_release, &[res.into()], "");
        unboxed
    }

    /// Convert a BORROWED map-slot `TaggedVal*` (from `lin_map_get_int_into` / `lin_map_get_tagged_key_into`,
    /// null on a miss) into the static `result_ty` representation. Mirrors the String-key path's
    /// post-lookup handling so int-keyed and string-keyed maps agree for every value representation
    /// (packed sealed array, bare sealed record, nullable sealed record, union, scalar).
    fn map_slot_to_result(&mut self, tagged: BasicValueEnum<'ctx>, result_ty: &Type) -> BasicValueEnum<'ctx> {
        if Self::sealed_array_elem(result_ty).is_some() {
            return self.compile_ir_unbox_keep_packed(tagged, /*arr=*/true);
        }
        if let Some(fields) = Self::sealed_fields(result_ty) {
            let fields = fields.clone();
            return self.sealed_project_from(tagged, &Type::TypeVar(u32::MAX), &fields);
        }
        if let Some(fields) = Self::nullable_sealed_record_type(result_ty) {
            // A stored TAG_NULL (not only a missing key) must become a null raw pointer (#119).
            let fields = fields.clone();
            return self.nullable_record_from_borrowed_tagged(tagged, &fields);
        }
        if Self::is_union_type(result_ty) {
            tagged
        } else {
            self.unbox_tagged_val_to_type(tagged, result_ty)
        }
    }

    /// Read the inline tagged slot at `slot` (a BORROWED `TaggedVal*`) as a value of static type
    /// `result_ty` (stage 7 / D2). A genuinely boxed result (`Union`, `AnyVal`, handles) is the slot
    /// pointer itself: BORROWED, the lowerer takes the owning copy (`CloneBox`). A raw nullable record,
    /// a sum, a nullable sum, a packed record or a packed array is PROJECTED into the packed form its
    /// type implies — a fresh +1 the lowerer registers owned (`tagged_read_is_fresh`). Anything else
    /// (string, array, closure, scalar) is unboxed out of the slot, borrowed.
    pub(crate) fn tagged_slot_read_as(&mut self, slot: BasicValueEnum<'ctx>, result_ty: &Type) -> BasicValueEnum<'ctx> {
        use lin_check::classify::{classify, TypeClass};
        match classify(result_ty) {
            TypeClass::Boxed(_) | TypeClass::NamedNullable => slot,
            TypeClass::Sum | TypeClass::NullableSum => self.unbox_tagged_val_to_type(slot, result_ty),
            _ => self.map_slot_to_result(slot, result_ty),
        }
    }

    /// A numeric element of a tuple or number list: the packed load of a `T`-packed buffer, the slot of a tagged
    /// one, and the runtime's conversion for a buffer packed at another width.
    pub(crate) fn tuple_scalar_get(&mut self, arr: BasicValueEnum<'ctx>, idx: inkwell::values::IntValue<'ctx>, elem_ty: &Type, proven_inbounds: bool) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let tag_p = unsafe { self.builder.gep(i8_ty, arr.into_pointer_value(), &[i64_ty.const_int(4, false)], "tup_tag_p") };
        let tag = self.builder.load(i8_ty, tag_p, "tup_tag").into_int_value();
        let want = i8_ty.const_int(self.flat_elem_tag(elem_ty) as u64, false);
        let packed = self.builder.int_compare(IntPredicate::EQ, tag, want, "tup_packed");
        let flat_bb = self.context.append_basic_block(llvm_fn, "tup_flat");
        let other_bb = self.context.append_basic_block(llvm_fn, "tup_other");
        let slot_bb = self.context.append_basic_block(llvm_fn, "tup_slot");
        let dyn_bb = self.context.append_basic_block(llvm_fn, "tup_dyn");
        let merge_bb = self.context.append_basic_block(llvm_fn, "tup_merge");
        self.builder.conditional_branch(packed, flat_bb, other_bb);

        self.builder.position_at_end(flat_bb);
        let flat = self.flat_array_get(arr, idx, elem_ty, proven_inbounds);
        let flat_end = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);

        self.builder.position_at_end(other_bb);
        let tagged = self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(0xFF, false), "tup_tagged");
        self.builder.conditional_branch(tagged, slot_bb, dyn_bb);

        self.builder.position_at_end(slot_bb);
        let slot = self.tagged_array_slot(arr, idx);
        let from_slot = self.unbox_tagged_val_to_type(slot, elem_ty);
        let slot_end = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);

        self.builder.position_at_end(dyn_bb);
        let get_tagged_fn = self.get_or_declare_fn("lin_array_get_tagged", ptr_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
        let boxed = self.builder.call(get_tagged_fn, &[arr.into(), idx.into()], "tup_get").try_as_basic_value().unwrap_basic();
        let from_box = self.unbox_tagged_val_to_type(boxed, elem_ty);
        self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
        let dyn_end = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);

        self.builder.position_at_end(merge_bb);
        let phi = self.builder.phi(flat.get_type(), "tup_elem");
        phi.add_incoming(&[(&flat, flat_end), (&from_slot, slot_end), (&from_box, dyn_end)]);
        phi.as_basic_value()
    }

    /// Whether `ty` certainly holds no null. A type this cannot tell of, `AnyVal` among them, may.
    fn excludes_null(ty: &Type) -> bool {
        match ty {
            Type::Bool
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
            | Type::StrLit(_)
            | Type::IntLit(_)
            | Type::Array(_)
            | Type::FixedArray(_)
            | Type::Object { .. }
            | Type::Map { .. }
            | Type::Function { .. }
            | Type::Iterator(_)
            | Type::Shared(_)
            | Type::Stream(_)
            | Type::Promise(_) => true,
            Type::Union(members) => members.iter().all(Self::excludes_null),
            Type::Null | Type::Named(_) | Type::TypeVar(_) | Type::Opaque(..) | Type::Never => false,
        }
    }

    /// Fault where a read by key found no field and its type has no `null` to give: the key's literal
    /// type names only fields, so the value was written through an `AnyVal`.
    fn fault_unless_null_fits(&mut self, result_ty: &Type) {
        if Self::excludes_null(result_ty) {
            let message = self.compile_string_lit("Runtime error: the key is not of its type: the record has no such field");
            self.builder.call(self.rt.type_fault, &[message.into()], "");
        }
    }

    pub(crate) fn compile_ir_index(&mut self, obj: BasicValueEnum<'ctx>, key: BasicValueEnum<'ctx>, obj_ty: &Type, key_ty: &Type, result_ty: &Type, obj_repr: &lin_ir::repr::Repr, proven_inbounds: bool) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        if !obj.is_pointer_value() {
            return ptr_ty.const_null().into();
        }
        // UNBOXED SUM TYPE (unboxed-sumtype Stage 1): when the object operand's repr is a SumNode, an
        // `obj[key]` index is served by materializing the node (the discriminant read the shipped
        // match-dispatch `scrut["kind"] == "circle"` lowers to), NOT `lin_object_get` on a non-LinObject.
        // NOTE: currently INERT — no temp carries `Packed(SumNode)` yet (the repr seed is gated off
        // pending the call ABI; see `repr::type_seed`), so this branch is never taken on the present
        // corpus. It is the wired index/dispatch site the ABI follow-up activates.
        if let Some(sum_ty) = obj_repr.nullable_sumnode_sum_ty() {
            // PERFORMANCE.md § Nullable sums: `(S | Null)[k]` — a null receiver reads Null (safe access). The
            // result is a +1 box (or null).
            let _ = sum_ty;
            let key_raw = if Self::is_union_type(key_ty) && key.is_pointer_value() {
                self.builder.call(self.rt.unbox_ptr, &[key.into()], "ns_idx_kstr").try_as_basic_value().unwrap_basic()
            } else {
                key
            };
            let getter = self.get_or_declare_fn("lin_sumnode_get_field", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
            let got = self.builder.call(getter, &[obj.into(), key_raw.into()], "ns_idx_get").try_as_basic_value().unwrap_basic();
            return self.finish_owned_box_result(got, result_ty);
        }
        if let Some(sum_ty) = obj_repr.sumnode_sum_ty() {
            let sum_ty = sum_ty.clone();
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            // Runtime key: materialize the whole node to a fresh LinMap* once, then map_get.
            let obj_box = self.sumnode_materialize_to_object(obj, &sum_ty, llvm_fn).into_pointer_value();
            let key_raw = if Self::is_union_type(key_ty) && key.is_pointer_value() {
                self.builder.call(self.rt.unbox_ptr, &[key.into()], "sumnode_idx_kstr").try_as_basic_value().unwrap_basic()
            } else {
                key
            };
            let got = self.emit_map_get(obj_box, key_raw, "sumnode_idx_get").try_as_basic_value().unwrap_basic();
            let cloned = if got.is_pointer_value() {
                let clone_fn = self.get_or_declare_fn("lin_tagged_clone", ptr_ty.fn_type(&[ptr_ty.into()], false));
                self.builder.call(clone_fn, &[got.into()], "sumnode_idx_clone").try_as_basic_value().unwrap_basic()
            } else {
                got
            };
            self.builder.call(self.rt.map_release, &[obj_box.into()], "");
            if Self::nullable_sum_type(result_ty).is_some() {
                // A recursive child read through an un-narrowed receiver (`z["c"]`, typed
                // `S | Null` — PERFORMANCE.md § Nullable sums): the owned box → a fresh +1 node, or null.
                return self.finish_owned_box_result(cloned, result_ty);
            }
            return cloned;
        }
        // `AnyVal` receiver with a statically-numeric key (`j[1]`): the receiver could be an array, a
        // map/object, `Null`, or a scalar at runtime — dispatch on its RUNTIME tag (spec §7.1) rather
        // than assuming an array. `lin_union_get_int` returns an OWNED +1 box (null = `Null`).
        if obj_ty.is_any_val() && !Self::is_union_type(key_ty) && (key_ty.is_numeric() || key.is_int_value()) {
            // Only an INTEGER key can index: a Float or Bool key (`j[1.5]`, `j[true]`) matches no
            // array element / map key, so it is `Null` (safe-bracket §7.1) — never unbox a raw f64
            // as an integer, nor sign-extend an i1.
            let is_bool_key = key.is_int_value() && key.into_int_value().get_type().get_bit_width() == 1;
            if key.is_float_value() || key_ty.is_float() || is_bool_key {
                return ptr_ty.const_null().into();
            }
            let idx = if key.is_int_value() {
                self.array_index_to_i64(key, key_ty)
            } else {
                self.unbox_value(key, &Type::Int64).into_int_value()
            };
            if result_ty.is_any_val() && std::mem::take(&mut self.scratch_request) {
                return self.read_into_stack("lin_union_get_int_value", obj, idx).into();
            }
            let res = self.emit_union_get_int(obj, idx, "ir_any_iget");
            return self.finish_owned_box_result(res, result_ty);
        }
        // When the object is statically AnyVal/union, `obj` is a TaggedVal* wrapping the
        // real Array/Object pointer — unbox it to the raw container pointer before
        // calling the runtime accessors (which expect LinArray*/LinObject*).
        let container = if Self::is_union_type(obj_ty) {
            self.builder.call(self.rt.unbox_ptr, &[obj.into()], "ir_idx_unbox").try_as_basic_value().unwrap_basic()
        } else {
            obj
        };
        // When the object is AnyVal/union AND the key is a runtime-boxed value whose kind isn't
        // statically known (e.g. `arr[j]` where j is a closure param typed AnyVal — it could be
        // an int array-index or a string object-key at runtime), dispatch on the KEY's tag:
        // int → array get, otherwise → object get. The static `is_array_access` test below
        // would misclassify this as object access and a runtime array would return null.
        // Mirrors the AST compile_index pointer-key runtime dispatch.
        // ...but ONLY when the object could DYNAMICALLY be an array — the int-key branch below
        // assumes array indexing (`lin_array_get_tagged`). A CONCRETE map-only union (e.g.
        // `{UInt32: V} | Null`, the inner result of a chained `m[a][b]`) must NOT take this path:
        // array-getting a map returns Null (the chained-index-in-closure bug). It falls through to
        // the typed int-keyed-map path below instead. Genuine `AnyVal` (or a union that really
        // includes an array variant) still dispatches here.
        let obj_could_be_array = obj_ty.is_any_val()
            || matches!(obj_ty, Type::Union(vs)
                if vs.iter().any(|v| matches!(v, Type::Array(_) | Type::FixedArray(_)) || v.is_any_val()));
        if Self::is_union_type(obj_ty)
            && Self::is_union_type(key_ty)
            && key.is_pointer_value()
            && obj_could_be_array
        {
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            let k_tag = self.builder.call(self.rt.get_tag, &[key.into()], "ir_idxk_tag").try_as_basic_value().unwrap_basic().into_int_value();
            let i8t = self.context.i8_type();
            let is_i32 = self.builder.int_compare(IntPredicate::EQ, k_tag, i8t.const_int(TAG_INT32 as u64, false), "ir_k_i32");
            let is_i64 = self.builder.int_compare(IntPredicate::EQ, k_tag, i8t.const_int(TAG_INT64 as u64, false), "ir_k_i64");
            let is_u64 = self.builder.int_compare(IntPredicate::EQ, k_tag, i8t.const_int(TAG_UINT64 as u64, false), "ir_k_u64");
            let is_i32_64 = self.builder.or(is_i32, is_i64, "ir_k_int0");
            let is_int = self.builder.or(is_i32_64, is_u64, "ir_k_int");
            let is_strk = self.builder.int_compare(IntPredicate::EQ, k_tag, i8t.const_int(TAG_STR as u64, false), "ir_k_str");
            let int_b = self.context.append_basic_block(llvm_fn, "ir_idx_intk");
            let chk_str_b = self.context.append_basic_block(llvm_fn, "ir_idx_chkstrk");
            let str_b = self.context.append_basic_block(llvm_fn, "ir_idx_strk");
            let badk_b = self.context.append_basic_block(llvm_fn, "ir_idx_badk");
            let mrg = self.context.append_basic_block(llvm_fn, "ir_idx_kmrg");
            self.builder.conditional_branch(is_int, int_b, chk_str_b);
            // A Float/Bool/Null/other key matches no array element or map key: it is `Null`
            // (safe-bracket §7.1) — never read its payload bits as a `LinString*`.
            self.builder.position_at_end(chk_str_b);
            self.builder.conditional_branch(is_strk, str_b, badk_b);
            self.builder.position_at_end(badk_b);
            self.builder.unconditional_branch(mrg);
            // int key → array get (always returns a valid TaggedVal*).
            self.builder.position_at_end(int_b);
            let idx = self.unbox_value(key, &Type::Int64).into_int_value();
            // `lin_union_get_int` dispatches on the receiver's RUNTIME tag (array / map / other) and
            // returns an OWNED +1 box. The receiver could be an array but is not statically known to
            // be one, so `lin_array_get_tagged` on the unboxed container would misread a map arm.
            // Both key arms return OWNED boxes (the string arm clones its borrowed `map_get` slot);
            // `index_result_convention` mirrors this as `Own`.
            let arr_res = self.emit_union_get_int(obj, idx, "ir_idx_any_iget");
            let int_exit = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(mrg);
            // string key → map get: dispatch on the container's tag (TAG_MAP only; no other producers).
            self.builder.position_at_end(str_b);
            let key_raw = self.builder.call(self.rt.unbox_ptr, &[key.into()], "ir_idxk_str").try_as_basic_value().unwrap_basic();
            let obj_tag = self.builder.call(self.rt.get_tag, &[obj.into()], "ir_idx_otag").try_as_basic_value().unwrap_basic().into_int_value();
            let is_map = self.builder.int_compare(IntPredicate::EQ, obj_tag, i8t.const_int(TAG_MAP as u64, false), "ir_idx_ismap");
            let is_rec_only = self.builder.int_compare(IntPredicate::EQ, obj_tag, i8t.const_int(TAG_RECORD as u64, false), "ir_idx_isrec");
            let is_sum = self.builder.int_compare(IntPredicate::EQ, obj_tag, i8t.const_int(TAG_SUMNODE as u64, false), "ir_idx_issum");
            let is_rec = self.builder.or(is_rec_only, is_sum, "ir_idx_isrecsum");
            let mget_b = self.context.append_basic_block(llvm_fn, "ir_idx_mget");
            let chk_rec_b = self.context.append_basic_block(llvm_fn, "ir_idx_chkrec");
            let rec_b = self.context.append_basic_block(llvm_fn, "ir_idx_recget");
            let onull_b = self.context.append_basic_block(llvm_fn, "ir_idx_onull");
            let omrg = self.context.append_basic_block(llvm_fn, "ir_idx_omrg");
            self.builder.conditional_branch(is_map, mget_b, chk_rec_b);
            self.builder.position_at_end(mget_b);
            let mget_borrowed = self.emit_map_get(container, key_raw, "ir_idx_msget").try_as_basic_value().unwrap_basic();
            // Normalise to OWNED (+1) so all arms agree (null stays null).
            let clone_fn = self.get_or_declare_fn("lin_tagged_clone", ptr_ty.fn_type(&[ptr_ty.into()], false));
            let mget = self.builder.call(clone_fn, &[mget_borrowed.into()], "ir_idx_msclone").try_as_basic_value().unwrap_basic();
            let mget_exit = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(omrg);
            self.builder.position_at_end(chk_rec_b);
            self.builder.conditional_branch(is_rec, rec_b, onull_b);
            // Sealed record (TAG_RECORD) boxed in the AnyVal: descriptor-driven field read, returns an
            // OWNED +1 box (or null).
            self.builder.position_at_end(rec_b);
            let rec_res = self.emit_record_or_sumnode_get_field(obj_tag, container, key_raw);
            let rec_exit = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(omrg);
            self.builder.position_at_end(onull_b);
            self.builder.unconditional_branch(omrg);
            self.builder.position_at_end(omrg);
            let ophi = self.builder.phi(ptr_ty, "ir_idx_ophi");
            ophi.add_incoming(&[(&mget, mget_exit), (&rec_res, rec_exit), (&ptr_ty.const_null(), onull_b)]);
            let str_res = ophi.as_basic_value();
            let str_exit = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(mrg);
            self.builder.position_at_end(mrg);
            let phi = self.builder.phi(ptr_ty, "ir_idx_kphi");
            phi.add_incoming(&[(&arr_res, int_exit), (&str_res, str_exit), (&ptr_ty.const_null(), badk_b)]);
            let res = phi.as_basic_value();
            return self.finish_owned_box_result(res, result_ty);
        }
        // Union/nullable wrapper around a typed int-keyed map: when `obj_ty` is a union (e.g.
        // `{ UInt8: V } | Null`) AND the union contains a Map variant whose key is an integer type,
        // AND the access key is a concrete numeric value — dispatch through `lin_map_get_int_into`.
        //
        // Without this guard, the `is_array_access` check below fires (because `key_ty.is_numeric()`
        // is true) and calls `lin_array_get_tagged` on the unboxed LinMap* — treating the map as an
        // array and returning null. This is the root cause of the "nested int-keyed map" bug:
        //   `o["B"][1]` where `o: { String: { UInt8: Int32 } }` — `o["B"]` yields
        //   `{ UInt8: Int32 } | Null` (union), so the inner `[1]` hits this path.
        //
        // `container` at this point is already the unboxed raw `LinMap*` (line 71-75 above).
        // The key may arrive BOXED (a `*TaggedVal`) even for an int-keyed map: e.g. a chained index
        // `m[a][b]` inside a closure whose `b` is a destructured `.entries` param typed `AnyVal`, so
        // `key_ty.is_numeric()` is false AND `key.is_int_value()` is false (it's a pointer). The key
        // extraction below already unboxes a pointer key, but without `key.is_pointer_value()` here
        // the whole path was skipped and the outer index fell through to a wrong accessor → Null.
        if Self::is_union_type(obj_ty) && (key_ty.is_numeric() || key.is_int_value() || key.is_pointer_value()) {
            let int_map_variant: Option<()> = match obj_ty {
                Type::Union(vs) => vs.iter().find_map(|v| match v {
                    Type::Map { key: k, .. } if k.is_integer() => Some(()),
                    _ => None,
                }),
                Type::Map { key: k, .. } if k.is_integer() => Some(()),
                _ => None,
            };
            if int_map_variant.is_some() && obj_could_be_array {
                // The receiver may be an ARRAY or a map at runtime: `lin_map_get_int_into` would read an
                // array as a map. Dispatch on the runtime tag; returns an OWNED +1 box
                // (`index_result_convention` reports `Own` for this shape).
                let i64_key = self.int_map_key_to_i64(key, key_ty);
                let res = self.emit_union_get_int(obj, i64_key, "ir_nm_uget");
                return self.finish_owned_box_result(res, result_ty);
            }
            if int_map_variant.is_some() {
                let i64_key = self.int_map_key_to_i64(key, key_ty);
                // lin_map_get_int_into returns a BORROWED interior `*const TaggedVal`.
                let tagged = self.emit_map_get_int(container, i64_key, "ir_nmget_int").try_as_basic_value().unwrap_basic();
                if let Some(fields) = Self::nullable_sealed_record_type(result_ty) {
                    let fields = fields.clone();
                    return self.nullable_record_from_borrowed_tagged(tagged, &fields);
                }
                return if Self::is_union_type(result_ty) {
                    // The result's ownership follows `index_result_convention`, which the lowerer and the ownership
                    // passes read. An integer key is `Borrow` (the IR clones the slot itself), so hand back the
                    // borrowed slot: cloning it here as well leaked one box per read (`it[1][2]` over
                    // `type ITree = { Int32: ITree }`). Any other key (a boxed or float key) is `Own`: clone it.
                    if lin_ir::ownership_verify::index_result_convention(obj_ty, key_ty) == lin_ir::ir::Convention::Borrow {
                        return tagged;
                    }
                    let clone_fn = self.get_or_declare_fn("lin_tagged_clone",
                        ptr_ty.fn_type(&[ptr_ty.into()], false));
                    self.builder.call(clone_fn, &[tagged.into()], "ir_nmget_clone").try_as_basic_value().unwrap_basic()
                } else {
                    // Concrete result type (e.g. Int32): unbox the scalar directly from the
                    // borrowed slot — no heap allocation needed. A plain heap result is retained so this arm
                    // hands back +1 like every other union-receiver arm (the lowerer drops its own Retain, #395).
                    let v = self.unbox_tagged_val_to_type(tagged, result_ty);
                    if Self::index_heap_result_needs_retain(result_ty) && v.is_pointer_value() {
                        self.emit_rc_retain_inline(v.into_pointer_value());
                    }
                    v
                };
            }
        }
        // Typed index-signature map `{ String: T }` (ADR-026): `m[k]` is an O(1) hashed lookup.
        // The key is a String (raw LinString*, or unbox an AnyVal/union-boxed key); the result is
        // `T | Null` — `lin_map_get_into` returns null for a missing key, which `unbox_tagged_val_to_type`
        // maps to the language Null.
        if let Type::Map { key: map_key_ty, value: map_elem, .. } = obj_ty {
            let _ = map_elem;
            // GENERIC-keyed map `{ K: V }` read in a type-erased (boxed) generic body (ADR-026):
            // the key's static type is a TypeVar, so whether the map is String- or Int-keyed is
            // only known at runtime. Dispatch on the boxed key's tag (`lin_map_get_tagged_key_into`)
            // rather than assuming a String key, which would read an int key box as a LinString.
            let generic_key = matches!(map_key_ty.as_ref(), Type::TypeVar(_))
                && !key_ty.is_string_ish()
                && key.is_pointer_value();
            if generic_key {
                let f = self.get_or_declare_fn("lin_map_get_tagged_key_into",
                    ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), ptr_ty.into()], false));
                let out = self.map_get_out("ir_mget_gk");
                let tagged = self.builder.call(f, &[container.into(), key.into(), out.into()], "ir_mget_gk").try_as_basic_value().unwrap_basic();
                return self.map_slot_to_result(tagged, result_ty);
            }
            // Int-keyed map: coerce the key to i64 and call lin_map_get_int_into.
            if map_key_ty.is_int_map_key() {
                let i64_key = self.int_map_key_to_i64(key, key_ty);
                let tagged = self.emit_map_get_int(container, i64_key, "ir_mget_int").try_as_basic_value().unwrap_basic();
                return self.map_slot_to_result(tagged, result_ty);
            }
            // String-keyed map path (existing logic).
            // unboxed-sumtype Stage 3: a `{ String: Expr }` map slot holds a KEEP-PACKED `TAG_SUMNODE`
            // (the `emit_map_set` keep-packed store). Decide the keep-packed read-back from the map's
            // VALUE type (`obj_ty = Map{value:elem}`) — not `result_ty`, which is the wider `Expr | Null`
            // safe-access view whose `Named`/`| Null` shape the codegen sum predicate may not match.
            // When the value type is a sum type, unwrap the slot's TAG_SUMNODE to the still-packed
            // `*SumNode` (+retain) — the read-back twin of the keep-packed store. A missing key unwraps
            // to a null pointer (Null). The downstream `sum|Null` consumer materializes via `box_value`.
            let key_str = if key_ty.is_string_ish() {
                key
            } else if Self::is_union_type(key_ty) && key.is_pointer_value() {
                self.builder.call(self.rt.unbox_ptr, &[key.into()], "ir_mkey_unbox").try_as_basic_value().unwrap_basic()
            } else {
                key
            };
            // KEEP-PACKED read-back: when the map value type is a PACKED sealed array / sealed record,
            // the slot holds a keep-packed handle (a TaggedVal wrapping the still-packed buffer, stored
            // by `emit_map_set`'s `compile_ir_box_keep_packed`). Unbox it as a packed pointer + retain
            // (`compile_ir_unbox_keep_packed`) — a fresh +1 owner matching what the old materialize path
            // produced (so the projection's scheduled Release balances). Zero copy: the inner buffer
            // never materializes. `lin_map_get_into` returns a BORROWED interior TaggedVal*, so the retain on
            // the unboxed payload is what gives the result its own reference. A packed sealed value can
            // ONLY have been stored via that keep-packed store into a real `LinMap`, so the container is
            // guaranteed TAG_MAP here — the direct `map_get` is sound. (These helpers are called
            // directly; the never-emitted `Box/UnboxKeepPacked` IR opcodes were removed.)
            if Self::sealed_array_elem(result_ty).is_some() {
                let tagged = self.emit_map_get(container, key_str, "ir_mget").try_as_basic_value().unwrap_basic();
                return self.compile_ir_unbox_keep_packed(tagged, /*arr=*/true);
            }
            // Bare sealed-record result (a NARROWED `m[k]` read — index-place narrowing can give the
            // Index a bare `T` result type): the slot holds a MATERIALIZED boxed `LinObject` (see
            // `emit_map_set` — bare records are never keep-packed in map slots, a sealed struct is
            // not a `LinObject` and cannot be tag-dispatched). PROJECT the boxed object into a fresh
            // +1 sealed struct — the same ownership the old unbox-keep-packed read produced, so the
            // projection's scheduled Release balances identically.
            if let Some(fields) = Self::sealed_fields(result_ty) {
                let fields = fields.clone();
                let tagged = self.emit_map_get(container, key_str, "ir_mget").try_as_basic_value().unwrap_basic();
                return self.sealed_project_from(tagged, &Type::TypeVar(u32::MAX), &fields);
            }
            // Stage 3 NullableRecord: `T | Null` result where T is a sealed record. The slot holds
            // a MATERIALIZED TAG_MAP (see `emit_map_set` — bare records materialize before store).
            // `lin_map_get_into` returns a borrowed TaggedVal*(TAG_MAP) for a hit, or null for a miss.
            // Project the hit into a fresh +1 sealed struct; return null ptr for a miss.
            // NullableRecord repr = raw `*T` (non-null) or null — no TaggedVal wrapper.
            if let Some(fields) = Self::nullable_sealed_record_type(result_ty) {
                let fields = fields.clone();
                let tagged = self.emit_map_get(container, key_str, "ir_mget_nr").try_as_basic_value().unwrap_basic();
                return self.nullable_record_from_borrowed_tagged(tagged, &fields);
            }
            // GENERAL read. `container` is a RAW pointer (the `{ String: T }` ABI passes the unboxed
            // container, not a boxed TaggedVal), so its tag is NOT readable here — we rely on the
            // AnyVal→Map coercion boundary (`compile_ir_coerce`) having already materialized any
            // object-shaped source into a real `LinMap`, so a `Type::Map` value is always a `LinMap`
            // at runtime. Inline the first-probe hit path (cached hash_word + slot check); fall back to the
            // runtime `lin_map_get_into` for misses, collisions, and unusual value_kind states.
            let tagged = self.inline_map_get_str(container, key_str, "ir_mget");
            // A sum value is stored as its node (`TAG_SUMNODE`); the consumer of the borrowed box for
            // an `S | Null` result dispatches on the tag.
            return if Self::is_union_type(result_ty) {
                tagged
            } else {
                self.unbox_tagged_val_to_type(tagged, result_ty)
            };
        }
        // Union/`T|Null` container with a typed Map member that has integer keys:
        // `outer["key"][int_key]` where `outer["key"]` evaluates to `{ K: V } | Null`.
        // The `container` has already been unboxed from the TaggedVal* wrapper to a raw
        // LinMap* by the `is_union_type` check above. Route to `lin_map_get_int_into` rather
        // than the array path below (which would read off a LinArray, not a LinMap).
        // This fires BEFORE the `is_array_access` test that would otherwise capture the
        // numeric key and mis-route it to `emit_array_get`.
        if Self::is_union_type(obj_ty) && key_ty.is_integer() {
            let int_map_elem = match obj_ty {
                Type::Union(vs) => vs.iter().find_map(|v| match v {
                    Type::Map { key: k, value: e, .. } if k.is_integer() => Some((**e).clone()),
                    _ => None,
                }),
                Type::Map { key: k, value: e, .. } if k.is_integer() => Some((**e).clone()),
                _ => None,
            };
            if let Some(_elem) = int_map_elem {
                let i64_key = self.int_map_key_to_i64(key, key_ty);
                let tagged = self.emit_map_get_int(container, i64_key, "ir_umget_int").try_as_basic_value().unwrap_basic();
                return self.map_slot_to_result(tagged, result_ty);
            }
        }
        // Array indexing when the object is an array type or the key is numeric (any int
        // width — e.g. an Int32 literal index like `lines[0]`, not just i64).
        let record_with_int_key = (matches!(obj_ty, Type::Object { .. }) || obj_repr.nullable_record_fields().is_some()) && key.is_int_value();
        let is_array_access = !record_with_int_key
            && (matches!(obj_ty, Type::Array(_) | Type::FixedArray(_))
                || key_ty.is_numeric()
                || (key.is_int_value() && key.get_type() != self.context.bool_type().into()));
        if is_array_access {
            // Key may arrive as a raw int or a boxed TaggedVal* — unbox to i64.
            if !key.is_int_value() && !key.is_pointer_value() {
                return ptr_ty.const_null().into();
            }
            let idx = self.array_index_to_i64(key, key_ty);
            // Sealed-record array element (Stage 3): `arr[i]` yields a whole sealed-record value.
            // Materialize a FRESH standalone sealed struct (header + payload copied) so the result
            // is an ownable +1 value the standard retain/release/field-read machinery handles. The
            // hot `arr[i].field` access never reaches here (it is fused upstream to a direct scalar
            // load); this path covers `val p = arr[i]` / passing an element as a whole value.
            // STAGE 3: packed-sealed-array ASSUME read from the object operand's repr (proven by the
            // pass + verifier to match where the old `sealed_array_elem(obj_ty)` gate fired).
            if obj_repr.packed_sealed_array_layout().is_some() {
                if let Some(fields) = Self::sealed_fields(result_ty) {
                    let fields = fields.clone();
                    return self.sealed_array_materialize_elem(container, idx, &fields);
                }
            }
            // Flat scalar element: read the unboxed scalar directly (mirrors AST `flat_array_get`).
            // A fixed-length array (`[T1, T2, ...]`) may be packed or tagged: it is read by
            // `tuple_scalar_get` below, which dispatches on the runtime tag.
            if Self::is_flat_scalar(result_ty) && !matches!(obj_ty, Type::FixedArray(_)) {
                return self.flat_array_get(container, idx, result_ty, proven_inbounds);
            }
            // UNBOXED SUM TYPE: a `Shape[]` element was stored MATERIALIZED (a boxed LinObject). Read
            // it back and PROJECT into a fresh SumNode so the consumer sees the packed repr the type
            // implies (the result is genuinely a SumNode — repr-consistent for verify).
            if Self::is_sum_type(result_ty) {
                // Fast path: a keep-packed slot of this exact sum type is returned retained with no
                // box allocation; anything else (materialised map, other layout, out of bounds) takes the
                // general read below.
                let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                let want_desc = self.sumnode_descriptor(result_ty);
                // The keep-packed hit is checked inline (`lin_array_get_sumnode`'s test: a non-null tagged
                // `0xFF` array, an in-bounds slot holding a `TAG_SUMNODE` node of this descriptor), so the hot
                // read is a handful of loads and one retain with no call. Any failed check takes the general
                // read below.
                let i64_ty = self.context.i64_type();
                let i8_ty = self.context.i8_type();
                let slow_bb = self.context.append_basic_block(llvm_fn, "ir_aget_slow");
                let merge_bb = self.context.append_basic_block(llvm_fn, "ir_aget_merge");
                let hdr_bb = self.context.append_basic_block(llvm_fn, "ir_aget_kp_hdr");
                let slot_bb = self.context.append_basic_block(llvm_fn, "ir_aget_kp_slot");
                let node_bb = self.context.append_basic_block(llvm_fn, "ir_aget_kp_node");
                let desc_bb = self.context.append_basic_block(llvm_fn, "ir_aget_kp_desc");
                let hit_bb = self.context.append_basic_block(llvm_fn, "ir_aget_kp_hit");
                let cont_p = container.into_pointer_value();
                let arr_i = self.builder.ptr_to_int(cont_p, i64_ty, "ir_aget_kp_arr");
                let arr_null = self.builder.int_compare(IntPredicate::EQ, arr_i, i64_ty.const_zero(), "ir_aget_kp_null");
                // A read of an array known to hold only packed nodes (`lin_ir::array_form`) makes none
                // of the form checks below: a null array or an index out of range faults, anything else
                // is a hit. `LIN_VERIFY_ARRAY_FORM` compiles the checks back in: a miss on such a read
                // aborts, a miss on any other read is reported when a log file is named.
                let trusted = std::mem::take(&mut self.index_trusted_form) && matches!(obj_ty, Type::Array(_));
                let verify = super::super::r#match::verify_array_form();
                let checked = !trusted || verify;
                let report_fn = self.get_or_declare_fn("lin_verify_array_form_failed",
                    self.context.void_type().fn_type(&[self.context.i32_type().into(), ptr_ty.into(), i64_ty.into()], false));
                let mut miss_edge = |this: &mut Self, code: u64| -> inkwell::basic_block::BasicBlock<'ctx> {
                    if !verify {
                        return slow_bb;
                    }
                    let here = this.builder.get_insert_block().unwrap();
                    let bb = this.context.append_basic_block(llvm_fn, "ir_aget_kp_vfy");
                    this.builder.position_at_end(bb);
                    let code = if trusted { code + 16 } else { code };
                    this.builder.call(report_fn, &[this.context.i32_type().const_int(code, false).into(), container.into(), idx.into()], "");
                    this.builder.unconditional_branch(slow_bb);
                    this.builder.position_at_end(here);
                    bb
                };
                let oob_fn = self.get_or_declare_fn("lin_flat_array_oob_at",
                    self.context.void_type().fn_type(&[ptr_ty.into(), i64_ty.into(), ptr_ty.into(), ptr_ty.into()], false));
                self.add_fn_attrs(oob_fn, &["noreturn"]);
                let off = |n: u64| i64_ty.const_int(n, false);
                if checked {
                    let null_edge = miss_edge(self, 0);
                    self.builder.conditional_branch(arr_null, null_edge, hdr_bb);
                } else {
                    let null_bb = self.context.append_basic_block(llvm_fn, "ir_aget_kp_uninit");
                    self.builder.conditional_branch(arr_null, null_bb, hdr_bb);
                    self.builder.position_at_end(null_bb);
                    let f = self.get_or_declare_fn("lin_array_read_before_init", self.context.void_type().fn_type(&[], false));
                    self.add_fn_attrs(f, &["noreturn"]);
                    self.builder.call(f, &[], "");
                    self.builder.unreachable();
                }
                self.builder.position_at_end(hdr_bb);
                let elem_tag_p = unsafe { self.builder.gep(i8_ty, cont_p, &[off(4)], "ir_aget_kp_etp") };
                let len_p = unsafe { self.builder.gep(i8_ty, cont_p, &[off(8)], "ir_aget_kp_lenp") };
                let len_raw = self.builder.load(i64_ty, len_p, "ir_aget_kp_len");
                self.tbaa_tag_hdr(len_raw);
                let len = len_raw.into_int_value();
                let data_p = unsafe { self.builder.gep(i8_ty, cont_p, &[off(24)], "ir_aget_kp_datap") };
                let data_raw = self.builder.load(ptr_ty, data_p, "ir_aget_kp_data");
                self.tbaa_tag_hdr(data_raw);
                let data = data_raw.into_pointer_value();
                // Positive-only: a negative index is out of bounds, and the general read below wraps.
                let at = idx;
                let at_u = self.unsigned_index(idx);
                let bound = self.index_bound(idx, len);
                let in_bounds = self.builder.int_compare(IntPredicate::ULT, at_u, bound, "ir_aget_kp_inb");
                let neg_bb = self.context.append_basic_block(llvm_fn, "ir_aget_kp_neg");
                if checked {
                    let elem_tag = self.builder.load(i8_ty, elem_tag_p, "ir_aget_kp_et").into_int_value();
                    let tagged_arr = self.builder.int_compare(IntPredicate::EQ, elem_tag, i8_ty.const_int(0xFF, false), "ir_aget_kp_tagged");
                    let ok1 = self.builder.and(tagged_arr, in_bounds, "ir_aget_kp_ok1");
                    let miss_bb = self.context.append_basic_block(llvm_fn, "ir_aget_kp_miss");
                    self.builder.conditional_branch(ok1, slot_bb, miss_bb);
                    self.builder.position_at_end(miss_bb);
                    let is_neg = self.builder.int_compare(IntPredicate::SLT, at, i64_ty.const_zero(), "ir_aget_kp_isneg");
                    if verify {
                        let untagged_edge = miss_edge(self, 1);
                        let chk_bb = self.context.append_basic_block(llvm_fn, "ir_aget_kp_vfy_inb");
                        self.builder.conditional_branch(is_neg, neg_bb, chk_bb);
                        self.builder.position_at_end(chk_bb);
                        self.builder.conditional_branch(in_bounds, untagged_edge, slow_bb);
                    } else {
                        self.builder.conditional_branch(is_neg, neg_bb, slow_bb);
                    }
                } else {
                    // Every miss of the bounds test is the out-of-bounds fault: no general read.
                    self.builder.conditional_branch(in_bounds, slot_bb, neg_bb);
                }
                self.builder.position_at_end(neg_bb);
                let loc = self.fault_loc_arg();
                self.builder.call(oob_fn, &[cont_p.into(), at.into(), loc.into(), ptr_ty.const_null().into()], "");
                self.builder.unreachable();
                self.builder.position_at_end(slot_bb);
                let byte_off = self.builder.int_mul(at_u, off(16), "ir_aget_kp_boff");
                let slot = unsafe { self.builder.gep(i8_ty, data, &[byte_off], "ir_aget_kp_slot") };
                let node_p = unsafe { self.builder.gep(i8_ty, slot, &[off(8)], "ir_aget_kp_nodep") };
                if checked {
                    let slot_tag = self.builder.load(i8_ty, slot, "ir_aget_kp_st").into_int_value();
                    let is_sum = self.builder.int_compare(IntPredicate::EQ, slot_tag, i8_ty.const_int(lin_common::tags::TAG_SUMNODE as u64, false), "ir_aget_kp_issum");
                    let not_sum_edge = miss_edge(self, 2);
                    self.builder.conditional_branch(is_sum, node_bb, not_sum_edge);
                } else {
                    self.builder.unconditional_branch(node_bb);
                }
                self.builder.position_at_end(node_bb);
                let node = self.builder.load(ptr_ty, node_p, "ir_aget_kp_node").into_pointer_value();
                if checked {
                    let node_i = self.builder.ptr_to_int(node, i64_ty, "ir_aget_kp_node_i");
                    let node_nn = self.builder.int_compare(IntPredicate::NE, node_i, i64_ty.const_zero(), "ir_aget_kp_nn");
                    let null_node_edge = miss_edge(self, 3);
                    self.builder.conditional_branch(node_nn, desc_bb, null_node_edge);
                    self.builder.position_at_end(desc_bb);
                    let desc_p = unsafe { self.builder.gep(i8_ty, node, &[off(8)], "ir_aget_kp_descp") };
                    let desc = self.builder.load(ptr_ty, desc_p, "ir_aget_kp_desc").into_pointer_value();
                    let desc_i = self.builder.ptr_to_int(desc, i64_ty, "ir_aget_kp_desc_i");
                    let want_i = self.builder.ptr_to_int(want_desc, i64_ty, "ir_aget_kp_want_i");
                    let same_desc = self.builder.int_compare(IntPredicate::EQ, desc_i, want_i, "ir_aget_kp_same");
                    let other_desc_edge = miss_edge(self, 4);
                    self.builder.conditional_branch(same_desc, hit_bb, other_desc_edge);
                } else {
                    self.builder.unconditional_branch(desc_bb);
                    self.builder.position_at_end(desc_bb);
                    self.builder.unconditional_branch(hit_bb);
                }
                self.builder.position_at_end(hit_bb);
                // A read straight into by-value storage takes no reference: the payload is copied here.
                let copy_into = match self.index_copy_into.take() {
                    Some((layout, storage)) if matches!(&layout, lin_ir::repr::Layout::SumNode { sum_ty } if Type::same_sum_tags(sum_ty, result_ty)) => Some((layout, storage)),
                    other => {
                        self.index_copy_into = other;
                        None
                    }
                };
                let fast: BasicValueEnum<'ctx> = match &copy_into {
                    Some((layout, storage)) => {
                        let payload = self.copy_load(layout, node);
                        self.copy_store(layout, *storage, &payload);
                        (*storage).into()
                    }
                    None => {
                        self.emit_rc_retain_inline(node);
                        node.into()
                    }
                };
                let fast_bb = self.builder.get_insert_block().unwrap();
                self.builder.unconditional_branch(merge_bb);
                if !checked {
                    // No edge reaches the general read.
                    let _ = slow_bb.remove_from_function();
                    self.builder.position_at_end(merge_bb);
                    return fast;
                }
                self.builder.position_at_end(slow_bb);
                let get_tagged_fn = self.get_or_declare_fn("lin_array_get_tagged",
                    ptr_ty.fn_type(&[ptr_ty.into(), self.context.i64_type().into()], false));
                let tagged = self.builder.call(get_tagged_fn, &[container.into(), idx.into()], "ir_aget_sum").try_as_basic_value().unwrap_basic();
                let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                let node = self.sumnode_project_from_boxed(tagged, result_ty, result_ty, llvm_fn);
                // `lin_array_get_tagged` returned a FRESH +1 box; the projection is an independent
                // +1 node (a retained kept-packed node or a rebuilt one), so drop the box.
                self.builder.call(self.rt.tagged_release, &[tagged.into()], "");
                let node: BasicValueEnum<'ctx> = match &copy_into {
                    Some((layout, storage)) => {
                        let payload = self.copy_load(layout, node.into_pointer_value());
                        self.copy_store(layout, *storage, &payload);
                        self.emit_sumnode_release_inline(node.into_pointer_value(), result_ty);
                        (*storage).into()
                    }
                    None => node,
                };
                let slow_end = self.builder.get_insert_block().unwrap();
                self.builder.unconditional_branch(merge_bb);
                self.builder.position_at_end(merge_bb);
                let phi = self.builder.phi(ptr_ty, "ir_aget_sum_phi");
                phi.add_incoming(&[(&fast, fast_bb), (&node, slow_end)]);
                return phi.as_basic_value();
            }
            // `(T | Null)[]` element with a sealed-record `T` (PERFORMANCE.md § Nullable records): the type-determined
            // representation of a `T | Null` value is a RAW struct pointer or null, never a
            // `TaggedVal*`. Read the owned element box and project it (fresh +1 struct / null).
            if let (Some(fields), true) = (Self::nr_like_fields(result_ty), Self::array_like_container(obj_ty)) {
                // The self-recursive `Named | Null` form: a literal stores the element as a record
                // box (unwrapped as is), but `fromJson` stores a map, projected at the record's
                // layout when the alias resolves (#714).
                let map_fields = if fields.is_empty() { Type::nullable_record_fields(result_ty) } else { None };
                let res: BasicValueEnum = self.array_get_into_stack(container, idx).into();
                let projected = self.project_nr_from_box_or_map(res, &fields, map_fields.as_ref());
                self.drop_stack_elem(res.into_pointer_value());
                return projected;
            }
            // A bare sealed-record element read off an array whose static type is NOT a packed sealed
            // array: chiefly a recursive record's own `Tree[]` field (`Array(Named("Tree"))`, whose
            // element the checker unrolls to the record body, #569). Such an array's runtime storage
            // is not fixed by its type: a literal or `fromJson` builds a tagged (0xFF) array, but a
            // `map`/`filter` result stored into the field keeps its pointer-backed 0xFD form (every
            // runtime array primitive dispatches on `elem_tag`, and keep-packed is the design for
            // sealed arrays crossing into a boxed slot). The raw `lin_array_get` below assumes 0xFF
            // `LinArrayElem` slots and read a 0xFD struct pointer as a box (a segfault). Read the
            // element through the dispatching `lin_array_get_tagged` (an owned +1 box for every
            // elem_tag) and project it into a fresh +1 struct, as the `T | Null` arm above does.
            if let (Some(fields), true) = (Self::sealed_fields(result_ty), Self::array_like_container(obj_ty) && !matches!(obj_ty, Type::FixedArray(_))) {
                let fields = fields.clone();
                let res: BasicValueEnum = self.array_get_into_stack(container, idx).into();
                let projected = self.sealed_project_from(res, &Type::TypeVar(u32::MAX), &fields);
                self.drop_stack_elem(res.into_pointer_value());
                return projected;
            }
            // For TypeVar/Union result, use lin_array_get_tagged so the result is always
            // a valid TaggedVal* regardless of whether the array is flat or tagged.
            if Self::is_union_type(result_ty) {
                if std::mem::take(&mut self.scratch_request) {
                    if std::mem::take(&mut self.tag_only_request) {
                        return self.array_get_tag_only(container, idx).into();
                    }
                    return self.array_get_into_stack(container, idx).into();
                }
                let get_tagged_fn = self.get_or_declare_fn("lin_array_get_tagged",
                    ptr_ty.fn_type(&[ptr_ty.into(), self.context.i64_type().into()], false));
                return self.builder.call(get_tagged_fn, &[container.into(), idx.into()], "ir_aget_tv").try_as_basic_value().unwrap_basic();
            }
            // A tuple's buffer is packed when its positions share one numeric type, also when it is
            // read at a looser tuple type, and tagged otherwise: dispatch on the runtime tag.
            if Self::is_flat_scalar(result_ty) && matches!(obj_ty, Type::FixedArray(_)) {
                return self.tuple_scalar_get(container, idx, result_ty, proven_inbounds);
            }
            if matches!(result_ty, Type::Bool) {
                return self.bool_array_get(container, idx, proven_inbounds);
            }
            let slot = self.tagged_array_slot(container, idx);
            return self.unbox_slot_to_type(slot, result_ty);
        }
        // Sealed record indexed by a NON-LITERAL key (`p[k]`). A sealed record is a packed,
        // header-prefixed struct with NO runtime key table, so a dynamic key can't resolve a slot
        // by offset; reading it as a `LinMap` (the generic object path below) misinterprets the
        // packed bytes and crashes the runtime. The literal-key case is fused upstream (IR
        // lowering → constant-offset FieldGet / Null const); only a runtime key reaches here.
        // Materialize the sealed record to a fresh `LinMap` (its EXACTLY-declared fields — extras
        // already stripped) and do the normal dynamic `lin_map_get_into`, which returns the matching
        // value or Null for an absent key (safe-access §6.1). Clone the (borrowed, interior) result
        // into a fresh owned box and release the temporary map before returning, so nothing
        // dangles once the materialized map is freed.
        // A RAW nullable sealed record (`R | Null`) indexed by a runtime key (#568): a null receiver reads Null; a
        // non-null one is the packed record, indexed as above.
        if let (Some(fields), true) = (obj_repr.nullable_record_fields().cloned(), obj.is_pointer_value()) {
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            let i64_ty = self.context.i64_type();
            let pi = self.builder.ptr_to_int(obj.into_pointer_value(), i64_ty, "nri_p2i");
            let is_null = self.builder.int_compare(IntPredicate::EQ, pi, i64_ty.const_zero(), "nri_isnull");
            let null_b = self.context.append_basic_block(llvm_fn, "nri_null");
            let rec_b = self.context.append_basic_block(llvm_fn, "nri_rec");
            let mrg_b = self.context.append_basic_block(llvm_fn, "nri_mrg");
            self.builder.conditional_branch(is_null, null_b, rec_b);
            self.builder.position_at_end(null_b);
            self.builder.unconditional_branch(mrg_b);
            self.builder.position_at_end(rec_b);
            let rec_ty = match obj_ty {
                Type::Union(ms) => ms.iter().find(|m| **m != Type::Null).cloned().unwrap_or_else(|| obj_ty.clone()),
                other => other.clone(),
            };
            let packed = lin_ir::repr::Repr::Packed(lin_ir::repr::Layout::PackedStruct { fields });
            let got = self.compile_ir_index(obj, key, &rec_ty, key_ty, result_ty, &packed, proven_inbounds);
            let rec_exit = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(mrg_b);
            self.builder.position_at_end(mrg_b);
            if got.is_pointer_value() {
                let phi = self.builder.phi(ptr_ty, "nri_phi");
                phi.add_incoming(&[(&ptr_ty.const_null(), null_b), (&got.into_pointer_value(), rec_exit)]);
                return phi.as_basic_value();
            }
            // The checker types a runtime-key read of `R | Null` as a union that includes Null, so the result is
            // always a pointer (boxed or nullable); a scalar here would have no representation for a null receiver.
            // A scalar result means the checker has narrowed the receiver, so the null edge is never taken.
            if got.is_int_value() {
                let phi = self.builder.phi(got.into_int_value().get_type(), "nri_phi");
                phi.add_incoming(&[(&got.into_int_value().get_type().const_zero(), null_b), (&got.into_int_value(), rec_exit)]);
                return phi.as_basic_value();
            }
            if got.is_float_value() {
                let phi = self.builder.phi(got.into_float_value().get_type(), "nri_phi");
                phi.add_incoming(&[(&got.into_float_value().get_type().const_zero(), null_b), (&got.into_float_value(), rec_exit)]);
                return phi.as_basic_value();
            }
            return got;
        }
        // STAGE 3: a sealed record indexed by a non-literal key — packed-struct ASSUME from repr.
        if let Some(fields) = obj_repr.packed_struct_fields().cloned() {
            if obj.is_pointer_value() {
                // Fast path: sealed record with uniform-scalar sequential-integer fields
                // (e.g. `{ DayOfWeek: Boolean }` = { "0":bool, ..., "6":bool }) indexed by a
                // runtime integer. All fields have decimal-digit names "0".."N-1", uniform scalar
                // type, and uniform slot size → direct GEP: field_ptr = obj + base_off + key * slot.
                // Avoids the full map-materialise (7 alloc+set+free) per call.
                if key_ty.is_int_map_key() || (Self::is_union_type(key_ty) && key.is_pointer_value() && key_ty_is_int_literal_union(key_ty)) {
                    if let Some((base_off, slot_sz, fld_ty)) = sealed_seq_int_key_layout(&fields) {
                        let i64_ty = self.context.i64_type();
                        let i8_ty  = self.context.i8_type();
                        let obj_ptr = obj.into_pointer_value();
                        // Unbox key to i64.
                        let key_i64 = if key.is_int_value() {
                            self.builder.int_s_extend_or_bit_cast(key.into_int_value(), i64_ty, "sseq_k64")
                        } else {
                            self.unbox_value(key, &Type::Int64).into_int_value()
                        };
                        let n = fields.len() as u64;
                        // Bounds-check: 0 ≤ key < n (key is unsigned-comparable even as i64 here
                        // because DayOfWeek values are non-negative small integers).
                        let n_v = i64_ty.const_int(n, false);
                        let oob = self.builder.int_compare(IntPredicate::UGE, key_i64, n_v, "sseq_oob");
                        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                        let ok_b  = self.context.append_basic_block(llvm_fn, "sseq_ok");
                        let oob_b = self.context.append_basic_block(llvm_fn, "sseq_oob");
                        let mrg_b = self.context.append_basic_block(llvm_fn, "sseq_mrg");
                        self.builder.conditional_branch(oob, oob_b, ok_b);
                        // OOB → null (safe-bracket §6.1).
                        self.builder.position_at_end(oob_b);
                        self.fault_unless_null_fits(result_ty);
                        let null_v = ptr_ty.const_null();
                        self.builder.unconditional_branch(mrg_b);
                        let oob_exit = self.builder.get_insert_block().unwrap();
                        // In-bounds → GEP to field.
                        self.builder.position_at_end(ok_b);
                        let byte_off = self.builder.int_mul(key_i64, i64_ty.const_int(slot_sz, false), "sseq_boff");
                        let base_v   = i64_ty.const_int(base_off, false);
                        let total_off = self.builder.int_add(base_v, byte_off, "sseq_toff");
                        let fld_p = unsafe { self.builder.gep(i8_ty, obj_ptr, &[total_off], "sseq_fp") };
                        let llvm_fld = self.llvm_type(&fld_ty);
                        let loaded = self.builder.load(llvm_fld, fld_p, "sseq_v");
                        // Coerce to result_ty if needed (e.g. bool i1 → i1 is already correct).
                        let coerced: BasicValueEnum<'ctx> = if &fld_ty == result_ty {
                            loaded
                        } else {
                            self.compile_ir_coerce(loaded, &fld_ty, result_ty)
                        };
                        let ok_exit = self.builder.get_insert_block().unwrap();
                        self.builder.unconditional_branch(mrg_b);
                        self.builder.position_at_end(mrg_b);
                        // Scalar result (Bool/int): phi between 0 (OOB sentinel) and the loaded value.
                        // Heap/pointer result: phi between null and coerced pointer.
                        if coerced.is_int_value() {
                            let int_ty = coerced.into_int_value().get_type();
                            let zero_v = int_ty.const_zero();
                            let phi = self.builder.phi(int_ty, "sseq_phi");
                            phi.add_incoming(&[(&zero_v, oob_exit), (&coerced.into_int_value(), ok_exit)]);
                            return phi.as_basic_value();
                        } else {
                            let phi = self.builder.phi(ptr_ty, "sseq_phi");
                            phi.add_incoming(&[(&null_v, oob_exit), (&coerced.into_pointer_value(), ok_exit)]);
                            return phi.as_basic_value();
                        }
                    }
                }
                // Any other layout: look the field up by name in the record's descriptor. Field names are
                // strings even when the index-signature key is an integer-literal union
                // (`{ DayOfWeek: V }` has fields "0".."6"), so an integer key is converted first.
                let int_key = key.is_int_value() || key_ty.is_int_map_key() || (Self::is_union_type(key_ty) && key_ty_is_int_literal_union(key_ty));
                let (key_str, int_key_str_to_release) = if int_key {
                    // Extract the raw i64 value from the (possibly boxed) key and convert to string.
                    let i64_val = if key.is_int_value() {
                        self.builder.int_s_extend_or_bit_cast(key.into_int_value(), self.context.i64_type(), "sealed_dynk_i64")
                    } else if key.is_pointer_value() {
                        // Boxed integer (TaggedVal*): unbox to scalar first.
                        let unboxed = self.unbox_value(key, &Type::Int64);
                        unboxed.into_int_value()
                    } else {
                        self.context.i64_type().const_zero()
                    };
                    let key_str_val = self.builder.call(self.rt.int_to_string, &[i64_val.into()], "sealed_dynk_kstr")
                        .try_as_basic_value().unwrap_basic();
                    (key_str_val, true)
                } else if Self::is_union_type(key_ty) && key.is_pointer_value() {
                    let raw = self.builder.call(self.rt.unbox_ptr, &[key.into()], "sealed_dynk_unbox")
                        .try_as_basic_value().unwrap_basic();
                    (raw, false)
                } else {
                    (key, false)
                };
                // An owned +1 box (null for a missing or null field); a heap field is shared with the
                // record, not copied.
                let get_fn = self.get_or_declare_fn("lin_record_get_field", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                let owned = self.builder.call(get_fn, &[obj.into(), key_str.into()], "sealed_dynk_get").try_as_basic_value().unwrap_basic();
                if Self::excludes_null(result_ty) {
                    let missing = self.builder.ptr_to_int(owned.into_pointer_value(), self.context.i64_type(), "sealed_dynk_p");
                    let missing = self.builder.int_compare(IntPredicate::EQ, missing, self.context.i64_type().const_zero(), "sealed_dynk_missing");
                    let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                    let miss_b = self.context.append_basic_block(llvm_fn, "sealed_dynk_miss");
                    let found_b = self.context.append_basic_block(llvm_fn, "sealed_dynk_found");
                    self.builder.conditional_branch(missing, miss_b, found_b);
                    self.builder.position_at_end(miss_b);
                    self.fault_unless_null_fits(result_ty);
                    self.builder.unconditional_branch(found_b);
                    self.builder.position_at_end(found_b);
                }
                // Release the temporary int-to-string result if we created one.
                if int_key_str_to_release {
                    self.builder.call(self.rt.string_release, &[key_str.into()], "");
                }
                // Whatever the result type, the read hands back an owned value in that type's
                // representation (`rc_exact::index_instr_fresh`).
                if Self::is_union_type(result_ty) && !Self::raw_union_repr_result(result_ty) {
                    return owned;
                }
                return self.finish_owned_union_box(owned, result_ty);
            }
            return ptr_ty.const_null().into();
        }
        if record_with_int_key {
            let k64 = self.builder.int_s_extend_or_bit_cast(key.into_int_value(), self.context.i64_type(), "ir_ikey64");
            let ks = self.builder.call(self.rt.int_to_string, &[k64.into()], "ir_ikey_str").try_as_basic_value().unwrap_basic();
            let got = self.compile_ir_index(obj, ks, obj_ty, &Type::Str, result_ty, obj_repr, proven_inbounds);
            self.builder.call(self.rt.string_release, &[ks.into()], "");
            return got;
        }
        // Object key access. lin_map_get_into expects a raw *LinString key; unbox a boxed key.
        let key_str = if key_ty.is_string_ish() {
            key
        } else if Self::is_union_type(key_ty) && key.is_pointer_value() {
            self.builder.call(self.rt.unbox_ptr, &[key.into()], "ir_key_unbox").try_as_basic_value().unwrap_basic()
        } else {
            key
        };
        // When the object is statically AnyVal/union, its runtime value may NOT be an object
        // (e.g. `results["type"]` where results is actually an array). Guard the lookup with
        // a tag check — dispatch on TAG_MAP/TAG_RECORD; otherwise return Null. Without this,
        // lin_map_get_into would read a LinArray*/scalar as a LinMap* and crash. Mirrors the
        // AST compile_index string-key-on-AnyVal path.
        if obj_ty.is_any_val() && result_ty.is_any_val() && key_ty.is_string_ish() && std::mem::take(&mut self.scratch_request) {
            return self.any_key_into_stack(obj, container, key_str).into();
        }
        if Self::is_union_type(obj_ty) {
            // A `{ String: T } | Null` index (e.g. the inner read of a NESTED typed map
            // `outer[a][b]`, where `outer[a]` is `{ String: T } | Null` and is NOT spellable as
            // an `is`-pattern to narrow, ADR-026 §5.1.1) runs through this union path. Its runtime
            // value is a TAG_MAP, so dispatch on the tag: TAG_MAP → `lin_map_get_into` (O(1) hashed),
            // TAG_RECORD → `lin_record_get_field` (descriptor-driven field read, Stage 6a),
            // otherwise Null.
            //
            // OWNERSHIP CONTRACT:
            //   map_get returns a BORROWED `*const TaggedVal` (interior pointer into
            //   the container); `unbox_tagged_val_to_type` reads it without retaining.
            //   lin_record_get_field returns an OWNED `+1 *mut TaggedVal` (a heap-allocated box
            //   that owns a retain on heap-typed fields). To normalise ownership, the TAG_RECORD
            //   arm unboxes the owned box and then releases it, producing a final result that
            //   matches the borrowed-equivalent semantics of the other arms.
            //
            //   Control-flow structure (two-level merge):
            //   entry → is_map? → map_b → inner_mrg
            //         → is_rec? → rec_b → (unbox, release) → final_mrg
            //         → no → inner_mrg (null result)
            //   inner_mrg → (unbox) → final_mrg
            //   final_mrg holds the final unboxed value of the target result type.
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            let obj_tag = self.builder.call(self.rt.get_tag, &[obj.into()], "ir_idx_tag").try_as_basic_value().unwrap_basic().into_int_value();
            let i8t = self.context.i8_type();
            let is_map = self.builder.int_compare(
                IntPredicate::EQ, obj_tag, i8t.const_int(TAG_MAP as u64, false), "ir_idx_is_map");
            let is_record_only = self.builder.int_compare(
                IntPredicate::EQ, obj_tag, i8t.const_int(TAG_RECORD as u64, false), "ir_idx_is_rec");
            let is_sumnode = self.builder.int_compare(
                IntPredicate::EQ, obj_tag, i8t.const_int(TAG_SUMNODE as u64, false), "ir_idx_is_sum");
            let is_record = self.builder.or(is_record_only, is_sumnode, "ir_idx_is_recsum");
            let map_b = self.context.append_basic_block(llvm_fn, "ir_idx_map");
            let chk_rec = self.context.append_basic_block(llvm_fn, "ir_idx_chk_rec");
            let rec_b = self.context.append_basic_block(llvm_fn, "ir_idx_rec");
            let no = self.context.append_basic_block(llvm_fn, "ir_idx_obj_no");
            let inner_mrg = self.context.append_basic_block(llvm_fn, "ir_idx_inner_mrg"); // map/null
            let final_mrg = self.context.append_basic_block(llvm_fn, "ir_idx_final_mrg"); // all paths
            self.builder.conditional_branch(is_map, map_b, chk_rec);
            self.builder.position_at_end(map_b);
            let map_entry = self.inline_map_get_str(container, key_str, "ir_mget_u");
            // OWNERSHIP NORMALISATION: when result_ty is union/AnyVal, the TAG_RECORD arm below
            // returns an OWNED +1 TaggedVal* (from `lin_record_get_field`). To make the phi hold
            // uniformly OWNED values from all arms, clone the borrowed MAP interior pointer here.
            // `lin_tagged_clone` on a null/interior pointer is always safe (null payload → null
            // clone). The TAG_MAP arm's borrowed interior is NOT released — it is an interior
            // slice pointer into the container, not heap-allocated separately. Net: both live paths
            // (TAG_MAP and TAG_RECORD) exit `inner_mrg` / the phi with exactly +1 owned reference.
            // For concrete result_ty the borrow unbox path is fine (scalar extracted before inner_mrg).
            // A `T | Null` sealed-record result is PROJECTED below into the raw nullable struct (a fresh +1 or
            // null) on every arm, like every other nullable-record read (#384): the borrowed map slot is
            // projected directly, so it is not cloned into a box first.
            let nr_result_fields = if lin_ir::repr::union_nullable_record_read(obj_ty, key_ty, result_ty) {
                Self::nullable_sealed_record_type(result_ty).cloned()
            } else {
                None
            };
            let map_result = if nr_result_fields.is_none() && Self::is_union_type(result_ty) {
                let clone_fn = self.get_or_declare_fn(
                    "lin_tagged_clone",
                    ptr_ty.fn_type(&[ptr_ty.into()], false),
                );
                self.builder.call(clone_fn, &[map_entry.into()], "ir_mget_u_own")
                    .try_as_basic_value().unwrap_basic()
            } else {
                map_entry
            };
            let map_exit = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(inner_mrg);
            self.builder.position_at_end(chk_rec);
            self.builder.conditional_branch(is_record, rec_b, no);
            self.builder.position_at_end(no);
            let null_res = ptr_ty.const_null();
            self.builder.unconditional_branch(inner_mrg);
            // inner_mrg: collect owned TaggedVal* (union result) or borrowed (concrete result)
            // from map/null paths, unbox, branch to final.
            self.builder.position_at_end(inner_mrg);
            let inner_phi = self.builder.phi(ptr_ty, "ir_idx_inner_phi");
            inner_phi.add_incoming(&[(&map_result, map_exit), (&null_res, no)]);
            let inner_result_ptr = inner_phi.as_basic_value();
            let inner_unboxed = match &nr_result_fields {
                Some(fields) => self.nullable_record_from_borrowed_tagged(inner_result_ptr, fields),
                None => self.unbox_tagged_val_to_type(inner_result_ptr, result_ty),
            };
            // A sum result is projected into a fresh +1 `*SumNode`, so the cloned box it was read from is dropped here.
            let sum_result = nr_result_fields.is_none() && Self::is_sum_type(result_ty);
            if sum_result {
                self.builder.call(self.rt.tagged_release, &[inner_result_ptr.into()], "");
            }
            // Uniform +1: the TAG_RECORD arm below returns an OWNED concrete heap result, so retain the
            // borrowed map interior here too (null-safe), keeping every arm at +1 (see (B) below).
            if !Self::is_union_type(result_ty) && Self::index_heap_result_needs_retain(result_ty) && inner_unboxed.is_pointer_value() {
                self.emit_rc_retain_inline(inner_unboxed.into_pointer_value());
            }
            // inner_unboxed may be a pointer or a scalar. For the phi we need a uniform type; we use
            // ptr_ty (all LLVM values can be carried as i64 via ptrtoint/inttoptr or just ptr).
            // Actually: we must carry the exact LLVM basic type of the result. Use the LLVM result type.
            let inner_mrg_exit = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(final_mrg);
            // Stage 6a: TAG_RECORD arm — call lin_record_get_field, get owned box, unbox, release.
            self.builder.position_at_end(rec_b);
            let sealed_ptr = self.builder.call(self.rt.unbox_ptr, &[obj.into()], "ir_rec_sptr").try_as_basic_value().unwrap_basic();
            let rec_box = self.emit_record_or_sumnode_get_field(obj_tag, sealed_ptr, key_str);
            // rec_box is null (field not found) or an owned +1 TaggedVal*.
            //
            // TWO ownership paths depending on result_ty:
            //
            // (A) result_ty is Union/AnyVal: the TaggedVal* IS the typed result (already a box).
            //     `unbox_tagged_val_to_type` passes it through unchanged.  We must NOT release
            //     the box — the caller now owns the +1.  (No retain needed either.)
            //
            // (B) result_ty is a concrete type (Int32, Str, Object, …): unbox the box payload
            //     to extract the raw value, retain it if it is a (non-projected) heap pointer so the
            //     retain outlives the box release, then release the box. The result is an OWNED +1
            //     (the box may be the SOLE owner — `lin_record_get_field` materializes a fresh
            //     LinMap for a sum-node field — so it must NOT be returned borrowed). The TAG_MAP arm
            //     retains its borrowed interior the same way, so both arms hand back +1 and the IR
            //     lowering registers the result owned WITHOUT a second retain (#173).
            let rec_unboxed = if nr_result_fields.is_some() {
                // Owned box (or null) -> raw `T | Null`: project (fresh +1 struct / null) and drop the box.
                self.finish_owned_box_result(rec_box, result_ty)
            } else {
                self.unbox_tagged_val_to_type(rec_box, result_ty)
            };
            if sum_result {
                self.builder.call(self.rt.tagged_release, &[rec_box.into()], "");
            }
            if !Self::is_union_type(result_ty) {
                if Self::index_heap_result_needs_retain(result_ty) && rec_unboxed.is_pointer_value() {
                    self.emit_rc_retain_inline(rec_unboxed.into_pointer_value());
                }
                self.builder.call(self.rt.tagged_release, &[rec_box.into()], "");
            }
            // (A) Union result: rec_box IS rec_unboxed; owned +1 handed to caller as-is.
            let rec_exit = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(final_mrg);
            // final_mrg: all paths have produced the same LLVM-type result. Phi to collect.
            self.builder.position_at_end(final_mrg);
            let result_llvm_ty = inner_unboxed.get_type();
            let final_phi = self.builder.phi(result_llvm_ty, "ir_idx_final");
            final_phi.add_incoming(&[(&inner_unboxed, inner_mrg_exit), (&rec_unboxed, rec_exit)]);
            return final_phi.as_basic_value();
        }
        // Stage 6b Phase 2: concrete open-object container is now a LinMap*; use map_get.
        // Inline the first-probe hit path; runtime fallback for misses/collisions.
        let tagged = self.inline_map_get_str(container, key_str, "ir_oget");
        if Self::sealed_array_elem(result_ty).is_some() {
            return self.read_sealed_array_slot_owned(tagged, result_ty);
        }
        // `T | Null` sealed-record result (a generic wrapper `{ "v": T }` instantiated with a nullable record): the slot holds
        // the boxed value; project it into the raw nullable struct (a fresh +1, or null) exactly as the typed-map arm does. Without
        // this the borrowed slot box itself was handed on as the raw pointer and released as a struct (#371).
        if let Some(fields) = Self::nullable_sealed_record_type(result_ty) {
            let fields = fields.clone();
            return self.nullable_record_from_borrowed_tagged(tagged, &fields);
        }
        self.unbox_tagged_val_to_type(tagged, result_ty)
    }

    /// For a `*SumNode` value (or `S | Null`), a box owning a new reference to it to store in a map
    /// slot, so the map holds the value itself. A node held by value has no reference to give, and
    /// is copied into a map object.
    fn sum_map_slot_box(&mut self, value: BasicValueEnum<'ctx>, val_repr: &lin_ir::repr::Repr) -> Option<BasicValueEnum<'ctx>> {
        use lin_ir::repr::{Layout, Repr};
        if !value.is_pointer_value() {
            return None;
        }
        if matches!(val_repr, Repr::Packed(Layout::SumNode { .. } | Layout::NullableSumNode { .. })) {
            let ptr_ty = self.context.ptr_type(AddressSpace::default());
            let boxer = self.get_or_declare_fn("lin_sumnode_box_retained", ptr_ty.fn_type(&[ptr_ty.into()], false));
            return Some(self.builder.call(boxer, &[value.into()], "map_sum").try_as_basic_value().unwrap_basic());
        }
        val_repr.sumnode_sum_ty()?;
        Some(self.box_sumnode_retained(value))
    }

    /// A stack `TAG_RECORD` view of a packed record going into a slot of its own layout. A map copies
    /// the view and takes its own reference to the record, so a box on the heap would only be freed
    /// again.
    fn record_slot_view(&mut self, value: BasicValueEnum<'ctx>, val_ty: &Type, slot_ty: &Type) -> Option<inkwell::values::PointerValue<'ctx>> {
        if !value.is_pointer_value() || Self::sealed_fields(val_ty).is_none() || !self.same_slot_record_layout(val_ty, slot_ty) {
            return None;
        }
        let tag = self.context.i8_type().const_int(TAG_RECORD as u64, false);
        let payload = self.builder.ptr_to_int(value.into_pointer_value(), self.context.i64_type(), "rsv_p");
        Some(self.stack_view_box(tag, payload))
    }

    /// Store a string or list, whose box is only a tag and the pointer, through a stack view. The map
    /// takes its own reference, so the one handed to the store is dropped here.
    fn map_store_wrapped(&mut self, f: inkwell::values::FunctionValue<'ctx>, map_ptr: BasicValueEnum<'ctx>, key: BasicValueEnum<'ctx>, value: BasicValueEnum<'ctx>, val_ty: &Type) -> bool {
        if !value.is_pointer_value() {
            return false;
        }
        let (tag, release) = match val_ty {
            Type::Str | Type::StrLit(_) => (TAG_STR, self.rt.string_release),
            Type::Array(_) | Type::FixedArray(_) => (TAG_ARRAY, self.rt.array_release),
            _ => return false,
        };
        let tag = self.context.i8_type().const_int(tag as u64, false);
        let payload = self.builder.ptr_to_int(value.into_pointer_value(), self.context.i64_type(), "wsv_p");
        let view = self.stack_view_box(tag, payload);
        self.map_write(f, &[map_ptr.into(), key.into(), view.into()]);
        self.builder.call(release, &[value.into()], "");
        true
    }

    /// Store `value` into a typed index-signature map (`lin_map_set`, ADR-026).
    ///
    /// `elem_ty` is the map's value type `T` (from `Type::Map(T)`); `val_ty` is the source
    /// expression's static type, which may be a NARROWER numeric (e.g. an `Int32` variable stored
    /// into a `{ String: Int64 }` map). The value is normalised to `T`'s representation before
    /// storage so the slot reads back `T`-correct regardless of the source width (ADR-026).
    ///
    /// FLAT-SCALAR UNBOXING (ADR-026 follow-up): when `T` is a flat scalar (`is_flat_scalar` —
    /// Int8/16/32/64, UInt8/16/32/64, Float32/64), the scalar is marshalled through a STACK
    /// `TaggedVal` (tag+payload = `T`'s boxed-scalar convention, identical to what an array slot
    /// stores) rather than `box_value`'s HEAP box. `lin_map_set` copies the 16 bytes INLINE into the
    /// slot and `retain_tagged_payload` is a no-op for a scalar tag, so the value lives unboxed in
    /// the slot with NO per-value heap allocation, NO RC, and NO box-shell to free — the analogue of
    /// the flat scalar array store. (The stack TaggedVal is reclaimed automatically; `lin_map_set`
    /// never takes ownership of the passed pointer, it copies from it.)
    ///
    /// Otherwise (a heap value `T`, or a union/AnyVal value): identical ownership contract to
    /// `emit_object_set` — a concrete heap value is freshly heap-boxed and the box shell released
    /// after the set (net zero on the inner; the slot's reference is the one `rc_insert` hands over at
    /// the store), a union value (already a `TaggedVal*`) passes straight through.
    pub(crate) fn emit_map_set(&mut self, map_ptr: BasicValueEnum<'ctx>, key_ptr: BasicValueEnum<'ctx>, value: BasicValueEnum<'ctx>, val_ty: &Type, elem_ty: &Type, val_repr: &lin_ir::repr::Repr) {
        // KEEP-PACKED: when the value is a PACKED sealed array / sealed record (proven by the pass:
        // `val_repr` is `Packed(L)`), store it into the map slot by WRAPPING the still-packed pointer
        // in a 16-byte TaggedVal (`compile_ir_box_keep_packed`, TAG_ARRAY / TAG_RECORD) — O(1), NO
        // `sealed_array_to_tagged` materialize (the O(n) copy that crashed on read-back). `lin_map_set`
        // copies the 16 bytes inline and retains the inner; the shell is freed after. The read-back
        // (`compile_ir_index` Map arm) unboxes it as a packed pointer (`compile_ir_unbox_keep_packed`)
        // feeding SealedArrayFieldGet zero-copy. Always sound: the runtime dispatches release/free on
        // the buffer's `elem_tag` / sealed header, regardless of being wrapped in a TaggedVal slot.
        // (Driven by these helper calls directly; the matching IR opcodes were never emitted and were
        // removed.)
        // A `*SumNode` (or `S | Null`) is stored as the node itself, so every read is the same value.
        if let Some(boxed) = self.sum_map_slot_box(value, val_repr) {
            self.map_write_boxed(self.rt.map_set, &[map_ptr.into(), key_ptr.into(), boxed.into()], Some(boxed), true);
            self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
            if val_repr.nullable_sumnode_sum_ty().is_some() {
                self.release_consumed_sum_operand(value, val_ty);
            }
            return;
        }
        if value.is_pointer_value() {
            let packed_arr = val_repr.packed_sealed_array_layout().is_some();
            // ARRAYS ONLY. A packed sealed ARRAY is a real `LinArray` (elem_tag 0xFE) — every
            // dynamic consumer tag-dispatches on it, so wrapping the still-packed pointer is sound.
            // A bare packed sealed RECORD is NOT a `LinMap`: wrapping it in TAG_RECORD type-
            // confuses every boxed read-back (`m[k]` is `T | Null`, a union — the general read path
            // hands the payload to `lin_map_get_into`, which reads sealed bytes as a LinMap header:
            // the index-cap underflow crash / silent corruption). Bare records fall through to the
            // GENERAL path below: `box_value` MATERIALIZES the sealed struct to a fresh boxed
            // `LinMap` (`sealed_materialize_to_map`), the slot owns the fresh box, and the
            // source struct stays owned by its class — `rc_insert` treats this store as a borrow of the
            // source (`index_set_source_stays_owned`) for exactly this materialize contract (same as the sealed-elem-into-tagged-array store).
            if packed_arr {
                // keep-packed store: wrap the still-packed pointer (O(1) — `lin_box_array`
                // stores the pointer verbatim, NO inner retain, NO `sealed_array_to_tagged` copy).
                // OWNERSHIP: the slot's single owning reference is the one `rc_insert` hands over at
                // the `IndexSet` (a consume of the array's class). `lin_map_set` ALSO retains the inner into the slot, so
                // that DUPLICATE retain is undone by releasing the inner when we free the shell
                // (`lin_tagged_release` = drop inner + free shell). Net codegen effect on the inner is
                // ZERO (retain then release), leaving exactly the IR transfer's +1 as the slot's
                // reference — so the map drop's per-slot release frees it exactly once (ASan
                // detect_leaks verified). Mirrors `emit_object_set`'s fresh-box contract.
                let boxed = self.compile_ir_box_keep_packed(value, /*arr=*/true);
                self.map_write_boxed(self.rt.map_set,
                    &[map_ptr.into(), key_ptr.into(), boxed.into()], Some(boxed), false);
                if boxed.is_pointer_value() {
                    self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
                }
                return;
            }
        }
        // Scalar value: store unboxed via a stack TaggedVal carrying T's tag/payload. Coerce
        // the (possibly narrower) source value to T's numeric representation first so the stored
        // payload is T-correct (e.g. a signed Int32 -1 sign-extends to Int64 -1, not 4294967295).
        if Self::is_slot_scalar(elem_ty, val_ty) {
            let coerced = if val_ty == elem_ty {
                value
            } else {
                self.compile_ir_coerce(value, val_ty, elem_ty)
            };
            let stack_tagged = self.build_tagged_val_alloca(&coerced, elem_ty);
            self.map_write(self.rt.map_set,
                &[map_ptr.into(), key_ptr.into(), stack_tagged.into()]);
            return;
        }
        if let Some(view) = self.record_slot_view(value, val_ty, elem_ty) {
            self.map_write(self.rt.map_set, &[map_ptr.into(), key_ptr.into(), view.into()]);
            return;
        }
        if self.map_store_wrapped(self.rt.map_set, map_ptr, key_ptr, value, val_ty) {
            return;
        }
        let val_is_fresh_box = !Self::is_union_type(val_ty);
        let val_tagged = if val_is_fresh_box {
            self.box_for_slot(value, val_ty, elem_ty)
        } else { value };
        self.map_write_boxed(self.rt.map_set,
            &[map_ptr.into(), key_ptr.into(), val_tagged.into()], val_is_fresh_box.then_some(val_tagged), false);
        if val_is_fresh_box && val_tagged.is_pointer_value() {
            self.builder.call(self.rt.tagged_release, &[val_tagged.into()], "");
        }
    }

    /// Whether a map store of `val_ty` into values of `elem_ty` needs no box: a number, or a flag into flags.
    fn is_slot_scalar(elem_ty: &Type, val_ty: &Type) -> bool {
        Self::is_flat_scalar(elem_ty) || (matches!(elem_ty, Type::Bool) && matches!(val_ty, Type::Bool))
    }

    /// Store `value` into an Int-keyed map slot via `lin_map_set_int`.
    /// `map_ptr` is the raw `LinMap*`; `int_key` is an i64 LLVM value; `elem_ty` is the map's value type.
    /// Mirrors `emit_map_set` but calls the int-key runtime entry point.
    pub(crate) fn emit_map_set_int(&mut self, map_ptr: BasicValueEnum<'ctx>, int_key: BasicValueEnum<'ctx>, value: BasicValueEnum<'ctx>, val_ty: &Type, elem_ty: &Type, val_repr: &lin_ir::repr::Repr) {
        if let Some(boxed) = self.sum_map_slot_box(value, val_repr) {
            self.map_write_boxed(self.rt.map_set_int, &[map_ptr.into(), int_key.into(), boxed.into()], Some(boxed), true);
            self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
            // The IR hands a nullable node's reference to the store; a plain sum node stays owned
            // by the caller.
            if val_repr.nullable_sumnode_sum_ty().is_some() {
                self.release_consumed_sum_operand(value, val_ty);
            }
            return;
        }
        if Self::is_slot_scalar(elem_ty, val_ty) {
            let coerced = if val_ty == elem_ty {
                value
            } else {
                self.compile_ir_coerce(value, val_ty, elem_ty)
            };
            let stack_tagged = self.build_tagged_val_alloca(&coerced, elem_ty);
            self.map_write(self.rt.map_set_int,
                &[map_ptr.into(), int_key.into(), stack_tagged.into()]);
            return;
        }
        if let Some(view) = self.record_slot_view(value, val_ty, elem_ty) {
            self.map_write(self.rt.map_set_int, &[map_ptr.into(), int_key.into(), view.into()]);
            return;
        }
        if self.map_store_wrapped(self.rt.map_set_int, map_ptr, int_key, value, val_ty) {
            return;
        }
        // A flat-nullable union (`Int64 | Null` as `{ i1, i64 }`) is not a `TaggedVal*`: materialise a
        // fresh owned box for the call and release it afterwards, like a concrete value.
        let flat_union = Self::is_union_type(val_ty) && value.is_struct_value();
        let val_is_fresh_box = !Self::is_union_type(val_ty) || flat_union;
        let val_tagged = if flat_union {
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            self.materialize_flat_union_if_needed(value, val_ty, llvm_fn)
        } else if val_is_fresh_box {
            self.box_for_slot(value, val_ty, elem_ty)
        } else { value };
        self.map_write_boxed(self.rt.map_set_int,
            &[map_ptr.into(), int_key.into(), val_tagged.into()], val_is_fresh_box.then_some(val_tagged), false);
        if val_is_fresh_box && val_tagged.is_pointer_value() {
            self.builder.call(self.rt.tagged_release, &[val_tagged.into()], "");
        }
    }

    /// Get-set fusion: emit `lin_map_upsert_slot_bytes` / `lin_map_upsert_slot` for the Index half of a fused pair.
    ///
    /// Called at Index-emit time when `dst ∈ func.getset_fuse`; the key is a byte-slice temp or a `LinString*`.
    /// Emits ONE probe that finds-or-inserts the slot and returns the old value as a `TaggedVal*`.
    /// Records the [`UpsertSlot`] in `upsert_slot_map` for the matching IndexSet. An Int-keyed
    /// `{ Int32: Int32 }` map, whose values may be 4 or 8 bytes wide, takes `lin_map_upsert_value_i32`.
    ///
    /// The returned value is what `cur = counts[key]` sees:
    ///   - `null` pointer (TAG_NULL sentinel) when the key was absent (new slot).
    ///   - Pointer to an entry-block TaggedVal alloca holding `{tag: value_tag, payload: old_payload}`
    ///     when the key already existed.
    ///
    /// Only safe when the container is a flat-scalar map (guaranteed by the IR pass). When the runtime
    /// declines the slot (null: MIXED layout, another value tag, a null container) the read is the
    /// ordinary get produced by `plain_get`, and `upsert_slot_map` holds the null slot so the
    /// matching IndexSet falls back to the ordinary set.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn emit_upsert_index(
        &mut self,
        map_v: BasicValueEnum<'ctx>,
        key: UpsertKey<'ctx>,
        obj_ty: &lin_check::types::Type,
        result_ty: &lin_check::types::Type,
        key_temp: lin_ir::Temp,
        upsert_slot_map: &mut std::collections::HashMap<lin_ir::Temp, UpsertSlot<'ctx>>,
        may_fault: bool,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i8_ty  = self.context.i8_type();
        let i64_ty = self.context.i64_type();

        // Resolve the map element type to determine the value_tag.
        let elem_ty: lin_check::types::Type = match obj_ty {
            lin_check::types::Type::Map { value: v, .. } => (**v).clone(),
            lin_check::types::Type::Union(ms) => ms.iter().find_map(|m| match m {
                lin_check::types::Type::Map { value: v, .. } => Some((**v).clone()),
                _ => None,
            }).unwrap_or(lin_check::types::Type::TypeVar(u32::MAX)),
            _ => lin_check::types::Type::TypeVar(u32::MAX),
        };
        let value_tag = Self::fixed_tag(&elem_ty).unwrap_or(lin_common::tags::TAG_NULL);

        // Unbox the map pointer if the container is union-typed.
        let map_ptr = if Self::is_union_type(obj_ty) {
            self.builder.call(self.rt.unbox_ptr, &[map_v.into()], "gs_unbox").try_as_basic_value().unwrap_basic()
        } else {
            map_v
        };

        let narrow_values = matches!(key, UpsertKey::Int(_)) && Self::is_int32_map(obj_ty);

        // Entry-block allocas for is_new (and the value width, `is_int32_map`) and the old TaggedVal.
        let is_new_alloca = self.entry_block_alloca(i8_ty.array_type(2), "gs_isnew");
        // The old_tv alloca holds a `{tag: i8, _pad: [0;7], payload: i64}` = 16 bytes.
        // We use two adjacent stores: tag@+0, payload@+8.
        let old_tv_alloca: inkwell::values::PointerValue<'ctx> = self.entry_block_alloca(
            self.context.struct_type(&[self.context.i8_type().array_type(8).into(), i64_ty.into()], false),
            "gs_old_tv");

        // A fault caught by a fault boundary would abandon the write and leave the zero entry of an absent
        // key behind, so a window that can fault takes no slot inside one.
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let guard = may_fault.then(|| {
            let probe_b = self.context.append_basic_block(llvm_fn, "gs_probe");
            let probed_b = self.context.append_basic_block(llvm_fn, "gs_probed");
            let catchable = self.builder.call(self.rt.fault_catchable, &[], "gs_catchable")
                .try_as_basic_value().unwrap_basic().into_int_value();
            let catchable = self.builder.int_compare(IntPredicate::NE, catchable, i8_ty.const_zero(), "gs_caught");
            let skip_b = self.builder.get_insert_block().unwrap();
            self.builder.conditional_branch(catchable, probed_b, probe_b);
            self.builder.position_at_end(probe_b);
            (skip_b, probed_b)
        });

        // Emit the single probe.
        let tag_v = i8_ty.const_int(value_tag as u64, false);
        let mut slot_ptr = match key {
            UpsertKey::Bytes(data_ptr, key_len, _) => self.builder.call(
                self.rt.map_upsert_slot_bytes,
                &[map_ptr.into(), data_ptr.into(), key_len.into(), tag_v.into(), is_new_alloca.into()],
                "gs_slot",
            ),
            UpsertKey::Str(key_ptr) => self.builder.call(
                self.rt.map_upsert_slot,
                &[map_ptr.into(), key_ptr.into(), tag_v.into(), is_new_alloca.into()],
                "gs_slot",
            ),
            UpsertKey::Int(key_i64) if narrow_values => self.builder.call(
                self.rt.map_upsert_value_i32,
                &[map_ptr.into(), key_i64.into(), is_new_alloca.into()],
                "gs_value",
            ),
            UpsertKey::Int(key_i64) => self.builder.call(
                self.rt.map_upsert_slot_int,
                &[map_ptr.into(), key_i64.into(), tag_v.into(), is_new_alloca.into()],
                "gs_slot",
            ),
        }.try_as_basic_value().unwrap_basic().into_pointer_value();
        if let Some((skip_b, probed_b)) = guard {
            let probe_b = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(probed_b);
            self.builder.position_at_end(probed_b);
            let phi = self.builder.phi(ptr_ty, "gs_guarded_slot");
            phi.add_incoming(&[(&ptr_ty.const_null(), skip_b), (&slot_ptr, probe_b)]);
            slot_ptr = phi.as_basic_value().into_pointer_value();
        }

        // Store keyed by key_temp: the IndexSet will look up by its own key temp.
        upsert_slot_map.insert(key_temp, UpsertSlot { ptr: slot_ptr, width_flag: narrow_values.then_some(is_new_alloca) });

        // The runtime declines a slot (null) for a map it cannot hold as bare payloads (MIXED layout,
        // another value tag, a null container). The read is then an ordinary get whose result is
        // copied into the same `is_new` / `old_tv` allocas the fast path fills, so `cur` is built
        // identically below; the write falls back to an ordinary set.
        let fast_b = self.context.append_basic_block(llvm_fn, "gs_fast");
        let slow_b = self.context.append_basic_block(llvm_fn, "gs_plain");
        let slow_has_b = self.context.append_basic_block(llvm_fn, "gs_plain_has");
        let slow_none_b = self.context.append_basic_block(llvm_fn, "gs_plain_none");
        let tail_b = self.context.append_basic_block(llvm_fn, "gs_tail");
        let tv_tag_p = unsafe {
            self.builder.gep(i8_ty, old_tv_alloca, &[i64_ty.const_zero()], "gs_tvtag_p")
        };
        let tv_pay_p = unsafe {
            self.builder.gep(i8_ty, old_tv_alloca, &[i64_ty.const_int(8, false)], "gs_tvpay_p")
        };

        let slot_i = self.builder.ptr_to_int(slot_ptr, i64_ty, "gs_slot_i");
        let slot_null = self.builder.int_compare(IntPredicate::EQ, slot_i, i64_ty.const_zero(), "gs_slot_null");
        self.builder.conditional_branch(slot_null, slow_b, fast_b);

        self.builder.position_at_end(slow_b);
        let got = match key {
            UpsertKey::Bytes(data_ptr, key_len, _) => self.emit_map_get_bytes(map_ptr, data_ptr, key_len, "gs_plain_get"),
            UpsertKey::Str(key_ptr) => self.emit_map_get(map_ptr, key_ptr, "gs_plain_get"),
            UpsertKey::Int(key_i64) => self.emit_map_get_int(map_ptr, key_i64, "gs_plain_get"),
        }.try_as_basic_value().unwrap_basic().into_pointer_value();
        // The runtime declines a slot for an empty key and for a new one that is not UTF-8.
        if let UpsertKey::Bytes(_, key_len, Some(check)) = key {
            self.check_slice_unless_found(check, got, key_len);
        }
        let got_i = self.builder.ptr_to_int(got, i64_ty, "gs_got_i");
        let got_null = self.builder.int_compare(IntPredicate::EQ, got_i, i64_ty.const_zero(), "gs_got_null");
        self.builder.conditional_branch(got_null, slow_none_b, slow_has_b);
        self.builder.position_at_end(slow_none_b);
        self.builder.store(is_new_alloca, i8_ty.const_int(1, false));
        self.builder.unconditional_branch(tail_b);
        self.builder.position_at_end(slow_has_b);
        self.builder.store(is_new_alloca, i8_ty.const_zero());
        let got_tag = self.builder.load(i8_ty, got, "gs_got_tag");
        self.builder.store(tv_tag_p, got_tag);
        let got_pay_p = unsafe { self.builder.gep(i8_ty, got, &[i64_ty.const_int(8, false)], "gs_got_pp") };
        let got_pay = self.builder.load(i64_ty, got_pay_p, "gs_got_pay");
        self.builder.store(tv_pay_p, got_pay);
        self.builder.unconditional_branch(tail_b);

        self.builder.position_at_end(fast_b);
        let old_payload = if narrow_values {
            let old = self.builder.load(self.context.i32_type(), slot_ptr, "gs_old_pl").into_int_value();
            self.builder.int_s_extend_or_bit_cast(old, i64_ty, "gs_old_plx")
        } else {
            let slot_val_p = unsafe {
                self.builder.gep(i8_ty, slot_ptr, &[i64_ty.const_int(8, false)], "gs_slot_vp")
            };
            self.builder.load(i64_ty, slot_val_p, "gs_old_pl").into_int_value()
        };
        self.builder.store(tv_tag_p, i8_ty.const_int(value_tag as u64, false));
        self.builder.store(tv_pay_p, old_payload);
        self.builder.unconditional_branch(tail_b);

        self.builder.position_at_end(tail_b);
        // `cur`: null ptr when the key was absent, else the old value in `old_tv_alloca`.
        let is_new_val = self.builder.load(i8_ty, is_new_alloca, "gs_isnewv").into_int_value();
        let is_new_bool = self.builder.int_compare(
            IntPredicate::NE, is_new_val, i8_ty.const_zero(), "gs_isnew_bool");
        let null_ptr_v: BasicValueEnum<'ctx> = ptr_ty.const_null().into();
        let old_tv_ptr: BasicValueEnum<'ctx> = old_tv_alloca.into();
        let cur_tv = self.builder.select(is_new_bool, null_ptr_v, old_tv_ptr, "gs_cur_tv");

        // Return the TaggedVal* (union result) or unbox to concrete type.
        if Self::is_union_type(result_ty) {
            cur_tv
        } else {
            self.unbox_tagged_val_to_type(cur_tv, result_ty)
        }
    }

    /// Get-set fusion: emit the write half of a fused pair at IndexSet time.
    ///
    /// Uses the slot obtained from the upsert at Index time to write `val_v` directly
    /// to the slot's value region, avoiding a second probe. Only valid for flat-scalar value
    /// types (no RC needed).
    pub(crate) fn emit_upsert_index_set(
        &mut self,
        slot: UpsertSlot<'ctx>,
        value: BasicValueEnum<'ctx>,
        obj_ty: &lin_check::types::Type,
        val_ty: &lin_check::types::Type,
        val_repr: &lin_ir::repr::Repr,
    ) {
        let i8_ty  = self.context.i8_type();
        let i64_ty = self.context.i64_type();

        // Resolve element type for coercion.
        let elem_ty: lin_check::types::Type = match obj_ty {
            lin_check::types::Type::Map { value: v, .. } => (**v).clone(),
            lin_check::types::Type::Union(ms) => ms.iter().find_map(|m| match m {
                lin_check::types::Type::Map { value: v, .. } => Some((**v).clone()),
                _ => None,
            }).unwrap_or(lin_check::types::Type::TypeVar(u32::MAX)),
            _ => lin_check::types::Type::TypeVar(u32::MAX),
        };

        let _ = val_repr;

        // Coerce value to elem_ty if needed (e.g. Int32 → Int64 widening).
        let coerced = if val_ty == &elem_ty {
            value
        } else {
            self.compile_ir_coerce(value, val_ty, &elem_ty)
        };

        // The scalar payload as the 8-byte word of a slot: sign/zero-extended, floats reinterpreted.
        let payload = self.scalar_to_slot_payload(coerced, &elem_ty);
        let Some(width_flag) = slot.width_flag else {
            let slot_val_p = unsafe {
                self.builder.gep(i8_ty, slot.ptr, &[i64_ty.const_int(8, false)], "gs_setval_p")
            };
            self.builder.store(slot_val_p, payload);
            return;
        };
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let narrow_b = self.context.append_basic_block(llvm_fn, "gs_set4");
        let wide_b = self.context.append_basic_block(llvm_fn, "gs_set8");
        let done_b = self.context.append_basic_block(llvm_fn, "gs_setw_done");
        let flag_p = unsafe { self.builder.gep(i8_ty, width_flag, &[i64_ty.const_int(1, false)], "gs_width_p") };
        let flag = self.builder.load(i8_ty, flag_p, "gs_width").into_int_value();
        let narrow = self.builder.int_compare(IntPredicate::NE, flag, i8_ty.const_zero(), "gs_is4");
        self.builder.conditional_branch(narrow, narrow_b, wide_b);
        self.builder.position_at_end(narrow_b);
        let low = self.builder.int_truncate_or_bit_cast(payload.into_int_value(), self.context.i32_type(), "gs_low");
        self.builder.store(slot.ptr, low);
        self.builder.unconditional_branch(done_b);
        self.builder.position_at_end(wide_b);
        self.builder.store(slot.ptr, payload);
        self.builder.unconditional_branch(done_b);
        self.builder.position_at_end(done_b);
    }

    /// Whether `obj_ty` is, or is a union holding, `{ Int32: Int32 }`.
    fn is_int32_map(obj_ty: &lin_check::types::Type) -> bool {
        use lin_check::types::Type;
        match obj_ty {
            Type::Map { key, value, .. } => **key == Type::Int32 && **value == Type::Int32,
            Type::Union(ms) => ms.iter().any(Self::is_int32_map),
            _ => false,
        }
    }

    /// Coerce a flat-scalar value to the i64 slot payload representation used by homogeneous maps.
    fn scalar_to_slot_payload(
        &mut self,
        val: BasicValueEnum<'ctx>,
        ty: &lin_check::types::Type,
    ) -> BasicValueEnum<'ctx> {
        let i64_ty = self.context.i64_type();
        match ty {
            lin_check::types::Type::Int8 | lin_check::types::Type::Int16 |
            lin_check::types::Type::Int32 | lin_check::types::Type::IntLit(_) => {
                // Sign-extend to i64 to match box_int32/box_int64 payload format.
                let iv = if val.is_int_value() { val.into_int_value() } else { return val; };
                self.builder.int_s_extend_or_bit_cast(iv, i64_ty, "gs_pay_i64").into()
            }
            lin_check::types::Type::UInt8 | lin_check::types::Type::UInt16 |
            lin_check::types::Type::UInt32 | lin_check::types::Type::UInt64 |
            lin_check::types::Type::Int64 => {
                let iv = if val.is_int_value() { val.into_int_value() } else { return val; };
                self.builder.int_z_extend_or_bit_cast(iv, i64_ty, "gs_pay_i64").into()
            }
            lin_check::types::Type::Float32 | lin_check::types::Type::Float64 => {
                // Float64: f64 bits; Float32: f32 bits (TAG_FLOAT32).
                let fv = if val.is_float_value() { val.into_float_value() } else { return val; };
                if ty == &lin_check::types::Type::Float32 {
                    // TAG_FLOAT32 slot payload: f32 bits zero-extended (matches type_tag).
                    let bits = self.builder.bit_cast(fv, self.context.i32_type(), "gs_pay_f32bits").into_int_value();
                    return self.builder.int_z_extend_or_bit_cast(bits, i64_ty, "gs_pay_f32").into();
                }
                self.builder.bit_cast(fv, i64_ty, "gs_pay_f64bits").into()
            }
            _ => val,
        }
    }

    /// `object[key] = value` for the IR path. Mirrors the AST `compile_index_set`:
    /// dispatch on the object's static type; for AnyVal/union objects, dispatch at
    /// runtime on the key's tag (int key ⇒ array set, string key ⇒ map set),
    /// unboxing the boxed container first. Stores go through the shared `emit_map_set`/
    /// `emit_array_set` helpers so the boxing/retain/release sequence is IDENTICAL to the
    /// `lin_map_set`/`lin_array_set` intrinsics; the matching IR-level ownership transfer
    /// is emitted in `IndexSet` lowering (`lin-ir`).
    pub(crate) fn compile_ir_index_set(&mut self, obj: BasicValueEnum<'ctx>, key: BasicValueEnum<'ctx>, value: BasicValueEnum<'ctx>, obj_ty: &Type, key_ty: &Type, val_ty: &Type, val_repr: &lin_ir::repr::Repr, nonneg: bool, proven_inbounds: bool) {
        // (#130) A RAW nullable sealed record (`{…} | Null`, repr Packed(NullableRecord)) stored into a
        // boxed container slot (`AnyVal[]`, `{ K: AnyVal }`, open object). The set paths below treat a
        // union-typed value as an already-boxed `TaggedVal*`, so the bare struct pointer would be
        // stored with its refcount word as the tag. Box it first (null -> TAG_NULL, else TAG_RECORD
        // retaining the struct) and re-dispatch as a boxed value. Ownership: the IR's container-insert
        // `Retain`/`Transfer` for this (concrete-rc) type put an extra +1 on the struct; consume it with
        // a release (the box now carries the slot's struct reference). A static array MOVES the box into
        // its slot (`lin_array_set` raw copy); map/object sets retain it, so release our box after.
        // Applies to EVERY boxed slot, including a typed `(T | Null)[]` / `{ K: T | Null }` one: those
        // containers store `TaggedVal`s too (a read projects the box back to the raw struct), so a
        // raw pointer stored verbatim would be read as a box (#192).
        fn dyn_slot(t: &Type) -> bool {
            matches!(t, Type::TypeVar(_)) || matches!(t, Type::Union(_))
        }
        // Is the CONTAINER one whose slots are dynamic (boxed)? A union container is dynamic only
        // when one of its non-Null variants is (a typed `(Z | Null)[] | Null` map read is NOT).
        fn dyn_container(t: &Type) -> bool {
            match t {
                Type::Array(e) => dyn_slot(e),
                // A tuple's positional types say nothing about its slots: box the value.
                Type::FixedArray(_) => true,
                // Mirrors `index_set_dynamic_container` (lin-ir): a map slot is always a boxed `TaggedVal`.
                Type::Map { value: e, .. } => dyn_slot(e) || Type::sealed_fields(e).is_some(),
                // A record with no packed layout is a map.
                Type::Object { .. } if Type::sealed_fields(t).is_none() => true,
                Type::TypeVar(_) => true,
                Type::Union(vs) => vs.iter().filter(|v| !matches!(v, Type::Null)).any(dyn_container),
                _ => false,
            }
        }
        let dyn_dest = dyn_container(obj_ty);
        // A raw `*SumNode` stored into an array of the same sum: store the node itself in a keep-packed
        // `TAG_SUMNODE` slot (O(1), no materialised map, no box). The IR consumes the node's reference, which
        // `lin_array_set_sumnode_owned` moves into the slot.
        if let (Type::Array(inner), true, true) = (obj_ty, value.is_pointer_value(), val_repr.sumnode_sum_ty().is_some()) {
            if Self::is_sum_type(inner) && Type::same_sum_tags(inner, val_ty) {
                let idx = self.array_index_to_i64(key, key_ty);
                self.emit_array_write_bounds_check(obj, idx);
                let ptr_ty = self.context.ptr_type(AddressSpace::default());
                let i64_ty = self.context.i64_type();
                let owned_set = self.get_or_declare_fn("lin_array_set_sumnode_owned",
                    self.context.void_type().fn_type(&[ptr_ty.into(), i64_ty.into(), ptr_ty.into()], false));
                self.builder.call(owned_set, &[obj.into(), idx.into(), value.into()], "");
                return;
            }
        }
        // A `T | Null`-typed value whose repr is BOXED (a union-object index result, ...) is already
        // a `TaggedVal*`: the IR took no container-insert reference for a dynamic slot, so CLONE it
        // (fresh +1 box, retaining the inner) instead of re-boxing it as a raw struct (#3 review).
        let boxed_nr_value = matches!(val_repr, lin_ir::repr::Repr::Boxed(_))
            && value.is_pointer_value()
            && Self::nr_like_fields(val_ty).is_some()
            && dyn_dest;
        if ((val_repr.nullable_record_fields().is_some() || matches!(val_repr, lin_ir::repr::Repr::Packed(_)))
            && value.is_pointer_value()
            && Self::nr_like_fields(val_ty).is_some()
            && dyn_dest)
            || boxed_nr_value
        {
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            let boxed = if boxed_nr_value {
                let clone_fn = self.get_or_declare_fn("lin_tagged_clone", self.context.ptr_type(AddressSpace::default()).fn_type(&[self.context.ptr_type(AddressSpace::default()).into()], false));
                self.builder.call(clone_fn, &[value.into()], "nr_iset_clone").try_as_basic_value().unwrap_basic()
            } else {
                self.box_nullable_record(value.into_pointer_value(), llvm_fn)
            };
            let ptr_ty = self.context.ptr_type(AddressSpace::default());
            let i64_ty = self.context.i64_type();
            let owned_set = self.get_or_declare_fn("lin_array_set_owned",
                self.context.void_type().fn_type(&[ptr_ty.into(), i64_ty.into(), ptr_ty.into()], false));
            // Array destinations (static array / tuple, or a union/AnyVal container indexed by a
            // CONCRETE int that is not an int-keyed map) go through `lin_array_set_owned`, which
            // consumes the box: the RUNTIME decides move (tagged slot) vs copy+release (flat, sealed,
            // out of range). Everything else (map / object / runtime-typed key) retains the box, so
            // release ours after.
            let has_int_map = |vs: &[Type]| vs.iter().any(|v| matches!(v, Type::Map { key: k, .. } if k.is_integer()));
            let array_dest = match obj_ty {
                Type::Array(_) | Type::FixedArray(_) => true,
                Type::Union(vs) => key.is_int_value() && !has_int_map(vs),
                Type::TypeVar(_) => key.is_int_value(),
                _ => false,
            };
            if key.is_int_value() && Self::holds_anything(obj_ty) {
                let idx = self.array_index_to_i64(key, key_ty);
                self.emit_dynamic_int_set(obj, idx, boxed, &Type::TypeVar(u32::MAX));
                self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
            } else if array_dest {
                let container = if matches!(obj_ty, Type::Array(_) | Type::FixedArray(_)) {
                    obj
                } else if obj.is_pointer_value() {
                    self.builder.call(self.rt.unbox_ptr, &[obj.into()], "iset_unbox").try_as_basic_value().unwrap_basic()
                } else {
                    obj
                };
                let idx = self.array_index_to_i64(key, key_ty);
                self.emit_array_write_bounds_check(container, idx);
                self.builder.call(owned_set, &[container.into(), idx.into(), boxed.into()], "");
            } else {
                self.compile_ir_index_set(obj, key, boxed, obj_ty, key_ty, &Type::TypeVar(u32::MAX), &lin_ir::repr::Repr::boxed_opaque(), nonneg, proven_inbounds);
                self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
            }
            // (The IR takes no container-insert reference for this case — see
            // `index_set_dynamic_container` in lowering — so the box accounts for the slot.)
            return;
        }
        // Resolve an object key to a raw `LinString*`. A string key that is a callback param
        // arrives boxed (a `TaggedVal*`); unbox it, or `lin_map_set` reads the box as a
        // LinString and corrupts the key.
        let resolve_obj_key = |this: &mut Self, k: BasicValueEnum<'ctx>| -> BasicValueEnum<'ctx> {
            if Self::is_union_type(key_ty) && k.is_pointer_value() {
                this.builder.call(this.rt.unbox_ptr, &[k.into()], "iset_key_unbox").try_as_basic_value().unwrap_basic()
            } else {
                k
            }
        };
        match obj_ty {
            // Stage 6b Phase 2: concrete open objects are LinMap* — use map_set. Named types
            // and sealed records come through here too but are handled below; unsealed Object
            // is the only case reaching this with a raw LinMap*.
            Type::Object { sealed: false, .. } => {
                if obj.is_pointer_value() && key.is_pointer_value() {
                    let key_str = resolve_obj_key(self, key);
                    // Use emit_map_set with a boxed-opaque repr; the concrete open object holds
                    // any-typed tagged values like an AnyVal map.
                    self.emit_map_set(obj, key_str, value, val_ty, &Type::TypeVar(u32::MAX), &lin_ir::repr::Repr::boxed_opaque());
                }
            }
            // Cluster D: sealed Object / Named dynamic-key write — route through lin_map_set.
            // Sealed records with a dynamic (non-literal) key are a rare fallthrough path;
            // the lowerer redirects all compile-time-literal keys to FieldSet before this.
            // All dynamic objects are TAG_MAP (LinMap*); route dynamic-key writes through lin_map_set.
            Type::Object { .. } | Type::Named(_) => {
                if obj.is_pointer_value() && key.is_pointer_value() && Self::sealed_scalar_fields(obj_ty).is_some() {
                    // A PACKED record written through a runtime key: store by name.
                    let key_str = resolve_obj_key(self, key);
                    self.emit_record_set_by_name(obj, key_str, value, val_ty, val_repr);
                } else if obj.is_pointer_value() && key.is_pointer_value() {
                    let key_str = resolve_obj_key(self, key);
                    self.emit_map_set(obj, key_str, value, val_ty, &Type::TypeVar(u32::MAX), &lin_ir::repr::Repr::boxed_opaque());
                }
            }
            // Typed index-signature map `{ K: V }` (ADR-026 + numeric-key): O(1) hashed insert/overwrite.
            // Pass the map's value type `V` so a flat-scalar `V` is stored UNBOXED (inline in the
            // slot's TaggedVal, no heap box) and a narrower source value is widened to `V`.
            Type::Map { key: map_key_ty, value: elem, .. } => {
                // GENERIC-keyed map in a type-erased generic body (ADR-026): dispatch on the boxed
                // key's runtime tag (the set twin of the `lin_map_get_tagged_key_into` read).
                if matches!(map_key_ty.as_ref(), Type::TypeVar(_))
                    && !key_ty.is_string_ish()
                    && obj.is_pointer_value()
                    && key.is_pointer_value()
                {
                    let ptr_ty = self.context.ptr_type(AddressSpace::default());
                    let val_is_fresh_box = !Self::is_union_type(val_ty);
                    let val_tagged = if val_is_fresh_box { self.box_value(value, val_ty) } else { value };
                    let f = self.get_or_declare_fn("lin_map_set_tagged_key",
                        self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into(), ptr_ty.into()], false));
                    self.map_write_boxed(f, &[obj.into(), key.into(), val_tagged.into()], val_is_fresh_box.then_some(val_tagged), false);
                    if val_is_fresh_box && val_tagged.is_pointer_value() {
                        self.builder.call(self.rt.tagged_release, &[val_tagged.into()], "");
                    }
                } else if map_key_ty.is_int_map_key() {
                    // Int-keyed map: widen key to i64 (zero-extend unsigned) and call lin_map_set_int.
                    let i64_key = self.int_map_key_to_i64(key, key_ty);
                    self.emit_map_set_int(obj, i64_key.into(), value, val_ty, elem, val_repr);
                } else if obj.is_pointer_value() && key.is_pointer_value() {
                    let key_str = resolve_obj_key(self, key);
                    self.emit_map_set(obj, key_str, value, val_ty, elem, val_repr);
                }
            }
            Type::Array(elem) => {
                let idx = self.array_index_to_i64(key, key_ty);
                // Sealed-record array element (Stage 3): copy the element struct's payload into the
                // slot (`lin_sealed_array_set` releases the old element's heap fields and retains the
                // new ones; a scalar-only record is a straight overwrite). `value` is a sealed
                // struct ptr; it stays owned by its caller (released at scope exit).
                if let Some(elem_fields) = Self::sealed_array_elem(obj_ty) {
                    let elem_fields = elem_fields.clone();
                    self.emit_array_write_bounds_check(obj, idx);
                    let ptr_ty = self.context.ptr_type(AddressSpace::default());
                    let i64_ty = self.context.i64_type();
                    // Stage 1 pointer-backed array (0xFD): use `lin_sealed_ptr_array_set` which retains
                    // the new struct pointer and releases the old one. The RHS value must be a sealed
                    // struct pointer; project it if it isn't yet (e.g. a structural `{...}` literal in
                    // a callee context is an unsealed LinObject — project to a fresh sealed struct first).
                    let _ = val_ty;
                    // PART C (single-owner): the projection decision is read from the pass-computed
                    // representation of the RHS temp (`val_repr`), NOT a Type comparison. A verbatim
                    // pointer store is sound iff the RHS is ALREADY a packed sealed struct of the
                    // element's exact layout; anything else (boxed LinObject / unsealed `{...}`) is
                    // projected into a fresh sealed struct first. This replaces
                    // `sealed_repr_differs(val_ty, elem_ty)` with the dataflow fact.
                    let needs_proj = val_repr.packed_struct_fields() != Some(&elem_fields);
                    let (sealed_val, owned_here) = if needs_proj {
                        (self.sealed_project_from(value, val_ty, &elem_fields), true)
                    } else {
                        (value, false)
                    };
                    // The slot takes its own reference; the caller's is not consumed.
                    self.sealed_ptr_array_set(obj, idx, sealed_val, &elem_fields);
                    if owned_here {
                        // We own the projected struct — release our ref (the set already retained its own).
                        self.emit_sealed_release(sealed_val, &elem_fields);
                    }
                }
                // Flat scalar element AND the value already has the matching scalar type ⇒ inline a
                // bounds-checked raw store (no box + cross-staticlib `lin_array_set` round-trip).
                // A differing scalar width/kind would need the runtime's value conversion, so fall
                // back. A FixedArray is always stored tagged (heterogeneous slots) — handled below.
                else if Self::is_flat_scalar(elem) && elem.as_ref() == val_ty {
                    self.flat_array_set(obj, idx, value, val_ty, proven_inbounds);
                } else if matches!(elem.as_ref(), Type::Bool) && matches!(val_ty, Type::Bool) {
                    self.bool_array_set(obj, idx, value);
                } else {
                    self.tagged_array_set(obj, idx, value, val_ty);
                }
            }
            Type::FixedArray(_) => {
                let idx = self.array_index_to_i64(key, key_ty);
                // Written through a looser tuple type, the value may not fit a packed buffer.
                if !val_ty.is_integer() {
                    self.check_tuple_store(obj, idx, value, val_ty);
                }
                self.emit_array_set(obj, idx, value, val_ty);
            }
            Type::TypeVar(_) | Type::Union(_) => {
                if !obj.is_pointer_value() { return; }
                // Unbox the boxed container, then dispatch on the key's runtime kind. A boxed
                // string key (TaggedVal*) and a boxed int key are both pointers, so dispatch
                // on the unboxed key's tag rather than the LLVM kind when the key is union.
                let container = self.builder.call(self.rt.unbox_ptr, &[obj.into()], "iset_unbox").try_as_basic_value().unwrap_basic();
                if Self::is_union_type(key_ty) && key.is_pointer_value() {
                    // Runtime-typed key: tag-dispatch int (array) vs string (object). The op is
                    // not statically known, so the IR uses a uniform RETAIN contract for a union
                    // value (`op_consumes_union = false`): object-set retains naturally, and the
                    // array branch below adds a `lin_tagged_retain` to match — so both branches
                    // leave the source box owned by its current owner. (A concrete value is
                    // boxed/retained identically by both helpers.)
                    let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                    let i8t = self.context.i8_type();
                    let k_tag = self.builder.call(self.rt.get_tag, &[key.into()], "iset_ktag").try_as_basic_value().unwrap_basic().into_int_value();
                    let is_i32 = self.builder.int_compare(IntPredicate::EQ, k_tag, i8t.const_int(TAG_INT32 as u64, false), "iset_k_i32");
                    let is_i64 = self.builder.int_compare(IntPredicate::EQ, k_tag, i8t.const_int(TAG_INT64 as u64, false), "iset_k_i64");
                    let mut is_int = self.builder.or(is_i32, is_i64, "iset_k_int");
                    if Self::holds_anything(obj_ty) {
                        let is_u64 = self.builder.int_compare(IntPredicate::EQ, k_tag, i8t.const_int(TAG_UINT64 as u64, false), "iset_k_u64");
                        is_int = self.builder.or(is_int, is_u64, "iset_k_anyint");
                    }
                    let int_b = self.context.append_basic_block(llvm_fn, "iset_intk");
                    let str_b = self.context.append_basic_block(llvm_fn, "iset_strk");
                    let mrg = self.context.append_basic_block(llvm_fn, "iset_kmrg");
                    self.builder.conditional_branch(is_int, int_b, str_b);
                    self.builder.position_at_end(int_b);
                    // Array branch: hand the runtime a FRESH owned box (`lin_array_set_owned`) so it
                    // decides move (tagged slot) vs copy+release (flat / sealed / out of range) — the
                    // static type cannot say which (#146/#149). The box carries its own reference
                    // (clone of a union value, or the +1 the IR took for a concrete heap value), so
                    // the IR's uniform `op_consumes_union = false` holds on both branches.
                    let idx = self.array_index_to_i64(key, key_ty);
                    let int_map_elem = match obj_ty {
                        Type::Union(vs) => vs.iter().find_map(|v| match v {
                            Type::Map { key: k, value: e, .. } if k.is_integer() => Some(e.as_ref().clone()),
                            _ => None,
                        }),
                        _ => None,
                    };
                    let could_be_array = matches!(obj_ty, Type::Union(vs)
                        if vs.iter().any(|v| matches!(v, Type::Array(_) | Type::FixedArray(_)) || v.is_any_val()));
                    if let (Some(elem_ty), true) = (int_map_elem, could_be_array) {
                        // An array or an int-keyed map at runtime: dispatch on the receiver's tag.
                        let tag = self.builder.call(self.rt.get_tag, &[obj.into()], "iset_rtag").try_as_basic_value().unwrap_basic().into_int_value();
                        let is_arr = self.builder.int_compare(IntPredicate::EQ, tag, i8t.const_int(TAG_ARRAY as u64, false), "iset_is_arr");
                        let arr_b = self.context.append_basic_block(llvm_fn, "iset_ukey_arr");
                        let imap_b = self.context.append_basic_block(llvm_fn, "iset_ukey_map");
                        self.builder.conditional_branch(is_arr, arr_b, imap_b);
                        self.builder.position_at_end(arr_b);
                        self.emit_array_set_owned_box(container, idx, value, val_ty);
                        self.builder.unconditional_branch(mrg);
                        self.builder.position_at_end(imap_b);
                        self.emit_map_set_int(container, idx.into(), value, val_ty, &elem_ty, val_repr);
                        self.builder.unconditional_branch(mrg);
                    } else if Self::holds_anything(obj_ty) {
                        self.emit_dynamic_int_set(obj, idx, value, val_ty);
                        self.builder.unconditional_branch(mrg);
                    } else {
                        self.emit_array_set_owned_box(container, idx, value, val_ty);
                        self.builder.unconditional_branch(mrg);
                    }
                    self.builder.position_at_end(str_b);
                    if Self::holds_anything(obj_ty) {
                        // Only a String may be read as one.
                        let is_str = self.builder.int_compare(IntPredicate::EQ, k_tag, i8t.const_int(TAG_STR as u64, false), "iset_k_str");
                        let ok_b = self.context.append_basic_block(llvm_fn, "iset_k_isstr");
                        let bad_b = self.context.append_basic_block(llvm_fn, "iset_k_bad");
                        self.builder.conditional_branch(is_str, ok_b, bad_b);
                        self.builder.position_at_end(bad_b);
                        let ptr_ty = self.context.ptr_type(AddressSpace::default());
                        let bad_fn = self.get_or_declare_fn("lin_union_set_bad_key",
                            self.context.void_type().fn_type(&[ptr_ty.into()], false));
                        self.builder.call(bad_fn, &[key.into()], "");
                        self.builder.unconditional_branch(mrg);
                        self.builder.position_at_end(ok_b);
                    }
                    let key_str = self.builder.call(self.rt.unbox_ptr, &[key.into()], "iset_key_unbox").try_as_basic_value().unwrap_basic();
                    self.emit_obj_or_map_set(obj, container, key_str, value, val_ty, val_repr, obj_ty);
                    self.builder.unconditional_branch(mrg);
                    self.builder.position_at_end(mrg);
                } else if key.is_pointer_value() {
                    // Statically a string (object) key.
                    self.emit_obj_or_map_set(obj, container, key, value, val_ty, val_repr, obj_ty);
                } else if key.is_int_value() {
                    // A concrete integer key on a union-typed container: check whether the union
                    // contains an int-keyed Map variant. If so, route through `emit_map_set_int`
                    // (not `emit_array_set`) — the container is a `LinMap` allocated with
                    // `key_kind=1`, not a `LinArray`. Without this guard, `o["B"][1] = 99` where
                    // `o: { String: { UInt8: Int32 } }` would call `lin_array_set` on the inner
                    // LinMap and corrupt or silently no-op the write.
                    let has_int_map = match obj_ty {
                        Type::Union(vs) => vs.iter().any(|v| matches!(v, Type::Map { key: k, .. } if k.is_integer())),
                        Type::Map { key: k, .. } => k.is_integer(),
                        _ => false,
                    };
                    if has_int_map {
                        let i64_key = self.int_map_key_to_i64(key, key_ty);
                        let elem_ty = match obj_ty {
                            Type::Union(vs) => vs.iter().find_map(|v| match v {
                                Type::Map { key: k, value: e, .. } if k.is_integer() => Some(e.as_ref().clone()),
                                _ => None,
                            }).unwrap_or(Type::TypeVar(u32::MAX)),
                            Type::Map { value: e, .. } => (**e).clone(),
                            _ => Type::TypeVar(u32::MAX),
                        };
                        // A union that ALSO has an array member holds an array or a map at runtime: dispatch
                        // on the receiver's tag, as the read (`emit_union_get_int`) does, instead of
                        // writing an array as if it were a `LinMap`.
                        let could_be_array = matches!(obj_ty, Type::Union(vs)
                            if vs.iter().any(|v| matches!(v, Type::Array(_) | Type::FixedArray(_)) || v.is_any_val()));
                        if could_be_array {
                            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                            let i8t = self.context.i8_type();
                            let tag = self.builder.call(self.rt.get_tag, &[obj.into()], "iset_rtag").try_as_basic_value().unwrap_basic().into_int_value();
                            let is_arr = self.builder.int_compare(IntPredicate::EQ, tag, i8t.const_int(TAG_ARRAY as u64, false), "iset_is_arr");
                            let arr_b = self.context.append_basic_block(llvm_fn, "iset_union_arr");
                            let map_b = self.context.append_basic_block(llvm_fn, "iset_union_map");
                            let mrg = self.context.append_basic_block(llvm_fn, "iset_union_mrg");
                            self.builder.conditional_branch(is_arr, arr_b, map_b);
                            self.builder.position_at_end(arr_b);
                            let idx = self.array_index_to_i64(key, key_ty);
                            self.emit_array_set_owned_box(container, idx, value, val_ty);
                            self.builder.unconditional_branch(mrg);
                            self.builder.position_at_end(map_b);
                            self.emit_map_set_int(container, i64_key.into(), value, val_ty, &elem_ty, val_repr);
                            self.builder.unconditional_branch(mrg);
                            self.builder.position_at_end(mrg);
                        } else {
                            self.emit_map_set_int(container, i64_key.into(), value, val_ty, &elem_ty, val_repr);
                        }
                    } else if Self::holds_anything(obj_ty) {
                        let idx = self.array_index_to_i64(key, key_ty);
                        self.emit_dynamic_int_set(obj, idx, value, val_ty);
                    } else {
                        // Concrete int key on a dynamic (AnyVal / union) container: the destination may
                        // be tagged, flat, sealed or out of range, so let the runtime decide ownership.
                        let idx = self.array_index_to_i64(key, key_ty);
                        self.emit_array_set_owned_box(container, idx, value, val_ty);
                    }
                }
            }
            _ => {}
        }
    }

    /// Store `value` into the raw `LinArray*` `arr` through `lin_array_set_owned`, which CONSUMES a
    /// fresh +1 box. The box is built so the reference it carries is the one the slot would own:
    /// - union value: `lin_tagged_clone` (a new shell, retaining the inner) — the source box stays
    ///   with its owner, so the IR takes no container-insert reference for it;
    /// - sealed-record value: materialised to a fresh map (the source struct stays owned);
    /// - other concrete value: boxed, MOVING the +1 `rc_insert` hands over at the store.
    pub(crate) fn emit_array_set_owned_box(&mut self, arr: BasicValueEnum<'ctx>, idx: inkwell::values::IntValue<'ctx>, value: BasicValueEnum<'ctx>, val_ty: &Type) {
        self.emit_array_write_bounds_check(arr, idx);
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let boxed = self.owned_slot_box(value, val_ty);
        let owned_set = self.get_or_declare_fn("lin_array_set_owned",
            self.context.void_type().fn_type(&[ptr_ty.into(), i64_ty.into(), ptr_ty.into()], false));
        self.builder.call(owned_set, &[arr.into(), idx.into(), boxed.into()], "");
    }

    /// Whether a value of `ty` may be any kind of value at run time.
    fn holds_anything(ty: &Type) -> bool {
        match ty {
            Type::TypeVar(_) => true,
            Type::Union(vs) => vs.iter().any(|v| matches!(v, Type::TypeVar(_))),
            _ => false,
        }
    }

    /// `obj[idx] = value` where only the run-time tag says what `obj` is.
    fn emit_dynamic_int_set(&mut self, obj: BasicValueEnum<'ctx>, idx: inkwell::values::IntValue<'ctx>, value: BasicValueEnum<'ctx>, val_ty: &Type) {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8t = self.context.i8_type();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let tag = self.builder.call(self.rt.get_tag, &[obj.into()], "dset_tag").try_as_basic_value().unwrap_basic().into_int_value();
        let is_arr = self.builder.int_compare(IntPredicate::EQ, tag, i8t.const_int(TAG_ARRAY as u64, false), "dset_is_arr");
        let arr_b = self.context.append_basic_block(llvm_fn, "dset_arr");
        let other_b = self.context.append_basic_block(llvm_fn, "dset_other");
        let mrg = self.context.append_basic_block(llvm_fn, "dset_mrg");
        self.builder.conditional_branch(is_arr, arr_b, other_b);
        self.builder.position_at_end(arr_b);
        let container = self.builder.call(self.rt.unbox_ptr, &[obj.into()], "dset_unbox").try_as_basic_value().unwrap_basic();
        self.emit_array_set_owned_box(container, idx, value, val_ty);
        self.builder.unconditional_branch(mrg);
        self.builder.position_at_end(other_b);
        let boxed = self.owned_slot_box(value, val_ty);
        let set_fn = self.get_or_declare_fn("lin_union_set_int", self.context.void_type().fn_type(
            &[ptr_ty.into(), self.context.i64_type().into(), ptr_ty.into()], false));
        self.builder.call(set_fn, &[obj.into(), idx.into(), boxed.into()], "");
        self.builder.unconditional_branch(mrg);
        self.builder.position_at_end(mrg);
    }

    /// A fresh `+1` box of `value` for a runtime store that consumes it (see
    /// [`Self::emit_array_set_owned_box`]).
    fn owned_slot_box(&mut self, value: BasicValueEnum<'ctx>, val_ty: &Type) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let boxed: BasicValueEnum<'ctx> = if Self::is_union_type(val_ty) {
            let clone_fn = self.get_or_declare_fn("lin_tagged_clone", ptr_ty.fn_type(&[ptr_ty.into()], false));
            if value.is_pointer_value() {
                self.builder.call(clone_fn, &[value.into()], "iset_owned_clone").try_as_basic_value().unwrap_basic()
            } else if value.is_struct_value() {
                // Flat-nullable union (`{ i1, i64 }`): materialise a FRESH owned box (scalars carry no
                // inner reference, so there is nothing to clone or retain).
                let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                self.materialize_flat_union_if_needed(value, val_ty, llvm_fn)
            } else {
                value
            }
        } else if let Some(fields) = Self::sealed_fields(val_ty).cloned() {
            let obj = self.sealed_materialize_to_map(value, &fields);
            self.box_map_of(obj)
        } else {
            self.box_value(value, val_ty)
        };
        boxed
    }

    /// Fault if `value` cannot be stored in `arr` when it is a packed scalar buffer.
    fn check_tuple_store(&mut self, arr: BasicValueEnum<'ctx>, idx: inkwell::values::IntValue<'ctx>, value: BasicValueEnum<'ctx>, val_ty: &Type) {
        let tag = if !Self::is_union_type(val_ty) {
            self.context.i8_type().const_int(Self::type_tag(val_ty) as u64, false)
        } else if value.is_struct_value() {
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            let boxed = self.materialize_flat_union_if_needed(value, val_ty, llvm_fn);
            let tag = self.builder.call(self.rt.get_tag, &[boxed.into()], "tset_tag").try_as_basic_value().unwrap_basic().into_int_value();
            self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
            tag
        } else {
            self.builder.call(self.rt.get_tag, &[value.into()], "tset_tag").try_as_basic_value().unwrap_basic().into_int_value()
        };
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let check = self.get_or_declare_fn("lin_array_check_store", self.context.void_type().fn_type(
            &[ptr_ty.into(), self.context.i64_type().into(), self.context.i8_type().into()], false));
        self.builder.call(check, &[arr.into(), idx.into(), tag.into()], "");
    }

    /// The record layouts under which `obj[key]`, with `obj` of the union type `obj_ty`, can be loaded
    /// from its slot: every record member declares `key` at `result_ty` in a slot holding it as is.
    /// `None` leaves the read to the lookup by name.
    pub(crate) fn union_field_layouts(&mut self, obj_ty: &Type, key: &str, result_ty: &Type) -> Option<Vec<FieldLayout<'ctx>>> {
        /// Past this many layouts the compares cost more code than they save.
        const MOST: usize = 8;
        fn records(ty: &Type, depth: usize, out: &mut Vec<Type>) -> bool {
            match ty {
                _ if depth > 16 => false,
                Type::Union(members) => members.iter().all(|m| records(m, depth + 1, out)),
                Type::Named(name) => Type::alias_body(name).is_some_and(|body| records(&body, depth + 1, out)),
                Type::Object { .. } => {
                    out.push(ty.clone());
                    true
                }
                _ => true,
            }
        }
        let plain = result_ty.is_numeric()
            || matches!(result_ty, Type::Bool | Type::Str | Type::Array(_) | Type::Map { .. })
            || Self::sealed_fields(result_ty).is_some();
        let mut members = Vec::new();
        if !plain || !Self::is_union_type(obj_ty) || Self::is_sum_type(obj_ty) || !records(obj_ty, 0, &mut members) {
            return None;
        }
        if members.is_empty() || members.len() > MOST {
            return None;
        }
        let mut layouts: Vec<FieldLayout<'ctx>> = Vec::new();
        for member in &members {
            let fields = Self::sealed_fields(member)?.clone();
            if fields.get(key) != Some(result_ty) || Self::field_slot(result_ty).is_tagged() {
                return None;
            }
            let desc = self.sealed_named_descriptor(&fields);
            if layouts.iter().all(|(d, _)| *d != desc) {
                layouts.push((desc, fields));
            }
        }
        Some(layouts)
    }

    /// `obj[key]` for a union `obj` whose record is laid out as one of `layouts`, loaded from its slot
    /// and owned as the lookup by name would hand it back; `other` reads any other value.
    pub(crate) fn union_field_read(
        &mut self,
        obj: inkwell::values::PointerValue<'ctx>,
        key: &str,
        result_ty: &Type,
        layouts: &[FieldLayout<'ctx>],
        other: impl FnOnce(&mut Self) -> BasicValueEnum<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let done = self.context.append_basic_block(llvm_fn, "ufield_done");
        let descs: Vec<_> = layouts.iter().map(|(desc, _)| *desc).collect();
        let (by_name, record, hits) = self.emit_layout_switch(obj, &descs);
        let mut read = Vec::new();
        for ((_, fields), hit) in layouts.iter().zip(hits) {
            self.builder.position_at_end(hit);
            let value = self.sealed_field_get(record.into(), key, fields, result_ty);
            if Self::result_is_heap_pointer(result_ty) {
                self.emit_rc_retain_inline(value.into_pointer_value());
            }
            read.push((value, self.builder.get_insert_block().unwrap()));
            self.builder.unconditional_branch(done);
        }
        self.builder.position_at_end(by_name);
        let value = other(self);
        read.push((value, self.builder.get_insert_block().unwrap()));
        self.builder.unconditional_branch(done);
        self.builder.position_at_end(done);
        let phi = self.builder.phi(value.get_type(), "ufield");
        for (value, from) in &read {
            phi.add_incoming(&[(value, *from)]);
        }
        phi.as_basic_value()
    }

    /// `value[key]` on an `AnyVal`, into an entry-block slot holding the field's tag and payload: with
    /// a reference of its own, or a view of the container when `borrow_read` (a value the read had to
    /// build is then marked [`lin_common::tags::OWNED_WORD`]).
    fn any_key_into_stack(&mut self, obj: BasicValueEnum<'ctx>, container: BasicValueEnum<'ctx>, key_str: BasicValueEnum<'ctx>) -> inkwell::values::PointerValue<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let words_ty = self.context.struct_type(&[i64_ty.into(), i64_ty.into()], false);
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let borrow = self.borrow_read;
        let slot = self.entry_alloca(i64_ty.array_type(2), "any_tv");
        let store = |cg: &mut Self, at: u64, word: BasicValueEnum<'ctx>| {
            let to = unsafe { cg.builder.gep(i64_ty, slot, &[i64_ty.const_int(at, false)], "any_word_p") };
            cg.builder.store(to, word);
        };
        let done = self.context.append_basic_block(llvm_fn, "any_key_done");
        let map_b = self.context.append_basic_block(llvm_fn, "any_key_map");
        let other = self.context.append_basic_block(llvm_fn, "any_key_other");
        let rec_b = self.context.append_basic_block(llvm_fn, "any_key_rec");
        let none = self.context.append_basic_block(llvm_fn, "any_key_none");
        let tag = self.builder.call(self.rt.get_tag, &[obj.into()], "any_key_tag").try_as_basic_value().unwrap_basic().into_int_value();
        let is = |cg: &mut Self, t: u8| cg.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(t as u64, false), "any_key_is");
        let is_map = is(self, TAG_MAP);
        self.builder.conditional_branch(is_map, map_b, other);

        self.builder.position_at_end(map_b);
        let found = self.inline_map_get_str(container, key_str, "any_mget");
        if borrow {
            let missing = self.builder.build_is_null(found.into_pointer_value(), "any_missing").unwrap();
            let load_b = self.context.append_basic_block(llvm_fn, "any_key_load");
            self.builder.conditional_branch(missing, none, load_b);
            self.builder.position_at_end(load_b);
            let p = found.into_pointer_value();
            // The box's padding is not part of its tag.
            let tag_byte = self.builder.load(i8_ty, p, "any_tag_b").into_int_value();
            let word = self.builder.int_z_extend_or_bit_cast(tag_byte, i64_ty, "any_tag_w");
            let payload_p = unsafe { self.builder.gep(i64_ty, p, &[i64_ty.const_int(1, false)], "any_payload_p") };
            let payload = self.builder.load(i64_ty, payload_p, "any_payload");
            store(self, 0, word.into());
            store(self, 1, payload);
        } else {
            let share = self.get_or_declare_fn("lin_tagged_share_words", words_ty.fn_type(&[ptr_ty.into()], false));
            let words = self.builder.call(share, &[found.into()], "any_share").try_as_basic_value().unwrap_basic().into_struct_value();
            for i in 0..2 {
                let word = self.builder.extract_value(words, i, "any_word");
                store(self, i as u64, word);
            }
        }
        self.builder.unconditional_branch(done);

        self.builder.position_at_end(other);
        let is_record = is(self, TAG_RECORD);
        let is_sum = is(self, TAG_SUMNODE);
        let is_record = self.builder.or(is_record, is_sum, "any_key_isrec");
        self.builder.conditional_branch(is_record, rec_b, none);
        self.builder.position_at_end(rec_b);
        let owned = self.emit_record_or_sumnode_get_field(tag, container, key_str);
        let take = self.get_or_declare_fn("lin_tagged_move_words", words_ty.fn_type(&[ptr_ty.into()], false));
        let words = self.builder.call(take, &[owned.into()], "any_move").try_as_basic_value().unwrap_basic().into_struct_value();
        let mut word = self.builder.extract_value(words, 0, "any_word").into_int_value();
        if borrow {
            word = self.builder.or(word, i64_ty.const_int(lin_common::tags::OWNED_WORD, false), "any_owned");
        }
        store(self, 0, word.into());
        let payload = self.builder.extract_value(words, 1, "any_word");
        store(self, 1, payload);
        self.builder.unconditional_branch(done);

        self.builder.position_at_end(none);
        store(self, 0, i64_ty.const_int(lin_common::tags::TAG_NULL as u64, false).into());
        store(self, 1, i64_ty.const_zero().into());
        self.builder.unconditional_branch(done);
        self.builder.position_at_end(done);
        slot
    }

    /// Owned `+1` box of field `key` of a boxed `TAG_RECORD` or `TAG_SUMNODE` value `obj` (`tag` is its
    /// runtime tag, `payload` the unboxed struct / node pointer): the descriptor-driven reader that
    /// matches the representation.
    fn emit_record_or_sumnode_get_field(
        &mut self,
        tag: inkwell::values::IntValue<'ctx>,
        payload: BasicValueEnum<'ctx>,
        key: BasicValueEnum<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let is_sum = self.builder.int_compare(
            IntPredicate::EQ, tag, self.context.i8_type().const_int(TAG_SUMNODE as u64, false), "rsg_is_sum");
        let sum_b = self.context.append_basic_block(llvm_fn, "rsg_sum");
        let rec_b = self.context.append_basic_block(llvm_fn, "rsg_rec");
        let mrg = self.context.append_basic_block(llvm_fn, "rsg_mrg");
        self.builder.conditional_branch(is_sum, sum_b, rec_b);
        self.builder.position_at_end(sum_b);
        let sum_fn = self.get_or_declare_fn("lin_sumnode_get_field", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        let sum_res = self.builder.call(sum_fn, &[payload.into(), key.into()], "rsg_sumget").try_as_basic_value().unwrap_basic();
        let sum_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(mrg);
        self.builder.position_at_end(rec_b);
        let rec_fn = self.get_or_declare_fn("lin_record_get_field", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        let rec_res = self.builder.call(rec_fn, &[payload.into(), key.into()], "rsg_recget").try_as_basic_value().unwrap_basic();
        let rec_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(mrg);
        self.builder.position_at_end(mrg);
        let phi = self.builder.phi(ptr_ty, "rsg_phi");
        phi.add_incoming(&[(&sum_res, sum_exit), (&rec_res, rec_exit)]);
        phi.as_basic_value()
    }

    /// Store `value` into the packed record `obj` through a RUNTIME key (`lin_record_set_field`): the
    /// value is boxed BY REPR for the call (the runtime retains what it keeps; the box is reclaimed
    /// here): a raw nullable record / `S | Null` / sum node is boxed from its raw pointer, a packed
    /// record by pointer (`TAG_RECORD`, so a same-layout record is aliased), a packed array
    /// keep-packed, a boxed union as is.
    pub(crate) fn emit_record_set_by_name(
        &mut self,
        obj: BasicValueEnum<'ctx>,
        key_str: BasicValueEnum<'ctx>,
        value: BasicValueEnum<'ctx>,
        val_ty: &Type,
        val_repr: &lin_ir::repr::Repr,
    ) {
        self.emit_payload_set_by_name("lin_record_set_field", obj, key_str, value, val_ty, val_repr);
    }

    /// By-name field write through the runtime setter `setter` (`lin_record_set_field` for a sealed
    /// record, `lin_sumnode_set_field` for a sum node): boxes `value` for the slot and drops the
    /// transient box afterwards.
    pub(crate) fn emit_payload_set_by_name(
        &mut self,
        setter: &str,
        obj: BasicValueEnum<'ctx>,
        key_str: BasicValueEnum<'ctx>,
        value: BasicValueEnum<'ctx>,
        val_ty: &Type,
        val_repr: &lin_ir::repr::Repr,
    ) {
    let ptr_ty = self.context.ptr_type(AddressSpace::default());
    let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
    enum Rel { None, All, Shell }
    let (val_tagged, rel) = if value.is_pointer_value() && val_repr.nullable_sumnode_sum_ty().is_some() {
        let sum_ty = val_repr.nullable_sumnode_sum_ty().unwrap().clone();
        (self.box_nullable_sumnode(value.into_pointer_value(), &sum_ty, llvm_fn), Rel::All)
    } else if value.is_pointer_value() && val_repr.sumnode_sum_ty().is_some() {
        (self.box_sumnode_retained(value), Rel::All)
    } else if value.is_pointer_value() && val_repr.nullable_record_fields().is_some() {
        (self.box_nullable_record(value.into_pointer_value(), llvm_fn), Rel::All)
    } else if value.is_pointer_value() && Self::sealed_fields(val_ty).is_some() {
        (self.builder.call(self.rt.box_record, &[value.into()], "rk_boxrec").try_as_basic_value().unwrap_basic(), Rel::All)
    } else if value.is_pointer_value() && val_repr.packed_sealed_array_layout().is_some() {
        (self.compile_ir_box_keep_packed(value, true), Rel::Shell)
    } else if Self::is_union_type(val_ty) {
        (value, Rel::None)
    } else {
        let b = self.box_value(value, val_ty);
        let materialised = Self::sealed_array_elem(val_ty).is_some() || Self::is_sum_type(val_ty);
        (b, if materialised { Rel::All } else { Rel::Shell })
    };
    let mut args = vec![obj.into(), key_str.into(), val_tagged.into()];
    if setter == "lin_record_set_field" {
        args.push(self.fault_loc_arg().into());
    }
    let params: Vec<_> = args.iter().map(|_| ptr_ty.into()).collect();
    let f = self.get_or_declare_fn(setter, self.context.void_type().fn_type(&params, false));
    // The setter faults (a field the record lacks) before it takes anything.
    let boxed = (!matches!(rel, Rel::None)).then_some(val_tagged);
    self.map_write_boxed(f, &args, boxed, matches!(rel, Rel::All));
    if val_tagged.is_pointer_value() {
        match rel {
            Rel::None => {}
            Rel::All => { self.builder.call(self.rt.tagged_release, &[val_tagged.into()], ""); }
            Rel::Shell => {
                let free_shell = self.get_or_declare_fn("lin_tagged_free_box",
                    self.context.void_type().fn_type(&[ptr_ty.into()], false));
                self.builder.call(free_shell, &[val_tagged.into()], "");
            }
        }
    }
    }

    /// String-keyed store into a union/`T|Null` container that may hold an AnyVal object/map (TAG_MAP)
    /// or sealed record (TAG_RECORD). This is the write analogue of the tag-dispatched read in
    /// `compile_ir_index`: a NESTED typed map's inner write (`outer[a][b] = v`, where `outer[a]`
    /// is `{ String: T } | Null` — not `is`-narrowable, ADR-026 §5.1.1) reaches here with `obj_ty`
    /// a union containing a `Map(elem)` variant. When such a variant is present, dispatch on the
    /// runtime tag: TAG_MAP → `emit_map_set` (O(1) hashed insert). Both branches RETAIN the inner
    /// payload, so the ownership contract is identical on either branch. With no Map variant this is
    /// a plain `emit_map_set` (no extra branch emitted).
    pub(crate) fn emit_obj_or_map_set(
        &mut self,
        boxed_obj: BasicValueEnum<'ctx>,
        container: BasicValueEnum<'ctx>,
        key_str: BasicValueEnum<'ctx>,
        value: BasicValueEnum<'ctx>,
        val_ty: &Type,
        val_repr: &lin_ir::repr::Repr,
        obj_ty: &Type,
    ) {
        // Find a Map{value:elem} variant in the union, if any.
        // For TypeVar (AnyVal), ALWAYS emit a tag-dispatch because the container may be a LinMap
        // (TAG_MAP) or a sealed record (TAG_RECORD).
        let is_json_dynamic = matches!(obj_ty, Type::TypeVar(_));
        let map_elem: Option<Type> = match obj_ty {
            Type::Union(vs) => vs
                .iter()
                .find_map(|v| match v {
                    Type::Map { value: e, .. } => Some((**e).clone()),
                    _ => None,
                })
                // A union of records holds packed records or sum nodes, whose payload is not a map.
                .or_else(|| vs.iter().any(|v| matches!(v, Type::Object { .. } | Type::Named(_))).then(|| Type::TypeVar(u32::MAX))),
            Type::Map { value: e, .. } => Some((**e).clone()),
            // For TypeVar (AnyVal), use a dynamic-fallback elem type so the dispatch is emitted.
            Type::TypeVar(_) => Some(Type::TypeVar(u32::MAX)),
            _ => None,
        };
        let Some(elem) = map_elem else {
            // No Map variant and not AnyVal-dynamic: route through lin_map_set.
            self.emit_map_set(container, key_str, value, val_ty, &Type::TypeVar(u32::MAX), &lin_ir::repr::Repr::boxed_opaque());
            return;
        };
        // The IR hands the store a reference on a raw heap value unless the store only copies it. A map
        // keeps that reference; a record or sum node takes its own, so here it is still ours to drop.
        let raw_value = !Self::is_union_type(val_ty)
            || val_repr.sumnode_sum_ty().is_some()
            || val_repr.nullable_sumnode_sum_ty().is_some();
        let owns_value = value.is_pointer_value() && raw_value && !lin_ir::lower::index_set_source_stays_owned(obj_ty, val_ty);
        // For pure JSON (TypeVar), use the value's type as-is (opaque boxed).
        let elem = if is_json_dynamic { val_ty.clone() } else { elem };
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let i8t = self.context.i8_type();
        let tag = self.builder.call(self.rt.get_tag, &[boxed_obj.into()], "set_objtag").try_as_basic_value().unwrap_basic().into_int_value();
        let is_map = self.builder.int_compare(IntPredicate::EQ, tag, i8t.const_int(TAG_MAP as u64, false), "set_is_map");
        let map_b = self.context.append_basic_block(llvm_fn, "set_map");
        let obj_b = self.context.append_basic_block(llvm_fn, "set_obj");
        let mrg = self.context.append_basic_block(llvm_fn, "set_mrg");
        self.builder.conditional_branch(is_map, map_b, obj_b);
        self.builder.position_at_end(map_b);
        // A record held as a map checks the value against the field's declared type and stores it itself.
        if is_json_dynamic {
            let (boxed, fresh) = self.map_literal_value_tagged_repr(value, val_ty, &Type::TypeVar(u32::MAX), val_repr, llvm_fn);
            let ptr_ty = self.context.ptr_type(AddressSpace::default());
            let store = self.get_or_declare_fn("lin_record_store", i8t.fn_type(&[ptr_ty.into(), ptr_ty.into(), ptr_ty.into()], false));
            let stored = self.builder.call(store, &[container.into(), key_str.into(), boxed.into()], "record_store")
                .try_as_basic_value().unwrap_basic().into_int_value();
            if fresh {
                self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
            }
            let declared_b = self.context.append_basic_block(llvm_fn, "set_declared");
            let plain_b = self.context.append_basic_block(llvm_fn, "set_plain");
            let is_stored = self.builder.int_compare(IntPredicate::NE, stored, i8t.const_zero(), "set_stored");
            self.builder.conditional_branch(is_stored, declared_b, plain_b);
            self.builder.position_at_end(declared_b);
            if owns_value {
                self.emit_release(value, val_ty);
            }
            self.builder.unconditional_branch(mrg);
            self.builder.position_at_end(plain_b);
        }
        // A raw sum node needs its repr to be boxed. Anything else takes the fail-safe boxed repr, which
        // never keep-packs.
        if val_repr.sumnode_sum_ty().is_some() || val_repr.nullable_sumnode_sum_ty().is_some() {
            self.emit_map_set(container, key_str, value, val_ty, &elem, val_repr);
            // `emit_map_set` consumes a nullable node and only copies a plain one.
            if owns_value && val_repr.sumnode_sum_ty().is_some() {
                self.emit_release(value, val_ty);
            }
        } else {
            self.emit_map_set(container, key_str, value, val_ty, &elem, &lin_ir::repr::Repr::boxed_opaque());
        }
        self.builder.unconditional_branch(mrg);
        // A boxed PACKED record (TAG_RECORD): its payload is a sealed struct, NOT a map, so the write
        // goes by name (`lin_record_set_field`); any other non-map payload is a null/scalar and ignored.
        self.builder.position_at_end(obj_b);
        let is_rec = self.builder.int_compare(IntPredicate::EQ, tag, i8t.const_int(lin_common::tags::TAG_RECORD as u64, false), "set_is_rec");
        let rec_b = self.context.append_basic_block(llvm_fn, "set_rec");
        let skip_b = self.context.append_basic_block(llvm_fn, "set_skip");
        self.builder.conditional_branch(is_rec, rec_b, skip_b);
        self.builder.position_at_end(rec_b);
        self.emit_record_set_by_name(container, key_str, value, val_ty, val_repr);
        if owns_value {
            self.emit_release(value, val_ty);
        }
        self.builder.unconditional_branch(mrg);
        self.builder.position_at_end(skip_b);
        // A keep-packed sum node (TAG_SUMNODE): the write goes by name into the node's payload.
        let is_sum = self.builder.int_compare(IntPredicate::EQ, tag, i8t.const_int(TAG_SUMNODE as u64, false), "set_is_sum");
        let sum_b = self.context.append_basic_block(llvm_fn, "set_sum");
        let none_b = self.context.append_basic_block(llvm_fn, "set_none");
        self.builder.conditional_branch(is_sum, sum_b, none_b);
        self.builder.position_at_end(sum_b);
        self.emit_payload_set_by_name("lin_sumnode_set_field", container, key_str, value, val_ty, val_repr);
        if owns_value {
            self.emit_release(value, val_ty);
        }
        self.builder.unconditional_branch(mrg);
        self.builder.position_at_end(none_b);
        // The receiver holds no object (a string, a number, null): the write is dropped, and the store's +1 on a
        // concrete heap value would otherwise never be released.
        if owns_value {
            self.emit_release(value, val_ty);
        }
        self.builder.unconditional_branch(mrg);
        self.builder.position_at_end(mrg);
    }

    /// Build the `TaggedVal*` a map-literal entry value is inserted with (`lin_map_set[_int]`
    /// retains the inner, so the literal's own temp keeps its +1):
    /// - flat-scalar `V`: a stack TaggedVal carrying `V`'s tag/payload, widening a narrower value
    ///   to `V` first (ADR-026 follow-up) — no heap box, no RC;
    /// - a union/AnyVal value: already a `TaggedVal*`, passed through;
    /// - a heap value (String/Array/Object/Map): a stack TaggedVal around the pointer.
    /// Repr-aware twin of `map_literal_value_tagged`: a value that is physically a `*SumNode`
    /// (repr `Packed(SumNode)`) is not a `TaggedVal*`/boxable scalar — box it exactly as
    /// `emit_map_set` does for `m[k] = v` (issue #105). Returns the tagged
    /// pointer and whether it is a transient +1 box the caller must `tagged_release` after the
    /// (retaining) `lin_map_set`.
    pub(crate) fn map_literal_value_tagged_repr(&mut self, val: BasicValueEnum<'ctx>, val_ty: &Type, elem_ty: &Type, val_repr: &lin_ir::repr::Repr, llvm_fn: inkwell::values::FunctionValue<'ctx>) -> (inkwell::values::PointerValue<'ctx>, bool) {
        if let Some(boxed) = self.sum_map_slot_box(val, val_repr) {
            return (boxed.into_pointer_value(), true);
        }
        if val.is_pointer_value() {
            // A packed sealed record (statically narrowed to the non-null `T`) stored into a
            // `{ K: T | Null }` slot: materialize it to a boxed value, as a keyed store does.
            if matches!(val_repr, lin_ir::repr::Repr::Packed(lin_ir::repr::Layout::PackedStruct { .. }))
                && Self::sealed_fields(val_ty).is_some()
                && Self::nr_like_fields(elem_ty).is_some()
            {
                let boxed = self.box_value(val, val_ty);
                return (boxed.into_pointer_value(), Self::box_value_yields_fresh_owned(val_ty));
            }
            // A raw `T | Null` (sealed record `T`) value: box it (TAG_RECORD retaining the struct /
            // TAG_NULL) — the slot is a `TaggedVal` and `lin_map_set` retains the inner (#192).
            if (val_repr.nullable_record_fields().is_some() || matches!(val_repr, lin_ir::repr::Repr::Packed(_))) && Self::nr_like_fields(val_ty).is_some() {
                let boxed = self.box_nullable_record(val.into_pointer_value(), llvm_fn);
                return (boxed.into_pointer_value(), true);
            }
        }
        (self.map_literal_value_tagged(val, val_ty, elem_ty), false)
    }

    pub(crate) fn map_literal_value_tagged(&mut self, val: BasicValueEnum<'ctx>, val_ty: &Type, elem_ty: &Type) -> inkwell::values::PointerValue<'ctx> {
        if Self::is_flat_scalar(elem_ty) {
            let coerced = if val_ty == elem_ty { val } else { self.compile_ir_coerce(val, val_ty, elem_ty) };
            self.build_tagged_val_alloca(&coerced, elem_ty)
        } else if Self::is_union_type(val_ty) && val.is_pointer_value() {
            val.into_pointer_value()
        } else {
            self.build_tagged_val_alloca(&val, val_ty)
        }
    }

    /// Widen an integer MAP KEY to the runtime's i64 key slot, honouring the key's static
    /// signedness: an unsigned key (`UInt8`/`UInt16`/`UInt32`) is ZERO-extended, so `200: UInt8`
    /// is key `200`, not `-56`. Every int-map get/set/insert path uses this, so writes and reads
    /// agree. A boxed key (pointer) is unboxed as an Int64 payload.
    pub(crate) fn int_map_key_to_i64(&mut self, key: BasicValueEnum<'ctx>, key_ty: &Type) -> inkwell::values::IntValue<'ctx> {
        let i64_ty = self.context.i64_type();
        if key.is_int_value() {
            let iv = key.into_int_value();
            if key_ty.is_unsigned() {
                self.builder.int_z_extend_or_bit_cast(iv, i64_ty, "ir_mkey_u64")
            } else {
                self.builder.int_s_extend_or_bit_cast(iv, i64_ty, "ir_mkey_i64")
            }
        } else if key.is_pointer_value() {
            self.unbox_value(key, &Type::Int64).into_int_value()
        } else {
            i64_ty.const_zero()
        }
    }

    /// Normalise an index value (raw int or boxed TaggedVal*) to an i64.
    pub(crate) fn index_value_to_i64(&mut self, key: BasicValueEnum<'ctx>) -> inkwell::values::IntValue<'ctx> {
        if key.is_int_value() {
            self.builder.int_s_extend_or_bit_cast(key.into_int_value(), self.context.i64_type(), "ir_idx64")
        } else if key.is_pointer_value() {
            let i32_key = self.builder.call(self.rt.unbox_int32, &[key.into()], "ir_skey_i32").try_as_basic_value().unwrap_basic().into_int_value();
            self.builder.int_s_extend(i32_key, self.context.i64_type(), "ir_skey_i64")
        } else {
            self.context.i64_type().const_zero()
        }
    }

    /// Widen an ARRAY INDEX to i64, honouring the index's static signedness (the array twin of
    /// `int_map_key_to_i64` above): an unsigned index (`UInt8`/`UInt16`/`UInt32`) is ZERO-extended, so
    /// `arr[b]` with `b: UInt8 = 200` reads element 200 rather than going out of bounds at -56. A
    /// boxed index (pointer) is unboxed as an Int64 payload — never through `lin_unbox_int32`,
    /// which truncated a boxed `UInt32` index >= 2^31 (unsigned scalars box as `TAG_INT64`).
    pub(crate) fn array_index_to_i64(&mut self, key: BasicValueEnum<'ctx>, key_ty: &Type) -> inkwell::values::IntValue<'ctx> {
        let i64_ty = self.context.i64_type();
        if key.is_int_value() {
            let iv = key.into_int_value();
            if key_ty.is_unsigned() {
                self.builder.int_z_extend_or_bit_cast(iv, i64_ty, "ir_aidx_u64")
            } else {
                self.builder.int_s_extend_or_bit_cast(iv, i64_ty, "ir_aidx_i64")
            }
        } else if key.is_pointer_value() {
            // A dynamic key (`xs[j["k"]]`, ADR-009) is checked before its payload is read as an index:
            // the inline `TAG_INT32` test is the hot path, another integer width that fits goes through
            // the cold `lin_anyval_expect`, and any other kind is a clean fault (not a pointer read as
            // a huge index).
            if Self::is_dynamic_source(key_ty) {
                self.emit_anyval_expect(key, &Type::Int32);
            }
            self.unbox_value(key, &Type::Int64).into_int_value()
        } else {
            i64_ty.const_zero()
        }
    }

    /// Load `field` from a sealed record at its constant byte offset — THE win: a single typed load,
    /// no `lin_map_get_into` call / hash lookup / unbox. `obj` is the struct ptr. For a HEAP field the
    /// loaded value is the BORROWED heap pointer (the struct owns it); the IR `FieldGet`/`Index`
    /// lowering emits the owning `Retain` separately (same contract as a boxed-object field read).
    ///
    /// For a **pure-IntLit-union** field (e.g. `DayOfWeek = 0|1|…|6`) the physical slot is an
    /// i32 scalar. This method returns the raw i32 — callers that need a `TaggedVal*` (e.g.
    /// `sealed_materialize_to_map` → `box_value`, or `compile_ir_field_get`) must box it.
    /// `LIN_VERIFY_LAYOUT=1`: check at run time that the value about to be read or written at the
    /// static offsets of `fields` places each of them there.
    pub(crate) fn verify_layout(&mut self, check: &str, ptr: inkwell::values::PointerValue<'ctx>, fields: &indexmap::IndexMap<String, Type>) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("LIN_VERIFY_LAYOUT").is_some_and(|v| v != "0")) {
            return;
        }
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let f = self.get_or_declare_fn(check, self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        let expected = self.sealed_named_descriptor(fields);
        self.builder.call(f, &[ptr.into(), expected.into()], "");
    }

    pub(crate) fn sealed_field_get(
        &mut self,
        obj: BasicValueEnum<'ctx>,
        field: &str,
        fields: &indexmap::IndexMap<String, Type>,
        result_ty: &Type,
    ) -> BasicValueEnum<'ctx> {
        let (offset, _total) = Self::sealed_field_layout(fields, field);
        let i64_ty = self.context.i64_type();
        let base = obj.into_pointer_value();
        self.verify_layout("lin_verify_record_layout", base, fields);
        let fld_ty = fields.get(field).cloned().unwrap_or(Type::Null);
        // Stage 7 / D2: a TAGGED slot is a 16-byte inline `TaggedVal`, so its address IS a borrowed
        // `TaggedVal*` — exactly what a `lin_map_get_into` of the same field used to return. A boxed
        // (union) result is that pointer; any other result is read out of it the way the map path did
        // (`map_slot_to_result`: unbox, or project into the packed form the type implies).
        if Self::field_slot(&fld_ty).is_tagged() {
            let p = unsafe {
                self.builder.gep(self.context.i8_type(), base, &[i64_ty.const_int(offset, false)], "sealed_tag_slot")
            };
            return self.tagged_slot_read_as(p.into(), result_ty);
        }
        // Pure-IntLit-union: physical slot is i32 (4 bytes); do NOT call llvm_type which would
        // return ptr (8 bytes). Load as i32; callers that need a TaggedVal* must box explicitly.
        let llvm_fld = if fld_ty.is_pure_int_lit_union() {
            self.context.i32_type().into()
        } else {
            self.llvm_type(&fld_ty)
        };
        let p = unsafe {
            self.builder.gep(self.context.i8_type(), base, &[i64_ty.const_int(offset, false)], "sealed_fld_p")
        };
        let loaded = self.builder.load(llvm_fld, p, "sealed_fld");
        self.tbaa_tag_field(loaded);
        // The declared result_ty may be a wider numeric than the stored field (e.g. field Int32
        // read into an Int64 slot); reconcile via the standard coerce.
        // For pure-IntLit-union: fld_ty == result_ty (both Union) so coerce is skipped — raw i32
        // returned. compile_ir_field_get boxes it to TaggedVal*(TAG_INT32).
        // A recursive field slot (`Named("T") | Null`) read at the UNROLLED type (`<T body> | Null`,
        // PERFORMANCE.md § Nullable records) is the same raw nullable pointer: no conversion.
        let nr_like = |t: &Type| Self::nullable_sealed_record_type(t).is_some() || Self::is_named_nullable_union(t);
        // A nullable-record slot (`Z | Null`, raw packed pointer or null) read at its NARROWED inner
        // record type `Z` (a place narrowed by `if rec["i"] != null`, #141): the raw pointer IS the
        // non-null record — no projection (a union->record Coerce would read the raw struct's first
        // byte as a TaggedVal tag and null-deref).
        let narrowed_inner = Type::nullable_record_fields(&fld_ty)
            .zip(Self::sealed_scalar_fields(result_ty))
            .is_some_and(|(a, b)| &a == b);
        if &fld_ty == result_ty || narrowed_inner || (nr_like(&fld_ty) && nr_like(result_ty)) { loaded } else { self.compile_ir_coerce(loaded, &fld_ty, result_ty) }
    }

    /// `rec["field"] = value` over a PACKED SEALED RECORD: a constant-offset packed-struct store, the
    /// write counterpart of `sealed_field_get`. The object operand is a sealed-struct pointer (proven
    /// by the repr pass / verifier). For a SCALAR field this is a direct store (coercing a narrower/
    /// wider source to the field's width); for a HEAP field (String / Array / nested sealed) the old
    /// pointer is released and the new one retained, so the struct keeps exactly one +1 reference and
    /// the source value stays owned by its caller (released at scope exit) — the same retain semantics
    /// as a boxed `lin_map_set`.
    /// The address of a sealed record's `String` field, for appending to it in place.
    /// The address of a record's `field` when it is stored as a bare pointer to a value `holds` accepts.
    pub(crate) fn pointer_field_ptr(
        &mut self,
        base: inkwell::values::PointerValue<'ctx>,
        field: &str,
        obj_ty: &Type,
        obj_repr: &lin_ir::repr::Repr,
        holds: impl Fn(&Type) -> bool,
    ) -> Option<inkwell::values::PointerValue<'ctx>> {
        if Self::is_sum_type(obj_ty) {
            return None;
        }
        let fields = obj_repr
            .packed_struct_fields()
            .cloned()
            .or_else(|| Self::sealed_scalar_fields(obj_ty).cloned())?;
        if !fields.get(field).is_some_and(holds) {
            return None;
        }
        let (offset, _total) = Self::sealed_field_layout(&fields, field);
        self.verify_layout("lin_verify_record_layout", base, &fields);
        self.emit_read_only_check(base, &fields);
        let offset = self.context.i64_type().const_int(offset, false);
        Some(unsafe { self.builder.gep(self.context.i8_type(), base, &[offset], "append_fld_p") })
    }

    /// Under `LIN_VERIFY_FROZEN`, trap where the value about to be written without a check is frozen:
    /// `bit` of header byte 7 is the frozen mark.
    pub(crate) fn verify_never_frozen(&mut self, base: inkwell::values::PointerValue<'ctx>, bit: u64) {
        if !self.verify_frozen || !self.never_frozen {
            return;
        }
        let i8_ty = self.context.i8_type();
        let at = self.context.i64_type().const_int(7, false);
        let flag_p = unsafe { self.builder.gep(i8_ty, base, &[at], "vf_p") };
        let flag = self.builder.load(i8_ty, flag_p, "vf").into_int_value();
        let flag = self.builder.and(flag, i8_ty.const_int(bit, false), "vf_bit");
        let set = self.builder.int_compare(inkwell::IntPredicate::NE, flag, i8_ty.const_zero(), "vf_set");
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let fault_bb = self.context.append_basic_block(llvm_fn, "vf_fault");
        let ok_bb = self.context.append_basic_block(llvm_fn, "vf_ok");
        self.builder.conditional_branch(set, fault_bb, ok_bb);
        self.builder.position_at_end(fault_bb);
        let fault = self.get_or_declare_fn("lin_fault_frozen_analysis", self.context.void_type().fn_type(&[], false));
        self.builder.call(fault, &[], "");
        self.builder.unreachable();
        self.builder.position_at_end(ok_bb);
    }

    /// Fault where the record about to be written is a read-only copy (`view.rs`).
    fn emit_read_only_check(&mut self, base: inkwell::values::PointerValue<'ctx>, fields: &indexmap::IndexMap<String, Type>) {
        self.verify_never_frozen(base, 0x10);
        let may_freeze = !self.never_frozen && self.copied_records.may_freeze_record(fields.keys());
        if !self.copied_records.may_hold(fields.keys()) && !may_freeze {
            return;
        }
        let i8_ty = self.context.i8_type();
        let at = self.context.i64_type().const_int(7, false);
        let flag_p = unsafe { self.builder.gep(i8_ty, base, &[at], "ro_p") };
        let flag = self.builder.load(i8_ty, flag_p, "ro").into_int_value();
        let set = self.builder.int_compare(inkwell::IntPredicate::SLT, flag, i8_ty.const_zero(), "ro_set");
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let fault_bb = self.context.append_basic_block(llvm_fn, "ro_fault");
        let ok_bb = self.context.append_basic_block(llvm_fn, "ro_ok");
        self.builder.conditional_branch(set, fault_bb, ok_bb);
        self.builder.position_at_end(fault_bb);
        let fault = self.get_or_declare_fn("lin_fault_read_only_record", self.context.void_type().fn_type(&[base.get_type().into()], false));
        self.builder.call(fault, &[base.into()], "");
        self.builder.unreachable();
        self.builder.position_at_end(ok_bb);
    }

    pub(crate) fn compile_ir_field_set(
        &mut self,
        obj: BasicValueEnum<'ctx>,
        field: &str,
        value: BasicValueEnum<'ctx>,
        obj_ty: &Type,
        val_ty: &Type,
        obj_repr: &lin_ir::repr::Repr,
        val_repr: &lin_ir::repr::Repr,
    ) {
        if Self::is_sum_type(obj_ty) {
            if obj.is_pointer_value() {
                let key_str = self.compile_string_lit(field);
                self.emit_payload_set_by_name("lin_sumnode_set_field", obj, key_str, value, val_ty, val_repr);
            }
            return;
        }
        // The fields come from the repr (the proven packed layout); fall back to the static type's
        // sealed fields if the repr did not carry them (should not happen — verifier asserts packed).
        let fields = obj_repr
            .packed_struct_fields()
            .cloned()
            .or_else(|| Self::sealed_scalar_fields(obj_ty).cloned());
        let Some(fields) = fields else { return; };
        if !obj.is_pointer_value() || !fields.contains_key(field) {
            return;
        }
        let (offset, _total) = Self::sealed_field_layout(&fields, field);
        let i64_ty = self.context.i64_type();
        let base = obj.into_pointer_value();
        self.verify_layout("lin_verify_record_layout", base, &fields);
        let fld_ty = fields.get(field).cloned().unwrap_or(Type::Null);
        let p = unsafe {
            self.builder.gep(self.context.i8_type(), base, &[i64_ty.const_int(offset, false)], "sealed_set_fld_p")
        };
        let raw_nr = val_repr.nullable_record_fields().is_some();
        self.emit_read_only_check(base, &fields);
        if self.verify_immut.is_some() {
            let ptr_ty = self.context.ptr_type(AddressSpace::default());
            let chk = self.get_or_declare_fn("lin_immut_check_record", self.context.void_type().fn_type(&[ptr_ty.into()], false));
            self.builder.call(chk, &[base.into()], "");
        }
        self.store_field_slot(p, &fld_ty, value, val_ty, SlotStore { owned: false, replace_old: true, raw_nullable_record: raw_nr });
        if self.seal_globals && value.is_pointer_value() {
            let kind = lin_ir::lower::cell_content_kind(val_ty).code();
            if kind != 0 && kind != 6 {
                let ptr_ty = self.context.ptr_type(AddressSpace::default());
                let i8_ty = self.context.i8_type();
                let seal_fn = self.get_or_declare_fn(
                    "lin_seal_stored",
                    self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into(), i8_ty.into()], false),
                );
                let kind_v = i8_ty.const_int(kind as u64, false);
                self.builder.call(seal_fn, &[base.into(), value.into(), kind_v.into()], "");
            }
        }
    }

    /// FUSED `arr[idx].field` over a SEALED-RECORD ARRAY: a single constant-offset scalar load from
    /// the element — no per-element struct materialization. Dispatches on the runtime `elem_tag`:
    ///
    /// - **0xFD pointer-backed** (what compiled code builds): struct pointer at
    ///   `*(ptr*)(data + actual*8)`; field at `sptr + field_off` (full struct-relative offset).
    ///   OOB: `lin_sealed_ptr_array_get_ptr`.
    ///
    /// - **0xFE inline** (only produced by the runtime `frozen()` repack): element payload at
    ///   `data + actual*stride + (field_off - SEALED_HEADER)`; stride is loaded from `arr+32`.
    ///
    /// `arr_ty` is `Array(elem)`. LinArray layout: len u64 @ 8, data ptr @ 24, stride u32 @ 32.
    /// Fetch the record `PREFETCH_DISTANCE` elements after `idx` into cache, what the pointer
    /// `fields` of a nearer one point at, and start the lookups of later elements in `maps`. All of it
    /// lies behind the test of the list's length.
    pub(crate) fn compile_ir_prefetch_elem(
        &mut self,
        arr: BasicValueEnum<'ctx>,
        idx: BasicValueEnum<'ctx>,
        arr_ty: &Type,
        arr_repr: &lin_ir::repr::Repr,
        fields: &[String],
        maps: &[HintedMap<'_, 'ctx>],
    ) {
        let Some(walk) = self.begin_prefetch(arr, idx, arr_ty, arr_repr) else { return };
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let ahead = self.builder.int_add(walk.idx, i64_ty.const_int(PREFETCH_DISTANCE, false), "pf_ahead");
        let off = self.builder.int_mul(ahead, i64_ty.const_int(8, false), "pf_off");
        let slot = unsafe { self.builder.gep(self.context.i8_type(), walk.data, &[off], "pf_slot") };
        let record = self.builder.load(ptr_ty, slot, "pf_record");
        let prefetch = inkwell::intrinsics::Intrinsic::find("llvm.prefetch")
            .and_then(|i| i.get_declaration(&self.module, &[ptr_ty.into()]))
            .expect("llvm.prefetch");
        let i32_ty = self.context.i32_type();
        // read, keep in all cache levels, data cache
        self.builder.call(prefetch, &[record.into(), i32_ty.const_zero().into(), i32_ty.const_int(3, false).into(), i32_ty.const_int(1, false).into()], "");
        if let Some(layout) = arr_repr.packed_sealed_array_layout() {
            let mask = Self::prefetch_field_mask(layout, fields);
            if mask != 0 {
                let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                let fields_b = self.context.append_basic_block(llvm_fn, "pf_fields");
                let after_b = self.context.append_basic_block(llvm_fn, "pf_fields_done");
                let min = i64_ty.const_int(crate::codegen::PREFETCH_FIELDS_MIN_LEN, false);
                let long = self.builder.int_compare(IntPredicate::UGE, walk.len, min, "pf_fields_long");
                self.builder.conditional_branch(long, fields_b, after_b);
                self.builder.position_at_end(fields_b);
                self.emit_prefetch_fields(walk.data, walk.idx, walk.len, mask);
                self.builder.unconditional_branch(after_b);
                self.builder.position_at_end(after_b);
            }
            for hinted in maps {
                self.emit_prefetch_lookup(&walk, layout, hinted);
            }
        }
        self.builder.unconditional_branch(walk.done);
        self.builder.position_at_end(walk.done);
    }

    /// Start the lookups later elements of `walk` make in a large enough map.
    fn emit_prefetch_lookup(
        &mut self,
        walk: &PrefetchWalk<'ctx>,
        layout: &indexmap::IndexMap<String, Type>,
        hinted: &HintedMap<'_, 'ctx>,
    ) {
        // A table with fewer slots than this mostly stays in cache, where the hints only cost time.
        const PREFETCH_MIN_CAP: u64 = 1024 * 1024;
        let hint = hinted.hint;
        // The kind numbers of `lin_prefetch_lookup`.
        let kind = match layout.get(&hint.key_field) {
            Some(Type::Int32) => 0,
            Some(Type::UInt32) => 1,
            Some(Type::Int64 | Type::UInt64) => 2,
            Some(Type::Str) => 3,
            _ => return,
        };
        let key_off = Self::sealed_field_layout(layout, &hint.key_field).0;
        let value_mask = match &hint.map_ty {
            Type::Map { value, .. } => Type::sealed_array_elem(&Type::Array(value.clone()))
                .map_or(0, |v| Self::prefetch_field_mask(v, &hint.value_fields)),
            _ => return,
        };
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let done_b = self.context.append_basic_block(llvm_fn, "pf_map_done");
        let map = match hinted.map {
            HintedMapValue::Value(v) => v,
            HintedMapValue::Global(global) => self.builder.load(ptr_ty, global, "pf_global"),
        };
        if !map.is_pointer_value() {
            self.builder.unconditional_branch(done_b);
            self.builder.position_at_end(done_b);
            return;
        }
        let map = map.into_pointer_value();
        if let HintedMapValue::Global(_) = hinted.map {
            let set_b = self.context.append_basic_block(llvm_fn, "pf_map_set");
            let unset = self.builder.build_is_null(map, "pf_unset").unwrap();
            self.builder.conditional_branch(unset, done_b, set_b);
            self.builder.position_at_end(set_b);
        }
        // `LinMap::cap` is at +8.
        let cap_p = unsafe { self.builder.gep(self.context.i8_type(), map, &[i64_ty.const_int(8, false)], "pf_cap_p") };
        let cap = self.builder.load(i32_ty, cap_p, "pf_cap").into_int_value();
        let large = self.builder.int_compare(IntPredicate::UGE, cap, i32_ty.const_int(PREFETCH_MIN_CAP, false), "pf_large");
        let lookup_b = self.context.append_basic_block(llvm_fn, "pf_lookup");
        self.builder.conditional_branch(large, lookup_b, done_b);
        self.builder.position_at_end(lookup_b);
        self.call_prefetch_stub(
            "lin_prefetch_lookup",
            &[ptr_ty.into(), ptr_ty.into(), i64_ty.into(), i64_ty.into(), i32_ty.into(), i32_ty.into(), i64_ty.into()],
            &[
                map.into(),
                walk.data.into(),
                walk.idx.into(),
                walk.len.into(),
                i32_ty.const_int(key_off, false).into(),
                i32_ty.const_int(kind, false).into(),
                i64_ty.const_int(value_mask, false).into(),
            ],
        );
        self.builder.unconditional_branch(done_b);
        self.builder.position_at_end(done_b);
    }

    /// Call the runtime hint `name` through a cold stub that preserves the registers, so that a loop
    /// which never takes the path is allocated as if the call were not there.
    fn call_prefetch_stub(
        &mut self,
        name: &str,
        params: &[inkwell::types::BasicMetadataTypeEnum<'ctx>],
        args: &[inkwell::values::BasicMetadataValueEnum<'ctx>],
    ) {
        /// LLVM's `preserve_mostcc`.
        const PRESERVE_MOST: u32 = 14;
        let stub_name = format!("__{name}_stub");
        let stub = match self.module.get_function(&stub_name) {
            Some(stub) => stub,
            None => {
                let fn_ty = self.context.void_type().fn_type(params, false);
                let target = self.get_or_declare_fn(name, fn_ty);
                let stub = self.module.add_function(&stub_name, fn_ty, Some(inkwell::module::Linkage::Internal));
                stub.set_call_conventions(PRESERVE_MOST);
                self.mark_user_fn_nounwind(stub);
                for attribute in ["cold", "noinline"] {
                    let kind = inkwell::attributes::Attribute::get_named_enum_kind_id(attribute);
                    stub.add_attribute(inkwell::attributes::AttributeLoc::Function, self.context.create_enum_attribute(kind, 0));
                }
                // It reads and writes nothing the generated code depends on: `memory(read,
                // inaccessiblemem: readwrite)` in LLVM's packing of two bits for each kind of memory.
                let memory = inkwell::attributes::Attribute::get_named_enum_kind_id("memory");
                if memory != 0 {
                    stub.add_attribute(inkwell::attributes::AttributeLoc::Function, self.context.create_enum_attribute(memory, 1 | 3 << 2 | 1 << 4 | 1 << 6));
                }
                let saved_bb = self.builder.get_insert_block();
                let saved_dbg = self.enter_helper_fn_dbg();
                let entry = self.context.append_basic_block(stub, "entry");
                self.builder.position_at_end(entry);
                let forwarded: Vec<inkwell::values::BasicMetadataValueEnum<'ctx>> =
                    stub.get_params().into_iter().map(Into::into).collect();
                self.builder.call(target, &forwarded, "");
                self.builder.r#return(None);
                if let Some(bb) = saved_bb {
                    self.builder.position_at_end(bb);
                }
                self.leave_helper_fn_dbg(saved_dbg);
                stub
            }
        };
        self.builder.call(stub, args, "").set_call_convention(PRESERVE_MOST);
    }

    /// Bit `n` set for each of `fields` that lies `8n` bytes into a record of `layout`.
    pub(crate) fn prefetch_field_mask(layout: &indexmap::IndexMap<String, Type>, fields: &[String]) -> u64 {
        fields
            .iter()
            .filter(|f| layout.contains_key(f.as_str()))
            .map(|f| Self::sealed_field_layout(layout, f).0 / 8)
            .filter(|&word| word < 64)
            .fold(0, |mask, word| mask | 1 << word)
    }

    /// Fetch ahead what the pointers `mask` names in a record after `idx` point at.
    pub(crate) fn emit_prefetch_fields(
        &mut self,
        data: inkwell::values::PointerValue<'ctx>,
        idx: inkwell::values::IntValue<'ctx>,
        len: inkwell::values::IntValue<'ctx>,
        mask: u64,
    ) {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i64_ty = self.context.i64_type();
        self.call_prefetch_stub(
            "lin_prefetch_fields",
            &[ptr_ty.into(), i64_ty.into(), i64_ty.into(), i64_ty.into()],
            &[data.into(), idx.into(), len.into(), i64_ty.const_int(mask, false).into()],
        );
    }

    /// The gate every hint of a record-list walk sits behind: the list is long, holds pointers (0xFD)
    /// and has an element `PREFETCH_DISTANCE` after `idx`. Leaves the builder in the block taken then,
    /// which the caller ends with a branch to `done`. A list shorter than `PREFETCH_MIN_LEN` stays in
    /// cache, where a hint only costs time.
    fn begin_prefetch(
        &mut self,
        arr: BasicValueEnum<'ctx>,
        idx: BasicValueEnum<'ctx>,
        arr_ty: &Type,
        arr_repr: &lin_ir::repr::Repr,
    ) -> Option<PrefetchWalk<'ctx>> {
        const PREFETCH_MIN_LEN: u64 = 128 * 1024;
        if !arr.is_pointer_value() || !idx.is_int_value() || Self::sealed_array_elem(arr_ty).is_none()
            || arr_repr.packed_sealed_array_layout().is_none()
        {
            return None;
        }
        let arr_ptr = arr.into_pointer_value();
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let header = |s: &mut Self, off: u64, name: &str| unsafe {
            s.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(off, false)], name)
        };
        let idx = idx.into_int_value();
        let idx = if idx.get_type().get_bit_width() < 64 { self.builder.int_s_extend(idx, i64_ty, "pf_idx64") } else { idx };
        let len_p = header(self, 8, "pf_len_p");
        let len = self.builder.load(i64_ty, len_p, "pf_len").into_int_value();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let long_b = self.context.append_basic_block(llvm_fn, "pf_long");
        let fetch_b = self.context.append_basic_block(llvm_fn, "pf_fetch");
        let done_b = self.context.append_basic_block(llvm_fn, "pf_done");
        let long = self.builder.int_compare(IntPredicate::UGE, len, i64_ty.const_int(PREFETCH_MIN_LEN, false), "pf_islong");
        let br = self.builder.conditional_branch(long, long_b, done_b);
        self.set_branch_weights(br, 1, 2000);

        self.builder.position_at_end(long_b);
        let ahead = self.builder.int_add(idx, i64_ty.const_int(PREFETCH_DISTANCE, false), "pf_i");
        let inside = self.builder.int_compare(IntPredicate::ULT, ahead, len, "pf_in");
        let etag_p = header(self, 4, "pf_etag_p");
        let etag = self.builder.load(i8_ty, etag_p, "pf_etag").into_int_value();
        let pointers = self.builder.int_compare(IntPredicate::EQ, etag, i8_ty.const_int(0xFD, false), "pf_fd");
        let go = self.builder.and(inside, pointers, "pf_go");
        self.builder.conditional_branch(go, fetch_b, done_b);

        self.builder.position_at_end(fetch_b);
        let data_pp = header(self, 24, "pf_data_pp");
        let data = self.builder.load(ptr_ty, data_pp, "pf_data").into_pointer_value();
        Some(PrefetchWalk { data, idx, len, done: done_b })
    }

    pub(crate) fn compile_ir_sealed_array_field_get(
        &mut self,
        arr: BasicValueEnum<'ctx>,
        idx: BasicValueEnum<'ctx>,
        field: &str,
        arr_ty: &Type,
        result_ty: &Type,
        arr_repr: &lin_ir::repr::Repr,
        base: Option<BasicValueEnum<'ctx>>,
    ) -> BasicValueEnum<'ctx> {
        let _ = arr_ty;
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i64_ty = self.context.i64_type();
        if !arr.is_pointer_value() {
            return ptr_ty.const_null().into();
        }
        let arr_ptr = arr.into_pointer_value();

        // ── packed sealed array path: 0xFD, or a `frozen()`-repacked 0xFE detected via runtime elem_tag ──
        let Some(fields) = arr_repr.packed_sealed_array_layout() else {
            return ptr_ty.const_null().into();
        };
        let fields = fields.clone();
        if !fields.contains_key(field) {
            return self.null_value_for(result_ty);
        }
        let (field_off, _total) = Self::sealed_field_layout(&fields, field);
        let fld_ty = fields.get(field).cloned().unwrap_or(Type::Null);

        if let Some(base) = base.filter(|b| b.is_pointer_value()) {
            let offset = i64_ty.const_int(field_off - Self::SEALED_HEADER, false);
            let fld_p = unsafe { self.builder.gep(self.context.i8_type(), base.into_pointer_value(), &[offset], "sarr_base_fp") };
            return self.load_sealed_elem_field(fld_p, &fld_ty, result_ty);
        }

        // Normalise idx to i64.
        let idx = if idx.is_int_value() {
            let iv = idx.into_int_value();
            if iv.get_type().get_bit_width() == 64 { iv } else { self.builder.int_s_extend(iv, i64_ty, "sarr_idx64") }
        } else {
            self.unbox_value(idx, &Type::Int64).into_int_value()
        };

        self.verify_layout("lin_verify_array_layout", arr_ptr, &fields);

        // len = *(u64*)(arr + 8)
        let len_ptr = unsafe { self.builder.gep(self.context.i8_type(), arr_ptr, &[i64_ty.const_int(8, false)], "sarr_len_p") };
        let len = self.builder.load(i64_ty, len_ptr, "sarr_len").into_int_value();
        let actual = idx;
        let oob = self.builder.int_compare(IntPredicate::UGE, actual, len, "sarr_oob");

        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let ok_b = self.context.append_basic_block(llvm_fn, "sarr_ok");
        let oob_b = self.context.append_basic_block(llvm_fn, "sarr_oob");
        self.builder.conditional_branch(oob, oob_b, ok_b);

        // Cold OOB path: delegate to a runtime fault function.
        self.builder.position_at_end(oob_b);
        let elem_fn = self.get_or_declare_fn("lin_sealed_ptr_array_get_ptr",
            ptr_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
        self.builder.call(elem_fn, &[arr_ptr.into(), idx.into()], "sarr_oob_call");
        self.builder.unreachable();

        self.builder.position_at_end(ok_b);
        // data = *(ptr*)(arr + 24)
        let data_pp = unsafe { self.builder.gep(self.context.i8_type(), arr_ptr, &[i64_ty.const_int(24, false)], "sarr_data_pp") };
        let data = self.builder.load(ptr_ty, data_pp, "sarr_data").into_pointer_value();

        let fld_p = {
            // repr is 0xFD (or unknown/container-sourced). Check the runtime elem_tag to handle
            // 0xFE arrays that escaped via a container store (Phase-2: the array pointer was kept
            // packed and stored into a map value / record field; on read-back the repr is not
            // statically inline but the buffer IS a 0xFE contiguous payload buffer).
            let i8_ty = self.context.i8_type();
            let etag_p = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(4, false)], "sarr_etag_p") };
            let etag = self.builder.load(i8_ty, etag_p, "sarr_etag").into_int_value();
            let is_fe = self.builder.int_compare(IntPredicate::EQ, etag, i8_ty.const_int(0xFE, false), "sarr_isfe");

            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            let fe_b   = self.context.append_basic_block(llvm_fn, "sarr_fe");
            let fd_b   = self.context.append_basic_block(llvm_fn, "sarr_fd");
            let fld_b  = self.context.append_basic_block(llvm_fn, "sarr_fld_m");
            self.builder.conditional_branch(is_fe, fe_b, fd_b);

            // 0xFE branch: inline stride path.
            self.builder.position_at_end(fe_b);
            let stride_pp = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(32, false)], "sarr_fe_str_p") };
            let stride32 = self.builder.load(self.context.i32_type(), stride_pp, "sarr_fe_stride").into_int_value();
            let stride = self.builder.int_z_extend(stride32, i64_ty, "sarr_fe_stride64");
            let elem_off_fe = self.builder.int_mul(actual, stride, "sarr_fe_eoff");
            let payload_off = field_off - Self::SEALED_HEADER;
            let byte_off_fe = self.builder.int_add(elem_off_fe, i64_ty.const_int(payload_off, false), "sarr_fe_boff");
            let fe_fld_p = unsafe { self.builder.gep(i8_ty, data, &[byte_off_fe], "sarr_fe_fp") };
            let fe_fld_p_exit = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(fld_b);

            // 0xFD branch: pointer-backed path.
            self.builder.position_at_end(fd_b);
            let slot_off = self.builder.int_mul(actual, i64_ty.const_int(8, false), "sarr_fd_soff");
            let slot_p = unsafe { self.builder.gep(i8_ty, data, &[slot_off], "sarr_fd_sp") };
            let sptr = self.builder.load(ptr_ty, slot_p, "sarr_fd_sptr").into_pointer_value();
            let fd_fld_p = unsafe { self.builder.gep(i8_ty, sptr, &[i64_ty.const_int(field_off, false)], "sarr_fd_fp") };
            let fd_fld_p_exit = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(fld_b);

            // Merge: phi the field pointer from both branches.
            self.builder.position_at_end(fld_b);
            let phi = self.builder.phi(ptr_ty, "sarr_fld_phi");
            phi.add_incoming(&[(&fe_fld_p, fe_fld_p_exit), (&fd_fld_p, fd_fld_p_exit)]);
            phi.as_basic_value().into_pointer_value()
        };
        self.load_sealed_elem_field(fld_p, &fld_ty, result_ty)
    }

    fn load_sealed_elem_field(&mut self, fld_p: inkwell::values::PointerValue<'ctx>, fld_ty: &Type, result_ty: &Type) -> BasicValueEnum<'ctx> {
        if Self::field_slot(fld_ty).is_tagged() {
            return self.tagged_slot_read_as(fld_p.into(), result_ty);
        }
        let llvm_fld = self.llvm_type(fld_ty);
        let loaded = self.builder.load(llvm_fld, fld_p, "sarr_fld");
        if fld_ty == result_ty { loaded } else { self.compile_ir_coerce(loaded, fld_ty, result_ty) }
    }

    /// The address element `idx`'s fields are read from: its place in an inline buffer, or past the
    /// header of the record a pointer buffer holds. `idx` must be in range.
    pub(crate) fn compile_ir_sealed_elem_base(
        &mut self,
        arr: BasicValueEnum<'ctx>,
        idx: BasicValueEnum<'ctx>,
        arr_ty: &Type,
    ) -> BasicValueEnum<'ctx> {
        let _ = arr_ty;
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let i8_ty = self.context.i8_type();
        if !arr.is_pointer_value() {
            return ptr_ty.const_null().into();
        }
        let arr_ptr = arr.into_pointer_value();
        let idx = if idx.is_int_value() {
            let iv = idx.into_int_value();
            if iv.get_type().get_bit_width() == 64 { iv } else { self.builder.int_s_extend(iv, i64_ty, "sarr_idx64") }
        } else {
            self.unbox_value(idx, &Type::Int64).into_int_value()
        };
        let field_at = |this: &mut Self, offset: u64| unsafe {
            this.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(offset, false)], "sarr_base_hdr")
        };
        let data_pp = field_at(self, 24);
        let data = self.builder.load(ptr_ty, data_pp, "sarr_data").into_pointer_value();
        let etag_p = field_at(self, 4);
        let etag = self.builder.load(i8_ty, etag_p, "sarr_etag").into_int_value();
        let is_fe = self.builder.int_compare(IntPredicate::EQ, etag, i8_ty.const_int(0xFE, false), "sarr_isfe");
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let fe_b = self.context.append_basic_block(llvm_fn, "sarr_base_fe");
        let fd_b = self.context.append_basic_block(llvm_fn, "sarr_base_fd");
        let done = self.context.append_basic_block(llvm_fn, "sarr_base");
        self.builder.conditional_branch(is_fe, fe_b, fd_b);

        self.builder.position_at_end(fe_b);
        let stride_p = field_at(self, 32);
        let stride = self.builder.load(self.context.i32_type(), stride_p, "sarr_fe_stride").into_int_value();
        let stride = self.builder.int_z_extend(stride, i64_ty, "sarr_fe_stride64");
        let offset = self.builder.int_mul(idx, stride, "sarr_fe_eoff");
        let fe = unsafe { self.builder.gep(i8_ty, data, &[offset], "sarr_fe_base") };
        self.builder.unconditional_branch(done);

        self.builder.position_at_end(fd_b);
        let offset = self.builder.int_mul(idx, i64_ty.const_int(8, false), "sarr_fd_soff");
        let slot = unsafe { self.builder.gep(i8_ty, data, &[offset], "sarr_fd_sp") };
        let record = self.builder.load(ptr_ty, slot, "sarr_fd_sptr").into_pointer_value();
        let header = i64_ty.const_int(Self::SEALED_HEADER, false);
        let fd = unsafe { self.builder.gep(i8_ty, record, &[header], "sarr_fd_base") };
        self.builder.unconditional_branch(done);

        self.builder.position_at_end(done);
        let phi = self.builder.phi(ptr_ty, "sarr_base_phi");
        phi.add_incoming(&[(&fe, fe_b), (&fd, fd_b)]);
        phi.as_basic_value()
    }

    fn bafg_is_numeric_scalar(ty: &Type) -> bool {
        matches!(ty, Type::Bool | Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::UInt8
            | Type::UInt16 | Type::UInt32 | Type::UInt64 | Type::Float32 | Type::Float64 | Type::IntLit(_))
    }

    /// Unbox a BORROWED field box for the fused boxed-array read (#331). A null box (missing field,
    /// non-record element) must not reach `lin_unbox_int32/float64/bool`, which dereference it: a
    /// numeric scalar result is zero / false there; pointer unboxes are already null-safe.
    fn bafg_unbox_null_safe(&mut self, tagged: BasicValueEnum<'ctx>, ty: &Type) -> BasicValueEnum<'ctx> {
        if !Self::bafg_is_numeric_scalar(ty) || !tagged.is_pointer_value() {
            return self.unbox_tagged_val_to_type(tagged, ty);
        }
        let zero: BasicValueEnum<'ctx> = match self.llvm_type(ty) {
            inkwell::types::BasicTypeEnum::IntType(t) => t.const_zero().into(),
            inkwell::types::BasicTypeEnum::FloatType(t) => t.const_zero().into(),
            _ => return self.unbox_tagged_val_to_type(tagged, ty),
        };
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let is_null = self.emit_tagged_is_null(tagged.into_pointer_value());
        let hit = self.context.append_basic_block(llvm_fn, "bafg_unbox");
        let mrg = self.context.append_basic_block(llvm_fn, "bafg_unbox_mrg");
        let pred = self.builder.get_insert_block().unwrap();
        self.builder.conditional_branch(is_null, mrg, hit);
        self.builder.position_at_end(hit);
        let v = self.unbox_tagged_val_to_type(tagged, ty);
        let hit_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(mrg);
        self.builder.position_at_end(mrg);
        let phi = self.builder.phi(v.get_type(), "bafg_unbox_phi");
        phi.add_incoming(&[(&zero, pred), (&v, hit_exit)]);
        phi.as_basic_value()
    }

    /// `arr[index][field]` for a BOXED `Object[]` whose element is a sealed/typed record stored as a
    /// heap `LinMap` (the boxed `Token[]` representation — a record with heap fields, NOT a packed
    /// sealed-scalar array). Reads the BORROWED element box via `lin_array_get` (a `*TaggedVal*`
    /// interior pointer — no fresh box alloc, no element release), unboxes to the raw `LinMap*`,
    /// does the SINGLE `lin_map_get_into` for `field`, then unboxes/coerces to `result_ty`. The
    /// returned value is BORROWED interior storage; the lowerer's `BoxedArrayFieldGet` registers `dst`
    /// owned and emits the `Retain` for an RC `result_ty`, matching the materialize-then-read path
    /// this replaces. This skips the generic `arr[i]` sealed PROJECTION (alloc + read every field +
    /// per-field retain + reload + release) paid per access in a hot parser loop.
    pub(crate) fn compile_ir_boxed_array_field_get(
        &mut self,
        arr: BasicValueEnum<'ctx>,
        idx: BasicValueEnum<'ctx>,
        field: &str,
        arr_ty: &Type,
        result_ty: &Type,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let _ = arr_ty;
        if !arr.is_pointer_value() {
            return ptr_ty.const_null().into();
        }
        // The array operand is the boxed array. It may be a raw `LinArray*` (a typed array local) or
        // a boxed `AnyVal` (TaggedVal*); array_get expects the raw `LinArray*`, so unbox a boxed array
        // first the same way the generic Index path does.
        let arr_raw = if Self::is_union_type(arr_ty) {
            self.builder.call(self.rt.unbox_ptr, &[arr.into()], "bafg_arr_unbox").try_as_basic_value().unwrap_basic()
        } else {
            arr
        };
        // idx → i64.
        let idx_i64 = if idx.is_int_value() {
            self.builder.int_s_extend_or_bit_cast(idx.into_int_value(), i64_ty, "bafg_idx")
        } else {
            self.unbox_value(idx, &Type::Int64).into_int_value()
        };
        // Borrowed element box (interior `*TaggedVal`); no fresh allocation, no release.
        let elem_box = self.tagged_array_slot(arr_raw, idx_i64);
        // Array elements of object type are TAG_MAP. Tag-dispatch to distinguish TAG_MAP from
        // other tags (null, scalars) and return Null for non-map elements.
        let inner_obj = self.builder.call(self.rt.unbox_ptr, &[elem_box.into()], "bafg_obj")
            .try_as_basic_value().unwrap_basic();
        let key_str = self.compile_string_lit(field).into_pointer_value();
        let i8_ty = self.context.i8_type();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let elem_tag = self.builder.call(self.rt.get_tag, &[elem_box.into()], "bafg_tag")
            .try_as_basic_value().unwrap_basic().into_int_value();
        let is_map_tag = self.builder.int_compare(
            inkwell::IntPredicate::EQ, elem_tag,
            i8_ty.const_int(lin_common::tags::TAG_MAP as u64, false), "bafg_is_map");
        let is_rec_tag = self.builder.int_compare(
            inkwell::IntPredicate::EQ, elem_tag,
            i8_ty.const_int(lin_common::tags::TAG_RECORD as u64, false), "bafg_is_rec");
        let map_bb = self.context.append_basic_block(llvm_fn, "bafg_map");
        let chk_rec_bb = self.context.append_basic_block(llvm_fn, "bafg_chk_rec");
        let rec_bb = self.context.append_basic_block(llvm_fn, "bafg_rec");
        let no_bb = self.context.append_basic_block(llvm_fn, "bafg_no");
        let merge_bb = self.context.append_basic_block(llvm_fn, "bafg_merge");
        self.builder.conditional_branch(is_map_tag, map_bb, chk_rec_bb);
        // TAG_MAP branch: use map_get (borrowed interior box), unbox to the field type.
        self.builder.position_at_end(map_bb);
        let map_tagged = self.emit_map_get(inner_obj, key_str, "bafg_mget")
            .try_as_basic_value().unwrap_basic();
        let map_val = self.bafg_unbox_null_safe(map_tagged, result_ty);
        let map_pred = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        // TAG_RECORD branch (#330): the element is a sealed struct (e.g. pushed from a typed record
        // value), not a LinMap. `lin_record_get_field` returns an OWNED box; unbox it and, for a heap
        // payload, drop the box again. The struct still holds the payload, so the result is BORROWED
        // exactly like the map arm (the lowerer fuses only scalar / String / Array fields here).
        self.builder.position_at_end(chk_rec_bb);
        self.builder.conditional_branch(is_rec_tag, rec_bb, no_bb);
        self.builder.position_at_end(rec_bb);
        let rec_val = if matches!(result_ty, Type::Float32 | Type::Float64) {
            let raw = self.builder.call(self.rt.record_read_f64, &[inner_obj.into(), key_str.into()], "bafg_rf64")
                .try_as_basic_value().unwrap_basic().into_float_value();
            if matches!(result_ty, Type::Float32) {
                self.builder.float_trunc(raw, self.context.f32_type(), "bafg_f32").into()
            } else {
                raw.into()
            }
        } else if Self::bafg_is_numeric_scalar(result_ty) {
            // Scalar field: unboxed read, no allocation, 0 for a missing field.
            let raw = self.builder.call(self.rt.record_read_i64, &[inner_obj.into(), key_str.into()], "bafg_ri64")
                .try_as_basic_value().unwrap_basic().into_int_value();
            self.i64_to_sealed_field_llvm(raw, result_ty)
        } else {
            let rec_get_fn = self.get_or_declare_fn("lin_record_get_field",
                ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
            let rec_box = self.builder.call(rec_get_fn, &[inner_obj.into(), key_str.into()], "bafg_recget")
                .try_as_basic_value().unwrap_basic();
            let v = self.bafg_unbox_null_safe(rec_box, result_ty);
            self.builder.call(self.rt.tagged_release, &[rec_box.into()], "");
            v
        };
        let rec_pred = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        // Anything else: Null.
        self.builder.position_at_end(no_bb);
        let no_val = self.bafg_unbox_null_safe(ptr_ty.const_null().into(), result_ty);
        let no_pred = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        // merge
        self.builder.position_at_end(merge_bb);
        let phi = self.builder.phi(map_val.get_type(), "bafg_phi");
        phi.add_incoming(&[(&map_val, map_pred), (&rec_val, rec_pred), (&no_val, no_pred)]);
        phi.as_basic_value()
    }

    pub(crate) fn compile_ir_field_get(&mut self, obj: BasicValueEnum<'ctx>, field: &str, obj_ty: &Type, result_ty: &Type, obj_repr: &lin_ir::repr::Repr) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        // UNBOXED SUM TYPE (Stage 2/3): a field read on a value that is physically a `SumNode`
        // (repr Packed(SumNode)) — emitted by the lowerer for a narrowed-variant scrutinee.
        // A RECURSIVE CHILD field is a const-offset `*SumNode` pointer load (borrowed interior);
        // a SCALAR field is a const-offset value load; a HEAP field (Stage 3) is a const-offset
        // pointer load + Retain (the lowerer already emits the Retain above). The variant offset
        // is resolved by field NAME — for recursive-child/scalar fields this is unambiguous (each
        // field has a unique name or consistent offset across variants), so `sum_ty` is used.
        // For HEAP fields, the lowerer passes the NARROWED variant type as `obj_ty` (an unsealed
        // Object) so we use that variant's payload for the exact offset rather than scanning all
        // variants — correct when the same field name appears in multiple variants at different
        // offsets (e.g. after heap-field slots shift the position of a shared trailing scalar).
        // Guard on the repr so a mis-seeded boxed value never reads at a raw payload offset.
        // PERFORMANCE.md § Nullable sums: a `S | Null`-labelled temp read as `S` / a variant (a carry class joined with a
        // nullable phi) is the same non-null `*SumNode` here.
        let sum_ptr_ty = obj_repr.sumnode_sum_ty().or_else(|| obj_repr.nullable_sumnode_sum_ty()).cloned();
        if let Some(sum_ty) = sum_ptr_ty.as_ref() {
            if obj.is_pointer_value() {
                // Heap-field direct read (Stage 3): obj_ty is the NARROWED variant Object
                // (sealed or not, passed by the lowerer to carry the correct variant payload
                // layout). Use its payload for the field offset so we get the variant-specific
                // position rather than scanning all variants (which gives the wrong offset when
                // the same field name appears in multiple variants at different positions due to
                // preceding heap-field slots). Fall back to the full-sum scan for non-narrowed
                // FieldGets (scalar/recursive-child reads where sum_ty is passed directly).
                if let Type::Object { fields: variant_fields, .. } = obj_ty {
                    let disc_key = Self::sum_type_discriminant(sum_ty).unwrap_or_default();
                    if variant_fields.contains_key(field) && field != disc_key {
                        let payload = Self::sumnode_variant_payload_fields(variant_fields, &disc_key);
                        let canon = Type::sum_canon(sum_ty);
                        let is_child = Self::sum_recursive_self_name(&canon)
                            .is_some_and(|n| Self::is_sum_recursive_child(&payload[field], &n));
                        if is_child {
                            return self.sumnode_child_load(obj, field, &payload);
                        }
                        return self.sumnode_field_get(obj, field, &payload, result_ty);
                    }
                }
                let sum_ty = sum_ty.clone();
                return self.sumnode_field_get_by_name(obj, field, &sum_ty, result_ty);
            }
            return ptr_ty.const_null().into();
        }
        // NULLABLE RECORD (Stage 3 Avenue B): the object is a raw sealed ptr that is guaranteed
        // non-null in the branch we are in (the IsType/null check guards the outer `if`). The
        // physical layout is identical to PackedStruct — delegate to sealed_field_get directly.
        if let Some(fields) = obj_repr.nullable_record_fields() {
            if !fields.contains_key(field) {
                return self.null_value_for(result_ty);
            }
            if obj.is_pointer_value() {
                let raw = self.sealed_field_get(obj, field, fields, result_ty);
                // Pure IntLit-union fields are stored as i32; box to TaggedVal*(TAG_INT32) so the
                // result matches the Union type callers expect (a heap pointer).
                if fields.get(field).map(|t| t.is_pure_int_lit_union()).unwrap_or(false) && raw.is_int_value() {
                    let i32v = self.builder.int_s_extend_or_bit_cast(raw.into_int_value(), self.context.i32_type(), "ilu_fg_i32");
                    return self.builder.call(self.rt.box_int32, &[i32v.into()], "ilu_fg_box").try_as_basic_value().unwrap_basic();
                }
                return raw;
            }
            return ptr_ty.const_null().into();
        }
        // STAGE 3: the packed-struct ASSUME is read from the object operand's repr (`func.repr`),
        // not re-derived from `obj_ty`. The representation-inference pass + verifier prove this
        // operand carries a real packed struct exactly where the old `sealed_scalar_fields(obj_ty)`
        // gate fired (oracle-proven byte identical). Constant-offset load is the win.
        if let Some(fields) = obj_repr.packed_struct_fields() {
            // A sealed record has EXACTLY its declared fields. A field NOT in the shape is
            // statically absent — `sealed_field_layout` would assert on it (compiler panic). Follow
            // the safe-access rule (§6.1: missing object key → Null), mirroring the boxed
            // `lin_map_get_into` missing-key → Null path: produce the Null result for `result_ty`.
            // (The IR lowerer already routes a statically-absent literal key to a Null const; this is
            // the codegen-side safety net for any other FieldGet that reaches here, e.g. destructure.)
            if !fields.contains_key(field) {
                return self.null_value_for(result_ty);
            }
            if obj.is_pointer_value() {
                let raw = self.sealed_field_get(obj, field, fields, result_ty);
                // Pure IntLit-union fields are stored as i32; box to TaggedVal*(TAG_INT32).
                if fields.get(field).map(|t| t.is_pure_int_lit_union()).unwrap_or(false) && raw.is_int_value() {
                    let i32v = self.builder.int_s_extend_or_bit_cast(raw.into_int_value(), self.context.i32_type(), "ilu_fg_i32");
                    return self.builder.call(self.rt.box_int32, &[i32v.into()], "ilu_fg_box").try_as_basic_value().unwrap_basic();
                }
                return raw;
            }
            return ptr_ty.const_null().into();
        }
        if obj.is_pointer_value() {
            // An AnyVal/union object arrives as a boxed TaggedVal* whose runtime value may be a
            // TAG_MAP or TAG_RECORD (e.g. a sealed record laundered through AnyVal, then read by a
            // `match has { "type": ... }` discriminant FieldGet). A blind `lin_map_get_into` on the
            // unboxed pointer treats a sealed struct as a LinMap and crashes (`find_slot_string`
            // on garbage). Delegate to the Index path, which tag-dispatches map/record exactly like
            // `obj[field]` does. The packed-struct / sumnode / nullable-record reprs were already
            // handled by the early returns above, so `obj_repr` here is the boxed dynamic case
            // those Index branches correctly skip.
            if Self::is_union_type(obj_ty) {
                let key_str = self.compile_string_lit(field);
                return self.compile_ir_index(obj, key_str, obj_ty, &Type::Str, result_ty, obj_repr, false);
            }
            // A value statically typed as a SEALED record but reaching here with a BOXED repr is a
            // `TaggedVal*` box wrapping the record — e.g. a `Record | Null` binding assigned a UNION
            // field-index result (`r["value"]`, which stays boxed by design), then null-narrowed and
            // field-read. A blind `map_get` on the box treats the TaggedVal (or the sealed struct it
            // wraps) as a LinMap → `find_slot_string` on garbage → segfault. Project the box to a
            // packed struct (the same boxed→sealed conversion the Index path uses for a sealed-record
            // result — it handles a TAG_RECORD or TAG_MAP source uniformly), read the field by const
            // offset, then release the temporary projection. The read value aliases the SOURCE box's
            // heap field (retained by the projection, and the source box outlives this read), so it
            // survives the projection release; the IR emits its own Retain on the dst for the caller.
            if let Some(fields) = Self::sealed_scalar_fields(obj_ty) {
                let fields = fields.clone();
                if !fields.contains_key(field) {
                    return self.null_value_for(result_ty);
                }
                if fields[field].is_read_from_boxed_record(result_ty) {
                    return self.boxed_record_field(obj, field, obj_ty, &fields, result_ty);
                }
                let projected = self.unbox_tagged_val_to_type(obj, obj_ty);
                if projected.is_pointer_value() {
                    let raw = self.sealed_field_get(projected, field, &fields, result_ty);
                    self.emit_sealed_release(projected, &fields);
                    // Pure IntLit-union fields are stored as i32; box to TaggedVal*(TAG_INT32) so the
                    // result matches the Union type callers expect (mirrors the packed branch).
                    if fields.get(field).map(|t| t.is_pure_int_lit_union()).unwrap_or(false) && raw.is_int_value() {
                        let i32v = self.builder.int_s_extend_or_bit_cast(raw.into_int_value(), self.context.i32_type(), "ilu_bfg_i32");
                        return self.builder.call(self.rt.box_int32, &[i32v.into()], "ilu_bfg_box").try_as_basic_value().unwrap_basic();
                    }
                    return raw;
                }
                return self.null_value_for(result_ty);
            }
            let key_str = self.compile_string_lit(field).into_pointer_value();
            // Stage 6b Phase 2: concrete (non-union) open-object container is a LinMap*; use map_get.
            let container = obj;
            let tagged = self.emit_map_get(container, key_str, "ir_fget_m").try_as_basic_value().unwrap_basic();
            // No string_release: `compile_string_lit` returns an interned, immortal
            // LinString (refcount == IMMORTAL_RC), so the release is a runtime no-op
            // — but still an emitted call, hit on every typed field read. Drop it.
            //
            // KEEP-PACKED-THROUGH-RECORD-FIELDS read-back: when the field's declared result type is a
            // sum type, the slot MAY hold a keep-packed `TaggedVal(TAG_SUMNODE)` (the BoxKeepSumnode
            // store — the interp cursor `{node,pos}["node"]` zero-copy path) OR a MATERIALIZED
            // `TAG_MAP` (the cross-thread / boundary / fallback path). Dispatch on the RUNTIME TAG so
            // both are correct WITHOUT a static store/read agreement: TAG_SUMNODE → unwrap the still-
            // packed `*SumNode` (+retain), zero copy; otherwise → project the boxed LinMap into a fresh
            // node (the historical path). This runtime-tag dispatch is what makes the optimization sound
            // (no asymmetric keep-packed/materialize decision). A `sum | Null` read is handled the same
            // — a null payload tags as TAG_NULL → the project/unwrap both yield a null node.
            if Self::sealed_array_elem(result_ty).is_some() {
                return self.read_sealed_array_slot_owned(tagged, result_ty);
            }
            self.unbox_tagged_val_to_type(tagged, result_ty)
        } else { ptr_ty.const_null().into() }
    }


    /// The field `field` of the boxed value `obj`, which is statically the record `obj_ty` and whose
    /// field type needs no conversion that allocates: a map is looked up, a record of this layout is
    /// loaded from, and anything else is converted to the layout first. The result is borrowed.
    fn boxed_record_field(
        &mut self,
        obj: BasicValueEnum<'ctx>,
        field: &str,
        obj_ty: &Type,
        fields: &indexmap::IndexMap<String, Type>,
        result_ty: &Type,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let map_bb = self.context.append_basic_block(llvm_fn, "brf_map");
        let other_bb = self.context.append_basic_block(llvm_fn, "brf_other");
        let record_bb = self.context.append_basic_block(llvm_fn, "brf_record");
        let load_bb = self.context.append_basic_block(llvm_fn, "brf_load");
        let convert_bb = self.context.append_basic_block(llvm_fn, "brf_convert");
        let merge_bb = self.context.append_basic_block(llvm_fn, "brf_merge");
        let tag = self.builder.call(self.rt.get_tag, &[obj.into()], "brf_tag").try_as_basic_value().unwrap_basic().into_int_value();
        let is_map = self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(lin_common::tags::TAG_MAP as u64, false), "brf_ismap");
        self.builder.conditional_branch(is_map, map_bb, other_bb);

        self.builder.position_at_end(map_bb);
        let map = self.builder.call(self.rt.unbox_ptr, &[obj.into()], "brf_mapp").try_as_basic_value().unwrap_basic();
        let key = self.compile_string_lit(field).into_pointer_value();
        let tagged = self.emit_map_get(map, key, "brf_get").try_as_basic_value().unwrap_basic();
        let from_map = self.unbox_tagged_val_to_type(tagged, &fields[field]);
        let map_end = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);

        self.builder.position_at_end(other_bb);
        let is_record = self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(lin_common::tags::TAG_RECORD as u64, false), "brf_isrec");
        self.builder.conditional_branch(is_record, record_bb, convert_bb);

        self.builder.position_at_end(record_bb);
        let record = self.builder.call(self.rt.unbox_ptr, &[obj.into()], "brf_recp").try_as_basic_value().unwrap_basic().into_pointer_value();
        let named_p = unsafe { self.builder.gep(i8_ty, record, &[i64_ty.const_int(16, false)], "brf_ndp") };
        let named = self.builder.load(ptr_ty, named_p, "brf_nd").into_pointer_value();
        let target = self.sealed_named_descriptor(fields);
        let same = self.builder.int_compare(
            IntPredicate::EQ,
            self.builder.ptr_to_int(named, i64_ty, "brf_nd_i"),
            self.builder.ptr_to_int(target, i64_ty, "brf_tnd_i"),
            "brf_same");
        self.builder.conditional_branch(same, load_bb, convert_bb);

        self.builder.position_at_end(load_bb);
        let from_record = self.sealed_field_get(record.into(), field, fields, result_ty);
        let load_end = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);

        self.builder.position_at_end(convert_bb);
        let projected = self.unbox_tagged_val_to_type(obj, obj_ty);
        let from_converted = self.sealed_field_get(projected, field, fields, result_ty);
        self.emit_sealed_release(projected, fields);
        let convert_end = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);

        self.builder.position_at_end(merge_bb);
        let phi = self.builder.phi(from_record.get_type(), "brf_value");
        phi.add_incoming(&[(&from_map, map_end), (&from_record, load_end), (&from_converted, convert_end)]);
        phi.as_basic_value()
    }

    /// Read a SEALED-RECORD-ARRAY field (`Pt[]`) out of a MAP-BACKED (boxed) object slot, returning an
    /// OWNED (+1) packed array. A literal-built object stores the still-packed `0xFD`/`0xFE` array
    /// there, but a `fromJson` / `is`-narrowed AnyVal value carries the TAGGED array of boxed maps (the
    /// decoder cannot build packed structs), and typed code then reads it at the packed stride (#265).
    /// Dispatch on the buffer's runtime `elem_tag`: packed -> retain the SAME buffer (+1); tagged ->
    /// rebuild a FRESH packed array (+1). The slot is NEVER mutated, so a shared / `frozen()` /
    /// cross-thread map stays read-only. The IR lowering registers the result owned (no extra retain).
    /// `tagged` is the borrowed slot `TaggedVal*` (or null -> null).
    pub(crate) fn read_sealed_array_slot_owned(
        &mut self,
        tagged: BasicValueEnum<'ctx>,
        result_ty: &Type,
    ) -> BasicValueEnum<'ctx> {
        if !tagged.is_pointer_value() {
            return tagged;
        }
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let entry_b = self.builder.get_insert_block().unwrap();
        let chk_b = self.context.append_basic_block(llvm_fn, "sarr_slot_chk");
        let etag_b = self.context.append_basic_block(llvm_fn, "sarr_slot_etag");
        let kp_b = self.context.append_basic_block(llvm_fn, "sarr_slot_kp");
        let rebuild_b = self.context.append_basic_block(llvm_fn, "sarr_slot_rebuild");
        let merge_b = self.context.append_basic_block(llvm_fn, "sarr_slot_merge");
        let tag = self.builder.call(self.rt.get_tag, &[tagged.into()], "sarr_slot_tag").try_as_basic_value().unwrap_basic().into_int_value();
        // Only a TAG_ARRAY slot is an array (a missing key / TAG_NULL reads as null).
        let is_arr = self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(TAG_ARRAY as u64, false), "sarr_slot_isarr");
        self.builder.conditional_branch(is_arr, chk_b, merge_b);
        self.builder.position_at_end(chk_b);
        let arr_raw = self.builder.call(self.rt.unbox_ptr, &[tagged.into()], "sarr_slot_unbox").try_as_basic_value().unwrap_basic().into_pointer_value();
        let arr_i = self.builder.ptr_to_int(arr_raw, i64_ty, "sarr_slot_p2i");
        let nn = self.builder.int_compare(IntPredicate::NE, arr_i, i64_ty.const_zero(), "sarr_slot_nn");
        self.builder.conditional_branch(nn, etag_b, merge_b);
        self.builder.position_at_end(etag_b);
        let etag_p = unsafe { self.builder.gep(i8_ty, arr_raw, &[i64_ty.const_int(4, false)], "sarr_slot_etagp") };
        let etag = self.builder.load(i8_ty, etag_p, "sarr_slot_etag").into_int_value();
        let is_fe = self.builder.int_compare(IntPredicate::EQ, etag, i8_ty.const_int(0xFE, false), "sarr_slot_fe");
        let is_fd = self.builder.int_compare(IntPredicate::EQ, etag, i8_ty.const_int(0xFD, false), "sarr_slot_fd");
        let packed = self.builder.or(is_fe, is_fd, "sarr_slot_packed");
        self.builder.conditional_branch(packed, kp_b, rebuild_b);
        self.builder.position_at_end(kp_b);
        self.emit_rc_retain_inline(arr_raw);
        let kp_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_b);
        self.builder.position_at_end(rebuild_b);
        let rebuilt = self.sealed_array_rebuild_from_boxed(arr_raw.into(), result_ty, false);
        let rebuild_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_b);
        self.builder.position_at_end(merge_b);
        let phi = self.builder.phi(ptr_ty, "sarr_slot_phi");
        let null_v = ptr_ty.const_null();
        phi.add_incoming(&[(&null_v, entry_b), (&null_v, chk_b), (&arr_raw, kp_exit), (&rebuilt, rebuild_exit)]);
        phi.as_basic_value()
    }

    /// Call `lin_map_get_int_into` with an entry-block stack slot for the rebuilt homogeneous
    /// value. Returns the BORROWED `*const TaggedVal` (null when absent); the slot is reused each time
    /// this site runs.
    /// The slot a lookup rebuilds the value of a one-kind map into: one per call site.
    fn map_get_out(&mut self, label: &str) -> inkwell::values::PointerValue<'ctx> {
        let tv_ty = self.context.struct_type(
            &[self.context.i8_type().array_type(8).into(), self.context.i64_type().into()], false);
        self.entry_block_alloca(tv_ty, &format!("{label}_out"))
    }

    fn emit_map_get_bytes(
        &mut self,
        container: impl inkwell::values::BasicValue<'ctx>,
        data_ptr: impl inkwell::values::BasicValue<'ctx>,
        key_len: inkwell::values::IntValue<'ctx>,
        label: &str,
    ) -> inkwell::values::CallSiteValue<'ctx> {
        let out = self.map_get_out(label);
        let args = [
            container.as_basic_value_enum().into(),
            data_ptr.as_basic_value_enum().into(),
            key_len.into(),
            out.into(),
        ];
        self.builder.call(self.rt.map_get_bytes_into, &args, label)
    }

    pub(crate) fn emit_map_get(
        &mut self,
        container: impl inkwell::values::BasicValue<'ctx>,
        key: impl inkwell::values::BasicValue<'ctx>,
        label: &str,
    ) -> inkwell::values::CallSiteValue<'ctx> {
        let out = self.map_get_out(label);
        let args = [container.as_basic_value_enum().into(), key.as_basic_value_enum().into(), out.into()];
        self.builder.call(self.rt.map_get_into, &args, label)
    }

    fn emit_map_get_int(
        &mut self,
        container: BasicValueEnum<'ctx>,
        i64_key: impl inkwell::values::BasicValue<'ctx>,
        label: &str,
    ) -> inkwell::values::CallSiteValue<'ctx> {
        let out = self.map_get_out(label);
        self.builder.call(self.rt.map_get_int_into, &[container.into(), i64_key.as_basic_value_enum().into(), out.into()], label)
    }

    /// Inline the FAST (hit) path of `lin_map_get_into` for string-keyed maps.
    ///
    /// Emits: the cached `lin_common::hash::hash_word` of `key_str` → probe the FIRST slot → on exact hit return the
    /// borrowed interior `*const TaggedVal`; on miss (hash==0) return null; on any other
    /// case (collision, unknown value_kind) fall back to the real `lin_map_get_into` call.
    ///
    /// Exactly mirrors the runtime semantics:
    ///   - Empty slot marker: `slot_hash == 0`
    ///   - Hash: the cached `lin_common::hash::hash_word` of the key bytes (ASCII state in bits 48-49, never 0)
    ///   - Key equality: a literal key is compared inline (length, then bytes); any other key is pointer-equal or `lin_string_eq`
    ///   - Return: for VKIND_MIXED an interior pointer to the 16-byte `TaggedVal` in the slot;
    ///     for homogeneous an entry-block-alloca `TaggedVal` built from `(value_kind_u8, payload)`.
    ///
    /// Only string-keyed maps (`key_kind == 0`) are inlined. Int-keyed maps are already direct
    /// calls to `lin_map_get_int_into` and are not the hot bucket. The fallback call preserves
    /// correctness for all other cases (collision, probe wrap-around, uninitialized map, etc.)
    /// so this is purely an optimistic fast path with no semantic risk.
    ///
    /// `map_ptr` must be a raw `LinMap*` (NOT a boxed `TaggedVal*`).
    /// `key_ptr` must be a raw `*LinString` (NOT a boxed `TaggedVal*`).
    pub(crate) fn inline_map_get_str(
        &mut self,
        map_ptr: BasicValueEnum<'ctx>,
        key_ptr: BasicValueEnum<'ctx>,
        label: &str,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();

        // VKIND_UNINIT = 0xFFFFFFFF, VKIND_MIXED = 0xFFFFFFFE
        let vkind_uninit: u64 = 0xFFFFFFFF;
        let vkind_mixed: u64 = 0xFFFFFFFE;

        let null_ptr: BasicValueEnum<'ctx> = ptr_ty.const_null().into();

        // ── Entry / early-exit guards ────────────────────────────────────────────────────────────
        // If map is null, slots is null, or len==0, fall back immediately.
        let map_ptr_v = map_ptr.into_pointer_value();
        let key_ptr_v = key_ptr.into_pointer_value();

        let map_p2i = self.builder.ptr_to_int(map_ptr_v, i64_ty, &format!("{label}_mp2i"));
        let is_null_map = self.builder.int_compare(IntPredicate::EQ, map_p2i, i64_ty.const_zero(), &format!("{label}_isnull"));

        let null_b = self.context.append_basic_block(llvm_fn, &format!("{label}_null"));
        let nn_b   = self.context.append_basic_block(llvm_fn, &format!("{label}_nn"));
        self.builder.conditional_branch(is_null_map, null_b, nn_b);

        self.builder.position_at_end(null_b);
        let null_fallback_b = self.context.append_basic_block(llvm_fn, &format!("{label}_fb0"));
        self.builder.unconditional_branch(null_fallback_b);

        self.builder.position_at_end(nn_b);
        // len @ offset 4
        let len_p = unsafe { self.builder.gep(i8_ty, map_ptr_v, &[i64_ty.const_int(4, false)], &format!("{label}_len_p")) };
        let len_v = self.builder.load(i32_ty, len_p, &format!("{label}_len")).into_int_value();
        let is_empty = self.builder.int_compare(IntPredicate::EQ, len_v, i32_ty.const_zero(), &format!("{label}_isempty"));

        // slots @ offset 16
        let slots_pp = unsafe { self.builder.gep(i8_ty, map_ptr_v, &[i64_ty.const_int(16, false)], &format!("{label}_slots_pp")) };
        let slots_v = self.builder.load(ptr_ty, slots_pp, &format!("{label}_slots")).into_pointer_value();
        let slots_p2i = self.builder.ptr_to_int(slots_v, i64_ty, &format!("{label}_sp2i"));
        let slots_null = self.builder.int_compare(IntPredicate::EQ, slots_p2i, i64_ty.const_zero(), &format!("{label}_slnull"));
        // key_kind @ offset 12: only STRING-keyed maps (`KEY_KIND_STRING == 0`) are probed inline. An
        // int-keyed map (SwissTable or the flat DENSE layout, whose `ctrl` is a presence BITMAP of
        // `cap/8` bytes, not `cap` control bytes) probed with a string key's hash reads `ctrl` out of
        // bounds (#256) — defer to the runtime `lin_map_get_into`, which handles every key kind.
        let kk_p = unsafe { self.builder.gep(i8_ty, map_ptr_v, &[i64_ty.const_int(12, false)], &format!("{label}_kk_p")) };
        let kk_v = self.builder.load(i32_ty, kk_p, &format!("{label}_kk")).into_int_value();
        let not_str_keyed = self.builder.int_compare(IntPredicate::NE, kk_v, i32_ty.const_zero(), &format!("{label}_notstr"));
        let need_fb_a = self.builder.or(is_empty, slots_null, &format!("{label}_fb_a"));
        let need_fallback_early = self.builder.or(need_fb_a, not_str_keyed, &format!("{label}_fb_early"));

        let guard_b  = self.context.append_basic_block(llvm_fn, &format!("{label}_guard"));
        let probe_b  = self.context.append_basic_block(llvm_fn, &format!("{label}_probe"));
        self.builder.conditional_branch(need_fallback_early, guard_b, probe_b);

        // Guard block: more fallback cases
        self.builder.position_at_end(guard_b);
        let fb1_b = self.context.append_basic_block(llvm_fn, &format!("{label}_fb1"));
        self.builder.unconditional_branch(fb1_b);

        // ── PROBE BLOCK — read map header fields ─────────────────────────────────────────────────
        self.builder.position_at_end(probe_b);

        // value_kind @ offset 36
        let vkind_p = unsafe { self.builder.gep(i8_ty, map_ptr_v, &[i64_ty.const_int(36, false)], &format!("{label}_vkind_p")) };
        let vkind_v = self.builder.load(i32_ty, vkind_p, &format!("{label}_vkind")).into_int_value();
        // Fallback for VKIND_UNINIT (should be unreachable given len>0, but safe)
        let vkind_i64 = self.builder.int_z_extend_or_bit_cast(vkind_v, i64_ty, &format!("{label}_vkind64"));
        let is_uninit = self.builder.int_compare(IntPredicate::EQ, vkind_i64, i64_ty.const_int(vkind_uninit, false), &format!("{label}_isuninit"));
        let probe2_b = self.context.append_basic_block(llvm_fn, &format!("{label}_probe2"));
        let fb2_b    = self.context.append_basic_block(llvm_fn, &format!("{label}_fb2"));
        self.builder.conditional_branch(is_uninit, fb2_b, probe2_b);

        // fb2 → join with other fallbacks
        self.builder.position_at_end(fb2_b);
        let fb3_b = self.context.append_basic_block(llvm_fn, &format!("{label}_fb3"));
        self.builder.unconditional_branch(fb3_b);

        // ── PROBE2 — compute stride, load cached hash from key ──────────────────────────────────
        // SwissTable layout: slots are (key:u64@+0, value@+8).
        // stride = VKIND_MIXED → 24, else → 16  (no hash stored in slot)
        self.builder.position_at_end(probe2_b);
        let is_mixed = self.builder.int_compare(IntPredicate::EQ, vkind_i64, i64_ty.const_int(vkind_mixed, false), &format!("{label}_ismixed"));
        let stride_v = self.builder.select(is_mixed, i64_ty.const_int(24, false), i64_ty.const_int(16, false), &format!("{label}_stride")).into_int_value();

        // LinString (STR-KEY layout): refcount@0, len@4, hash@8, data@16.
        // Load the precomputed `hash_word` directly from key.hash (offset 8).
        // If the hash field is zero (uncached heap string not yet probed), fall back to the
        // runtime lin_map_get_into call which will compute+cache the hash via hash_string_key.
        // All compile-time string literals (rodata globals emitted by compile_string_lit) have
        // their hash baked in at codegen time, so this fast path fires for all literal keys.
        let key_hash_p = unsafe { self.builder.gep(i8_ty, key_ptr_v, &[i64_ty.const_int(8, false)], &format!("{label}_khash_p")) };
        let h_cached = self.builder.load(i64_ty, key_hash_p, &format!("{label}_khash")).into_int_value();
        let hash_zero = self.builder.int_compare(IntPredicate::EQ, h_cached, i64_ty.const_zero(), &format!("{label}_hzero"));
        let hash_ok_b = self.context.append_basic_block(llvm_fn, &format!("{label}_hok"));
        let hash_miss_fb_b = self.context.append_basic_block(llvm_fn, &format!("{label}_hmfb"));
        self.builder.conditional_branch(hash_zero, hash_miss_fb_b, hash_ok_b);

        // hash_miss_fb_b: uncached key → fall back to runtime (it will compute+cache the hash)
        self.builder.position_at_end(hash_miss_fb_b);
        let fb_uncached_b = self.context.append_basic_block(llvm_fn, &format!("{label}_fbuc"));
        self.builder.unconditional_branch(fb_uncached_b);

        // hash_ok_b: hash is cached and nonzero — use it directly
        self.builder.position_at_end(hash_ok_b);
        let h_final = h_cached;

        // ── FIRST-SLOT PROBE (SwissTable ctrl-byte path) ─────────────────────────────────────────
        // ctrl @ offset 40, cap @ offset 8.
        // h2 = 0x80 | (hash >> 57). Probe ctrl[slot_idx] first (1 byte, cache-dense).
        let cap_p = unsafe { self.builder.gep(i8_ty, map_ptr_v, &[i64_ty.const_int(8, false)], &format!("{label}_cap_p")) };
        let cap_v = self.builder.load(i32_ty, cap_p, &format!("{label}_cap")).into_int_value();
        let cap_i64 = self.builder.int_z_extend_or_bit_cast(cap_v, i64_ty, &format!("{label}_cap64"));
        let mask_v = self.builder.int_sub(cap_i64, i64_ty.const_int(1, false), &format!("{label}_mask"));
        let slot_idx = self.builder.and(h_final, mask_v, &format!("{label}_sidx"));

        // Compute h2 = 0x80 | (h >> 57). We use i64 arithmetic then truncate to i8.
        let h_shifted = self.builder.right_shift(h_final, i64_ty.const_int(57, false), false, &format!("{label}_hsh"));
        let h2_64 = self.builder.or(h_shifted, i64_ty.const_int(0x80, false), &format!("{label}_h264"));
        let h2_val = self.builder.int_truncate_or_bit_cast(h2_64, i8_ty, &format!("{label}_h2"));

        // Load ctrl[slot_idx]: ctrl_pp @ map+40, load as ptr, then index by slot_idx.
        let ctrl_pp = unsafe { self.builder.gep(i8_ty, map_ptr_v, &[i64_ty.const_int(40, false)], &format!("{label}_ctrl_pp")) };
        let ctrl_v = self.builder.load(ptr_ty, ctrl_pp, &format!("{label}_ctrl")).into_pointer_value();
        // Check ctrl pointer is non-null (guard — normally redundant since we already checked slots, but defensive)
        let ctrl_p2i = self.builder.ptr_to_int(ctrl_v, i64_ty, &format!("{label}_cp2i"));
        let ctrl_null = self.builder.int_compare(IntPredicate::EQ, ctrl_p2i, i64_ty.const_zero(), &format!("{label}_cnull"));
        let ctrl_ok_b   = self.context.append_basic_block(llvm_fn, &format!("{label}_ctrlok"));
        let ctrl_null_b = self.context.append_basic_block(llvm_fn, &format!("{label}_ctrlnull"));
        self.builder.conditional_branch(ctrl_null, ctrl_null_b, ctrl_ok_b);

        self.builder.position_at_end(ctrl_null_b);
        let fb_ctrlnull_b = self.context.append_basic_block(llvm_fn, &format!("{label}_fbcn"));
        self.builder.unconditional_branch(fb_ctrlnull_b);

        self.builder.position_at_end(ctrl_ok_b);
        let ctrl_byte_p = unsafe { self.builder.gep(i8_ty, ctrl_v, &[slot_idx], &format!("{label}_cbp")) };
        let ctrl_byte = self.builder.load(i8_ty, ctrl_byte_p, &format!("{label}_cb")).into_int_value();

        // ctrl == 0x00 → empty → miss
        let cb_zero = self.builder.int_compare(IntPredicate::EQ, ctrl_byte, i8_ty.const_zero(), &format!("{label}_cbz"));
        let miss_b     = self.context.append_basic_block(llvm_fn, &format!("{label}_miss"));
        let chk_h2_b   = self.context.append_basic_block(llvm_fn, &format!("{label}_ckh2"));
        self.builder.conditional_branch(cb_zero, miss_b, chk_h2_b);

        // miss_b: emit null result
        self.builder.position_at_end(miss_b);
        let miss_done_b = self.context.append_basic_block(llvm_fn, &format!("{label}_missok"));
        self.builder.unconditional_branch(miss_done_b);

        // ── ctrl byte != 0: check h2 match ──────────────────────────────────────────────────────
        self.builder.position_at_end(chk_h2_b);
        let h2_match = self.builder.int_compare(IntPredicate::EQ, ctrl_byte, h2_val, &format!("{label}_h2m"));
        let key_eq_b  = self.context.append_basic_block(llvm_fn, &format!("{label}_keq"));
        let h2_miss_b = self.context.append_basic_block(llvm_fn, &format!("{label}_h2miss"));
        self.builder.conditional_branch(h2_match, key_eq_b, h2_miss_b);

        // h2_miss_b → fallback (ctrl byte occupied but h2 mismatch → collision, runtime probes further)
        self.builder.position_at_end(h2_miss_b);
        let fb4_b = self.context.append_basic_block(llvm_fn, &format!("{label}_fb4"));
        self.builder.unconditional_branch(fb4_b);

        // ── key_eq_b: h2 matched → load slot key and verify the key (inline for a literal, else pointer check then lin_string_eq) ─────────────────
        self.builder.position_at_end(key_eq_b);
        // slot_ptr = slots + slot_idx * stride  (SwissTable: key @ slot+0, value @ slot+8)
        let slot_off = self.builder.int_mul(slot_idx, stride_v, &format!("{label}_soff"));
        let slot_ptr = unsafe { self.builder.gep(i8_ty, slots_v, &[slot_off], &format!("{label}_slot")) };
        // slot_key_ptr = *(u64*)(slot_ptr + 0) reinterpreted as *LinString
        let slot_key_v = self.builder.load(ptr_ty, slot_ptr, &format!("{label}_sk")).into_pointer_value();
        let lit_bytes = self.str_literal_contents.borrow().get(&key_ptr_v).cloned();
        let str_eq_bool = if let Some(bytes) = lit_bytes {
            self.emit_string_eq_literal(slot_key_v, key_ptr_v, bytes.as_bytes())
        } else {
            let same_key = self.builder.int_compare(IntPredicate::EQ, slot_key_v, key_ptr_v, &format!("{label}_samek"));
            let seq_call_b = self.context.append_basic_block(llvm_fn, &format!("{label}_seqc"));
            let seq_join_b = self.context.append_basic_block(llvm_fn, &format!("{label}_seqj"));
            let seq_entry_b = self.builder.get_insert_block().unwrap();
            self.builder.conditional_branch(same_key, seq_join_b, seq_call_b);
            self.builder.position_at_end(seq_call_b);
            let str_eq_result = self.builder.call(self.rt.string_eq, &[key_ptr_v.into(), slot_key_v.into()], &format!("{label}_seq"))
                .try_as_basic_value().unwrap_basic().into_int_value();
            let called = self.builder.int_truncate_or_bit_cast(str_eq_result, self.context.bool_type(), &format!("{label}_seqb"));
            let seq_call_end_b = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(seq_join_b);
            self.builder.position_at_end(seq_join_b);
            let phi = self.builder.phi(self.context.bool_type(), &format!("{label}_seqp"));
            phi.add_incoming(&[(&self.context.bool_type().const_int(1, false), seq_entry_b), (&called, seq_call_end_b)]);
            phi.as_basic_value().into_int_value()
        };
        let hit_b      = self.context.append_basic_block(llvm_fn, &format!("{label}_hit"));
        let str_miss_b = self.context.append_basic_block(llvm_fn, &format!("{label}_smiss"));
        self.builder.conditional_branch(str_eq_bool, hit_b, str_miss_b);

        // str_miss_b → fallback (h2 false positive — different key with same h2; runtime probes further)
        self.builder.position_at_end(str_miss_b);
        let fb5_b = self.context.append_basic_block(llvm_fn, &format!("{label}_fb5"));
        self.builder.unconditional_branch(fb5_b);

        // ── hit_b: key matched → return the slot's TaggedVal ────────────────────────────────────
        // SwissTable: value region at slot+8. For MIXED: full TaggedVal (16 bytes). For homo: 8-byte payload.
        self.builder.position_at_end(hit_b);
        let tagged_ty = self.context.struct_type(&[i8_ty.into(), i8_ty.array_type(7).into(), i64_ty.into()], false);
        let scratch = self.entry_block_alloca(tagged_ty, &format!("{label}_tv"));

        let val_p = unsafe { self.builder.gep(i8_ty, slot_ptr, &[i64_ty.const_int(8, false)], &format!("{label}_valp")) };
        let hit_mixed_b  = self.context.append_basic_block(llvm_fn, &format!("{label}_hitmix"));
        let hit_homo_b   = self.context.append_basic_block(llvm_fn, &format!("{label}_hithom"));
        let hit_merge_b  = self.context.append_basic_block(llvm_fn, &format!("{label}_hitmrg"));
        self.builder.conditional_branch(is_mixed, hit_mixed_b, hit_homo_b);

        // MIXED: slot+8 IS a full TaggedVal — return pointer to it directly (interior pointer).
        self.builder.position_at_end(hit_mixed_b);
        let hitmix_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(hit_merge_b);

        // Homogeneous: slot+8 is an 8-byte payload; reconstruct {tag=vkind_u8, payload} into scratch.
        self.builder.position_at_end(hit_homo_b);
        let payload_v = self.builder.load(i64_ty, val_p, &format!("{label}_pl")).into_int_value();
        let tag_u8 = self.builder.int_truncate_or_bit_cast(vkind_v, i8_ty, &format!("{label}_tagb"));
        let tv_tag_p = self.builder.struct_gep(tagged_ty, scratch, 0, &format!("{label}_tvt"));
        self.builder.store(tv_tag_p, tag_u8);
        let tv_payload_p = self.builder.struct_gep(tagged_ty, scratch, 2, &format!("{label}_tvp"));
        self.builder.store(tv_payload_p, payload_v);
        let hithom_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(hit_merge_b);

        // hit_merge_b: phi the return pointer
        self.builder.position_at_end(hit_merge_b);
        let hit_ptr_phi = self.builder.phi(ptr_ty, &format!("{label}_hphi"));
        let scratch_bv: BasicValueEnum<'ctx> = scratch.into();
        hit_ptr_phi.add_incoming(&[(&val_p, hitmix_exit), (&scratch_bv, hithom_exit)]);
        let hit_result: BasicValueEnum<'ctx> = hit_ptr_phi.as_basic_value();
        let hit_done_b = self.context.append_basic_block(llvm_fn, &format!("{label}_hitok"));
        self.builder.unconditional_branch(hit_done_b);

        // ── Final merge ─────────────────────────────────────────────────────────────────────────
        let merge_b = self.context.append_basic_block(llvm_fn, &format!("{label}_mrg"));

        // miss path → null
        self.builder.position_at_end(miss_done_b);
        self.builder.unconditional_branch(merge_b);

        // hit path
        self.builder.position_at_end(hit_done_b);
        self.builder.unconditional_branch(merge_b);

        // ── Fallback blocks: merge all "call runtime" paths then branch to merge ────────────────
        let fallback_b = self.context.append_basic_block(llvm_fn, &format!("{label}_fb"));
        for stub in [null_fallback_b, fb1_b, fb3_b, fb4_b, fb5_b, fb_uncached_b, fb_ctrlnull_b] {
            self.builder.position_at_end(stub);
            self.builder.unconditional_branch(fallback_b);
        }
        self.builder.position_at_end(fallback_b);
        let rt_result = self.emit_map_get(map_ptr, key_ptr, &format!("{label}_fbget"))
            .try_as_basic_value().unwrap_basic();
        self.builder.unconditional_branch(merge_b);
        let fallback_exit = self.builder.get_insert_block().unwrap();

        self.builder.position_at_end(merge_b);
        let result_phi = self.builder.phi(ptr_ty, &format!("{label}_res"));
        result_phi.add_incoming(&[
            (&null_ptr, miss_done_b),
            (&hit_result, hit_done_b),
            (&rt_result, fallback_exit),
        ]);
        result_phi.as_basic_value()
    }

    /// Substring-key fusion: look up a string-keyed map by RAW BYTES (data_ptr + key_len)
    /// via `lin_map_get_bytes_into`, avoiding the heap allocation of a temporary `LinString`.
    /// Called when the key temp was proven to only escape as a map key (substr_map_fuse pass).
    /// Returns the borrowed `TaggedVal*` result (null on miss), same contract as `compile_ir_index`.
    pub(crate) fn emit_map_get_bytes_fused(
        &mut self,
        map_v: inkwell::values::BasicValueEnum<'ctx>,
        data_ptr: inkwell::values::BasicValueEnum<'ctx>,
        key_len: inkwell::values::IntValue<'ctx>,
        obj_ty: &lin_check::types::Type,
        result_ty: &lin_check::types::Type,
        check: Option<SliceCheck<'ctx>>,
    ) -> inkwell::values::BasicValueEnum<'ctx> {
        // Unbox the map pointer if needed (union container).
        let container = if Self::is_union_type(obj_ty) {
            self.builder.call(self.rt.unbox_ptr, &[map_v.into()], "kf_get_unbox").try_as_basic_value().unwrap_basic()
        } else {
            map_v
        };
        let tagged = self.emit_map_get_bytes(container, data_ptr, key_len, "kf_get").try_as_basic_value().unwrap_basic();
        if let Some(check) = check {
            self.check_slice_unless_found(check, tagged.into_pointer_value(), key_len);
        }
        if Self::is_union_type(result_ty) {
            tagged
        } else {
            self.unbox_tagged_val_to_type(tagged, result_ty)
        }
    }

    /// Substring-key fusion: upsert a string-keyed map by RAW BYTES (data_ptr + key_len)
    /// via `lin_map_set_bytes`. Only materialises a `LinString` when inserting a NEW key.
    /// RC contract mirrors `emit_map_set` exactly.
    pub(crate) fn emit_map_set_bytes_fused(
        &mut self,
        map_v: inkwell::values::BasicValueEnum<'ctx>,
        data_ptr: inkwell::values::BasicValueEnum<'ctx>,
        key_len: inkwell::values::IntValue<'ctx>,
        value: inkwell::values::BasicValueEnum<'ctx>,
        obj_ty: &lin_check::types::Type,
        val_ty: &lin_check::types::Type,
        val_repr: &lin_ir::repr::Repr,
    ) {
        // Unbox the map pointer if needed.
        let map_ptr = if Self::is_union_type(obj_ty) {
            self.builder.call(self.rt.unbox_ptr, &[map_v.into()], "kf_set_unbox").try_as_basic_value().unwrap_basic()
        } else {
            map_v
        };
        // Determine the map's element type from obj_ty.
        let elem_ty: lin_check::types::Type = match obj_ty {
            lin_check::types::Type::Map { value: v, .. } => (**v).clone(),
            lin_check::types::Type::Union(members) => {
                members.iter().find_map(|m| match m {
                    lin_check::types::Type::Map { value: v, .. } => Some((**v).clone()),
                    _ => None,
                }).unwrap_or(lin_check::types::Type::TypeVar(u32::MAX))
            }
            _ => lin_check::types::Type::TypeVar(u32::MAX),
        };
        // Box the value the same way emit_map_set does.
        if Self::is_flat_scalar(&elem_ty) {
            let coerced = if val_ty == &elem_ty {
                value
            } else {
                self.compile_ir_coerce(value, val_ty, &elem_ty)
            };
            let stack_tagged = self.build_tagged_val_alloca(&coerced, &elem_ty);
            self.map_write(self.rt.map_set_bytes,
                &[map_ptr.into(), data_ptr.into(), key_len.into(), stack_tagged.into()]);
            return;
        }
        let _ = val_repr;
        let val_is_fresh_box = !Self::is_union_type(val_ty);
        let val_tagged = if val_is_fresh_box {
            self.box_value(value, val_ty)
        } else {
            value
        };
        self.map_write_boxed(self.rt.map_set_bytes,
            &[map_ptr.into(), data_ptr.into(), key_len.into(), val_tagged.into()], val_is_fresh_box.then_some(val_tagged), false);
        if val_is_fresh_box && val_tagged.is_pointer_value() {
            self.builder.call(self.rt.tagged_release, &[val_tagged.into()], "");
        }
    }
}

/// The entry a fused Index left for its IndexSet.
#[derive(Clone, Copy)]
pub(crate) struct UpsertSlot<'ctx> {
    /// The slot, null when the runtime declined it. With `width_flag`, its value word instead.
    pub(crate) ptr: inkwell::values::PointerValue<'ctx>,
    /// For a `{ Int32: Int32 }` map, `lin_map_upsert_value_i32`'s flags: the second byte says the
    /// value word is 4 bytes.
    width_flag: Option<inkwell::values::PointerValue<'ctx>>,
}

/// The character-boundary check of a fused substring key, left for the lookup to make only when it
/// misses. A map's keys are UTF-8 and the source is, so a key found by a non-empty slice proves that
/// both its ends fall between characters.
#[derive(Clone, Copy)]
pub(crate) struct SliceCheck<'ctx> {
    pub(crate) string: inkwell::values::PointerValue<'ctx>,
    pub(crate) len: inkwell::values::IntValue<'ctx>,
    /// The offsets resolved into `0..=len`, in order.
    pub(crate) at: [inkwell::values::IntValue<'ctx>; 2],
    /// The offsets as the program gave them.
    pub(crate) asked: [inkwell::values::IntValue<'ctx>; 2],
}

/// The key of a fused get-set pair: raw substring bytes, or a `LinString*`.
#[derive(Clone, Copy)]
pub(crate) enum UpsertKey<'ctx> {
    Bytes(BasicValueEnum<'ctx>, inkwell::values::IntValue<'ctx>, Option<SliceCheck<'ctx>>),
    Str(BasicValueEnum<'ctx>),
    Int(inkwell::values::IntValue<'ctx>),
}
