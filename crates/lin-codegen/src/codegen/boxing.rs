use super::builder_ext::BuilderExt;
use inkwell::values::{
    BasicMetadataValueEnum, BasicValueEnum, PointerValue,
};
use inkwell::AddressSpace;

use lin_check::types::Type;
use super::Codegen;

impl<'ctx> Codegen<'ctx> {
    /// Box one argument into the uniform boxed closure-call ABI representation: a TaggedVal*
    /// (ptr). EVERY indirect/closure call passes its args this way, because every function
    /// value is stored as a boxed-ABI wrapper (`__cls_wrapb_*` / `__papp_*`) that declares all
    /// params `ptr` and unboxes each to its concrete type.
    ///
    /// An argument whose Lin type is already a union/AnyVal is itself a boxed `ptr` — passed
    /// through unchanged to avoid double-boxing. A concrete scalar / raw String*/Array*/Object*
    /// value is boxed. This keeps both ends of every indirect call agreeing on the all-ptr ABI
    /// regardless of which args the IR pre-boxed (the IR only boxes up to the value's *declared*
    /// param arity, e.g. one for an opaque `Function`, so extra args reach here unboxed — the
    /// wrapper-ABI bug).
    pub(crate) fn box_arg_for_closure_abi(
        &mut self,
        val: BasicMetadataValueEnum<'ctx>,
        arg_ty: &Type,
        param_ty: Option<&Type>,
    ) -> BasicValueEnum<'ctx> {
        let basic: BasicValueEnum<'ctx> = match val {
            BasicMetadataValueEnum::IntValue(v) => v.into(),
            BasicMetadataValueEnum::FloatValue(v) => v.into(),
            BasicMetadataValueEnum::PointerValue(v) => v.into(),
            BasicMetadataValueEnum::ArrayValue(v) => v.into(),
            BasicMetadataValueEnum::StructValue(v) => v.into(),
            BasicMetadataValueEnum::VectorValue(v) => v.into(),
            _ => self.context.ptr_type(AddressSpace::default()).const_null().into(),
        };
        // Already a boxed AnyVal/union value (a ptr) — pass through.
        if Self::is_union_type(arg_ty) {
            return basic;
        }
        // A packed record headed for a callee parameter of the SAME layout (the record itself or
        // its nullable form `P | Null`) is boxed by pointer (`TAG_RECORD`, a +1 on the struct) and
        // the wrapper reads it back through the same-descriptor alias. A parameter of a different
        // layout (a narrower or reordered record) gets the materialised map, which the wrapper
        // projects into a copy, as a direct call does. An argument already typed as a union or an
        // opaque `Function` argument arrives boxed and is passed through above.
        if let (Some(pt), true) = (param_ty, basic.is_pointer_value()) {
            if Self::sealed_scalar_fields(arg_ty).is_some() && self.same_slot_record_layout(arg_ty, pt) {
                return self.builder.call(self.rt.box_record, &[basic.into()], "box_arg_rec").try_as_basic_value().unwrap_basic();
            }
        }
        self.box_value(basic, arg_ty)
    }

    /// The declared type of parameter `i` of a function value's static type; `None` for an opaque
    /// `Function` (its params are placeholders).
    pub(crate) fn closure_param_ty(callee_ty: &Type, i: usize) -> Option<&Type> {
        match callee_ty {
            Type::Function { params, opaque: false, .. } => params.get(i),
            _ => None,
        }
    }

    /// The record behind a container slot type: the sealed record itself or the record of its nullable form
    /// (`R | Null`, a self-recursive `Named | Null`); `None` for any other slot.
    fn slot_record_fields(&self, slot_ty: &Type) -> Option<indexmap::IndexMap<String, Type>> {
        if let Some(f) = Self::sealed_fields(slot_ty) {
            return Some(f.clone());
        }
        // A recursive record names itself in its own fields, so its slots are typed by the name.
        if let Type::Named(n) = slot_ty {
            return self.named_records.get(n).cloned();
        }
        self.named_nullable_record(slot_ty).map(|(_, f)| f)
    }

    /// `val_ty` (a packed record) has EXACTLY the physical layout of the record behind `slot_ty` (the
    /// record itself or its nullable form), so it can be boxed by pointer and read back through the
    /// same-layout alias.
    pub(crate) fn same_slot_record_layout(&self, val_ty: &Type, slot_ty: &Type) -> bool {
        let Some(vf) = Self::sealed_fields(val_ty) else { return false };
        match self.slot_record_fields(slot_ty) {
            Some(sf) => Type::same_layout(vf, &sf),
            None => false,
        }
    }

    /// Box `val` for a DYNAMIC container slot whose declared element/value type is `slot_ty` (a typed
    /// map value), returning a box that owns its payload alone (a fresh +1 the caller releases).
    /// - A packed record of the slot record's exact layout (the record or its nullable form) is boxed BY
    ///   POINTER as `TAG_RECORD` (`lin_box_record`), so the container holds the very record (reference
    ///   semantics, #291) and reads it back through the same-layout alias.
    /// - A packed record of another layout (wider, or reordered) that has every slot field with an
    ///   identical type is projected into the slot layout first (a fresh struct: sharing with the source
    ///   is severed and the extra fields are dropped) and boxed by pointer the same way, so the read-back
    ///   aliases the slot's record instead of re-projecting a struct per read. Only exact field types
    ///   qualify; a record whose fields differ in type (a numeric widening, say) is not projected here.
    /// - Any other value (a record headed for a sum or an anonymous object slot, which read it back as a
    ///   map) keeps `box_value`.
    pub(crate) fn box_for_slot(&mut self, val: BasicValueEnum<'ctx>, val_ty: &Type, slot_ty: &Type) -> BasicValueEnum<'ctx> {
        if val.is_pointer_value()
            && Self::sealed_fields(val_ty).is_some()
            && self.same_slot_record_layout(val_ty, slot_ty)
        {
            return self.builder.call(self.rt.box_record, &[val.into()], "box_slot_rec").try_as_basic_value().unwrap_basic();
        }
        if val.is_pointer_value() {
            if let (Some(vf), Some(sf)) = (Self::sealed_scalar_fields(val_ty), self.slot_record_fields(slot_ty)) {
                if sf.iter().all(|(k, t)| vf.get(k) == Some(t)) {
                    let projected = self.sealed_project_from(val, val_ty, &sf);
                    let boxed = self.builder.call(self.rt.box_record, &[projected.into()], "box_slot_rec").try_as_basic_value().unwrap_basic();
                    self.emit_sealed_release(projected, &sf);
                    return boxed;
                }
            }
        }
        self.box_value(val, val_ty)
    }

    /// Repr-aware `box_value`. A `{ …sealed… } | Null` value has TWO physical forms that share one
    /// static type: a RAW nullable sealed-struct pointer (repr `Packed(NullableRecord)`: a sealed
    /// field read, a record literal, a param) or an already-boxed `TaggedVal*` (e.g. a union-index
    /// result, `Boxed`). The type alone cannot tell them apart, so the caller states the repr: when
    /// `raw_nullable_record` is true and `val` is a pointer it is boxed (null -> TAG_NULL, else a
    /// fresh TAG_RECORD +1 over a retained struct, see `box_value_yields_fresh_owned`); otherwise
    /// this is exactly `box_value` (an already-boxed value passes through unchanged).
    pub(crate) fn box_value_repr(&mut self, val: BasicValueEnum<'ctx>, val_ty: &Type, raw_nullable_record: bool) -> BasicValueEnum<'ctx> {
        if raw_nullable_record && val.is_pointer_value() && Self::nullable_sealed_record_type(val_ty).is_some() {
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            return self.box_nullable_record(val.into_pointer_value(), llvm_fn);
        }
        self.box_value(val, val_ty)
    }

    /// True when the intrinsic argument at `idx` is a RAW nullable sealed record (`R | Null` /
    /// `Named | Null`): a union TYPE whose value is a packed struct pointer, not a boxed TaggedVal.
    pub(crate) fn arg_is_raw_nullable_record(arg_reprs: &[lin_ir::repr::Repr], idx: usize) -> bool {
        matches!(arg_reprs.get(idx), Some(lin_ir::repr::Repr::Packed(lin_ir::repr::Layout::NullableRecord { .. })))
    }

    /// Box an argument for a runtime function that takes a `TaggedVal*`. An already-boxed union
    /// (AnyVal / a generic union / TypeVar / Named / Shared / Stream) passes through, but a sum type
    /// (`A | B | C` of records), its nullable form, and a raw nullable record (`raw_nr`) are unions
    /// by TYPE while their value is a RAW pointer (`*SumNode` / packed struct), so they must be boxed
    /// like any concrete value -- passing the raw pointer through made the runtime read a struct
    /// header as a `TaggedVal`.
    pub(crate) fn box_arg_for_runtime(&mut self, val: BasicValueEnum<'ctx>, ty: &Type, raw_nr: bool) -> BasicValueEnum<'ctx> {
        if raw_nr && val.is_pointer_value() {
            return self.box_value_repr(val, ty, true);
        }
        let raw_sum = Self::is_sum_type(ty) || Self::nullable_sum_type(ty).is_some();
        if Self::is_union_type(ty) && !(raw_sum && val.is_pointer_value()) {
            val
        } else {
            self.box_value(val, ty)
        }
    }

    /// `box_arg_for_runtime` for a value the runtime copies into another thread (or a `Shared`
    /// cell): a packed record is boxed by pointer as `TAG_RECORD`, which the copy and every reader
    /// take as it is, instead of being built into a map first.
    pub(crate) fn box_arg_for_transfer(&mut self, val: BasicValueEnum<'ctx>, ty: &Type, raw_nr: bool) -> BasicValueEnum<'ctx> {
        if !raw_nr && val.is_pointer_value() && Self::sealed_fields(ty).is_some() {
            return self.builder.call(self.rt.box_record, &[val.into()], "box_xfer_rec").try_as_basic_value().unwrap_basic();
        }
        self.box_arg_for_runtime(val, ty, raw_nr)
    }

    /// After a runtime call that takes its own copy or retained reference of a boxed argument
    /// (`shared`/`set`/`request`/`message` deep-copy; the stream constructors retain),
    /// reclaim the box `box_arg_for_runtime` created (the caller owns it; an already-boxed union
    /// argument was passed through and is untouched). A raw sum value was materialised into a fresh
    /// map owned by the box alone, so it is released in full. A scalar / string / array / function /
    /// map / unsealed object was boxed BORROWING its payload (`lin_box_map` takes no reference), so only the
    /// 16-byte shell is freed (cached small-int and
    /// bool boxes are immutable statics that `lin_tagged_free_box` skips). A value whose boxing yields
    /// a fresh owned payload (`box_value_yields_fresh_owned`, e.g. a sealed record materialised into
    /// a map) is released in full. Other kinds are left as they were.
    pub(crate) fn release_materialised_sum_box(&mut self, orig: BasicValueEnum<'ctx>, boxed: BasicValueEnum<'ctx>, ty: &Type, raw_nr: bool, repr: Option<&lin_ir::repr::Repr>) {
        if boxed == orig || !boxed.is_pointer_value() {
            return;
        }
        let raw_sum = Self::is_sum_type(ty) || Self::nullable_sum_type(ty).is_some();
        // A raw sum / nullable record was materialised or boxed over a retained struct into a box
        // that owns its payload alone: release it in full.
        if (raw_sum || raw_nr) && orig.is_pointer_value() {
            self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
            return;
        }
        // Only a value that really is a packed struct was materialised into a fresh map; a boxed-repr
        // value of the same static type is the caller's own map and must not be released here.
        if Self::box_value_yields_fresh_owned(ty) && repr.is_some_and(|r| r.packed_struct_fields().is_some()) {
            self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
            return;
        }
        let borrowing = matches!(
            ty,
            Type::Int8 | Type::Int16 | Type::Int32 | Type::IntLit(_)
                | Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::Int64 | Type::UInt64
                | Type::Float32 | Type::Float64 | Type::Bool
                | Type::Str | Type::StrLit(_)
                | Type::Array(_) | Type::FixedArray(_) | Type::Iterator(_) | Type::Function { .. } | Type::Map { .. } | Type::Object { .. }
        );
        if borrowing {
            let ptr_ty = self.context.ptr_type(AddressSpace::default());
            let f = self.get_or_declare_fn("lin_tagged_free_box", self.context.void_type().fn_type(&[ptr_ty.into()], false));
            self.builder.call(f, &[boxed.into()], "");
        }
    }

    /// A union-typed result whose VALUE is not a boxed `TaggedVal*` but a raw representation: a sum
    /// type or its nullable form (a raw `*SumNode`, PERFORMANCE.md § Nullable sums) or a nullable sealed record.
    pub(crate) fn raw_union_repr_result(ty: &Type) -> bool {
        Self::is_sum_type(ty) || Self::nullable_sum_type(ty).is_some() || Self::nullable_sealed_record_type(ty).is_some()
    }

    /// Finish a runtime call that returned an OWNED boxed `TaggedVal*` for a `raw_union_repr_result`
    /// type: project it into the raw representation (a fresh +1 node/struct, or null) and drop the box.
    pub(crate) fn finish_owned_union_box(&mut self, tagged: BasicValueEnum<'ctx>, ret_ty: &Type) -> BasicValueEnum<'ctx> {
        if Self::is_sum_type(ret_ty) {
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            // Null-safe: a null / TAG_NULL box projects to a null node instead of being read as a map.
            let node = self.project_nullable_sumnode(tagged, &Type::TypeVar(u32::MAX), ret_ty, llvm_fn);
            self.builder.call(self.rt.tagged_release, &[tagged.into()], "");
            node
        } else {
            self.finish_owned_box_result(tagged, ret_ty)
        }
    }

    /// The value of type `ret_ty` in the fresh owned box a copying runtime call returned.
    pub(crate) fn finish_copied_box(&mut self, tagged: BasicValueEnum<'ctx>, ret_ty: &Type) -> BasicValueEnum<'ctx> {
        if Self::raw_union_repr_result(ret_ty) {
            // An `R | Null` value is a raw nullable struct pointer: project it and drop the box.
            self.finish_owned_union_box(tagged, ret_ty)
        } else if !Self::is_union_type(ret_ty) && *ret_ty != Type::Null {
            // The unboxed value carries its own +1 (a sealed record is a fresh projection, an
            // unsealed object a retained map): reclaim the whole box for an object, else the shell.
            let v = self.unbox_tagged_val_to_type(tagged, ret_ty);
            if matches!(ret_ty, Type::Object { .. }) {
                self.builder.call(self.rt.tagged_release, &[tagged.into()], "");
            } else {
                self.free_indirect_ret_shell(tagged, ret_ty);
            }
            v
        } else {
            tagged
        }
    }

    /// Box a value into a tagged union pointer (TaggedVal*).
    /// For concrete types, allocates and fills a TaggedVal with the appropriate tag.
    /// For TypeVar, dispatches on the actual LLVM type (int/float/pointer) to pick the right box call.
    pub(crate) fn box_value(&mut self, val: BasicValueEnum<'ctx>, val_ty: &Type) -> BasicValueEnum<'ctx> {
        #[allow(unreachable_patterns)] // _ arm is a future-proof guard; currently exhaustive
        let ptr = match val_ty {
            Type::Null => self.builder.call(self.rt.box_null, &[], "boxnull")
                .try_as_basic_value().unwrap_basic(),
            Type::Bool => {
                let i8v = if val.is_int_value() {
                    // Bool is i1; zero-extend to i8 for lin_box_bool(i8).
                    self.builder.int_z_extend_or_bit_cast(val.into_int_value(), self.context.i8_type(), "btoi8").into()
                } else { val };
                self.builder.call(self.rt.box_bool, &[i8v.into()], "boxbool")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::Int8 | Type::Int16 | Type::Int32 | Type::IntLit(_) => {
                let i32v = self.builder.int_s_extend_or_bit_cast(val.into_int_value(), self.context.i32_type(), "toi32");
                self.builder.call(self.rt.box_int32, &[i32v.into()], "boxi32")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::UInt8 | Type::UInt16 | Type::UInt32 => {
                // Zero-extend to a (always-positive) i64 and box as TAG_INT64 so the value
                // reads back correctly: a u32 >= 2^31 would be a negative i32 if boxed as
                // TAG_INT32, breaking display/JSON/eq/cmp. The zero-extended i64 is positive.
                let i64v = self.builder.int_z_extend_or_bit_cast(val.into_int_value(), self.context.i64_type(), "tou64");
                self.builder.call(self.rt.box_int64, &[i64v.into()], "boxu_as_i64")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::Int64 => {
                let i64v = val.into_int_value();
                self.builder.call(self.rt.box_int64, &[i64v.into()], "boxi64")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::UInt64 => {
                // Box as TAG_UINT64 so the payload is read back unsigned (a u64 >= 2^63 would
                // be negative if read as i64).
                let i64v = val.into_int_value();
                self.builder.call(self.rt.box_uint64, &[i64v.into()], "boxu64")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::Float32 => {
                // Exact: TAG_FLOAT32 + f32 bits (display formats it at f32 precision).
                self.builder.call(self.rt.box_float32, &[val.into_float_value().into()], "boxf32")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::Float64 => {
                self.builder.call(self.rt.box_float64, &[val.into()], "boxf64")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::Str | Type::StrLit(_) => {
                self.builder.call(self.rt.box_str, &[val.into()], "boxstr")
                    .try_as_basic_value().unwrap_basic()
            }
            // A SEALED SCALAR RECORD is a packed struct, NOT a LinMap/LinObject — box_map would
            // treat its ptr as a LinMap header and corrupt. Materialize to a fresh LinMap first,
            // then box that as TAG_MAP. (This is the same conversion the Coerce(sealed → AnyVal)
            // boundary performs; it is the safety net for any path that boxes a sealed value
            // directly, e.g. heterogeneous array elements or closure args.)
            // NOTE (Stage 6a): the sealed→AnyVal Coerce path in compile_ir_coerce emits lin_box_record
            // DIRECTLY (bypassing this materialize path) when the target is a union/AnyVal slot.
            Type::Object { .. } if Self::sealed_scalar_fields(val_ty).is_some() => {
                let fields = Self::sealed_scalar_fields(val_ty).unwrap().clone();
                let obj = self.sealed_materialize_to_map(val, &fields);
                self.builder.call(self.rt.box_map, &[obj.into()], "boxsealed_map")
                    .try_as_basic_value().unwrap_basic()
            }
            // Phase 2: non-sealed open objects are now LinMap* — box with TAG_MAP.
            Type::Object { .. } => {
                self.builder.call(self.rt.box_map, &[val.into()], "boxmap_obj")
                    .try_as_basic_value().unwrap_basic()
            }
            // Typed index-signature map (`{ K: V }`, ADR-026 + numeric-key): box the LinMap* as TAG_MAP.
            Type::Map { .. } => {
                self.builder.call(self.rt.box_map, &[val.into()], "boxmap")
                    .try_as_basic_value().unwrap_basic()
            }
            // A SEALED-RECORD ARRAY (0xFD pointer-backed or 0xFE inline-packed) is boxed as a
            // TAG_ARRAY by storing the raw LinArray* pointer directly — the elem_tag field lets
            // runtime consumers (lin_array_get_tagged, lin_array_release, lin_tagged_release, etc.)
            // dispatch correctly without a prior O(n) materialise to a tagged Object[] copy.
            // Explicit materialise-before-box callers (intrinsics.rs ToString, arith.rs equality)
            // call sealed_array_to_tagged themselves and do NOT route through box_value.
            // The keep-packed container-store path (emit_map_set / compile_ir_box_keep_packed) also
            // bypasses box_value.
            Type::Array(_) if val.is_pointer_value() && Self::sealed_array_elem(val_ty).is_some() => {
                self.builder.call(self.rt.box_array, &[val.into()], "boxsarr")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::Array(_) if val.is_pointer_value() => {
                // Box the LinArray* directly (flat or tagged). The elem_tag field in LinArray
                // lets runtime functions (lin_array_get_tagged, lin_push_dyn, etc.) dispatch
                // correctly without needing a separate conversion copy.
                self.builder.call(self.rt.box_array, &[val.into()], "boxarr")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::Array(_) | Type::FixedArray(_) | Type::Iterator(_) => {
                // Iterator values have already been converted to tagged arrays by the intrinsic.
                self.builder.call(self.rt.box_array, &[val.into()], "boxarr")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::Function { .. } => {
                self.builder.call(self.rt.box_function, &[val.into()], "boxfn")
                    .try_as_basic_value().unwrap_basic()
            }
            // UNBOXED SUM TYPE (unboxed-sumtype Stage 3): a Stage-eligible sum type's value is
            // physically a `*SumNode`, NOT a `LinMap`. `box_value` is the GENERICALLY-DYNAMIC
            // boxing entry (toString / `==` / match-discriminator `map_get` / spread / closure
            // arg / a `sum|Null` param) — those consumers read the boxed value as a LinMap, so the
            // node MUST be MATERIALIZED to a real boxed `LinMap` here (Phase 2: sumnode materializes
            // to LinMap* — box as TAG_MAP; formerly TAG_OBJECT, which was a latent type-confusion bug:
            // the consumer walked a SumNode header as a LinObject → garbage discriminant / crash).
            // The keep-packed container-store boundary (Map value slot) does NOT route through
            // `box_value`; it stores a TAG_SUMNODE node directly so only the genuinely-dynamic
            // consumers pay the materialize.
            // Handle BEFORE the generic Union arm (a sum type IS a `Type::Union`).
            Type::Union(_) if Self::is_sum_type(val_ty) && val.is_pointer_value() => {
                self.box_sumnode_retained(val)
            }
            // PERFORMANCE.md § Nullable sums: a `S | Null` value (flattened or nested) is a raw nullable `*SumNode`: null
            // box, or a fresh materialized map box.
            Type::Union(_) if Self::nullable_sum_type(val_ty).is_some() && val.is_pointer_value() => {
                let sum_ty = Self::nullable_sum_type(val_ty).unwrap();
                let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                self.box_nullable_sumnode(val.into_pointer_value(), &sum_ty, llvm_fn)
            }
            // A self-recursive NAMED nullable record (`Tree | Null`, `Union([Named, Null])`): a raw
            // nullable packed-struct pointer (the type system's invariant: such a `Named` IS a sealed
            // record — `is_sealed_heap_field`). Box it as TAG_RECORD (null -> TAG_NULL) so every dynamic
            // consumer reads a real tag. ALWAYS a fresh +1 box over a RETAINED struct
            // (`box_value_yields_fresh_owned`); callers release with `lin_tagged_release`. Without
            // this the generic Union arm below returned the raw struct pointer verbatim.
            Type::Union(_) if Self::is_named_nullable_union(val_ty) => {
                assert!(
                    val.is_pointer_value(),
                    "ICE: box_value of Named-nullable record {val_ty:?} expects a nullable struct pointer, got {val:?}"
                );
                let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                self.box_nullable_record(val.into_pointer_value(), llvm_fn)
            }
            Type::Union(variants) => {
                // Pure IntLit-union: physical representation is i32 (not a heap pointer). Box as
                // TAG_INT32 so the result is a valid TaggedVal* for all dynamic consumers.
                if variants.iter().all(|v| matches!(v, Type::IntLit(_))) && !variants.is_empty() && val.is_int_value() {
                    let i32_ty = self.context.i32_type();
                    let i32v = self.builder.int_s_extend_or_bit_cast(val.into_int_value(), i32_ty, "ilu_bv_i32");
                    return self.builder.call(self.rt.box_int32, &[i32v.into()], "ilu_bv_box")
                        .try_as_basic_value().unwrap_basic();
                }
                // Every other union value is already a tagged box.
                val
            }
            Type::TypeVar(_) => {
                // TypeVar value — box by actual LLVM type.
                if val.is_int_value() {
                    let iv = val.into_int_value();
                    let i32_ty = self.context.i32_type();
                    let i64_ty = self.context.i64_type();
                    let bit_width = iv.get_type().get_bit_width();
                    if bit_width <= 32 {
                        let i32v = self.builder.int_s_extend_or_bit_cast(iv, i32_ty, "tvi32");
                        self.builder.call(self.rt.box_int32, &[i32v.into()], "tvboxi32")
                            .try_as_basic_value().unwrap_basic()
                    } else {
                        let i64v = self.builder.int_s_extend_or_bit_cast(iv, i64_ty, "tvi64");
                        self.builder.call(self.rt.box_int64, &[i64v.into()], "tvboxi64")
                            .try_as_basic_value().unwrap_basic()
                    }
                } else if val.is_float_value() {
                    let fv = val.into_float_value();
                    if fv.get_type() == self.context.f32_type() {
                        self.builder.call(self.rt.box_float32, &[fv.into()], "tvboxf32")
                            .try_as_basic_value().unwrap_basic()
                    } else {
                    let f64_ty = self.context.f64_type();
                    let f64v = self.builder.float_ext(fv, f64_ty, "tvf64");
                    self.builder.call(self.rt.box_float64, &[f64v.into()], "tvboxf64")
                        .try_as_basic_value().unwrap_basic()
                    }
                } else {
                    val
                }
            }
            // Opaque handle types whose runtime value is already a boxed TaggedVal* — pass through
            // unchanged. is_union_type() returns true for all of these, so call sites that guard
            // with is_union_type() never reach here; the pass-through is the safety net for any
            // site that doesn't guard.
            Type::Shared(_) | Type::Stream(_) | Type::Promise(_) | Type::Opaque(..)
            | Type::Named(_) | Type::Never => val,
            // Any Type variant that reaches here was not expected to be boxed. In a release build
            // the old fall-through behaviour is preserved (return val unchanged) so existing
            // behaviour is not regressed; in debug/test builds this fires as a panic so the corpus
            // gate catches the unhandled case immediately rather than silently miscompiling.
            _ => {
                debug_assert!(false, "box_value: unhandled type {val_ty:?} — add an explicit arm");
                val
            }
        };
        ptr
    }

    /// A static type whose runtime value may be any boxed value: `AnyVal`, an unresolved type variable
    /// (after monomorphisation, a dynamic box), or a union with such a member (`AnyVal | Int32`). A
    /// conversion out of one to a concrete type is checked (ADR-009); a narrowing out of an ordinary
    /// union is not, because the checker proved the member.
    pub(crate) fn is_dynamic_source(ty: &Type) -> bool {
        match ty {
            Type::TypeVar(_) => true,
            Type::Union(ms) => ms.iter().any(|m| matches!(m, Type::TypeVar(_))),
            _ => false,
        }
    }

    /// The runtime kinds (`ANYVAL_KIND_*` in lin-runtime) a union target's members accept (kind only: an integer
    /// member does not check width or literal value, unlike the single-target check), or `None` when a member's
    /// kind cannot be told from a box (a dynamic, named, opaque or otherwise unresolved member), in which case the
    /// union is not checked.
    /// The box tags (as a bit set over tag values, bit 0 = a null box) accepted by a union whose members' kinds are
    /// `kinds` (`union_kind_mask`). A tag with no kind of its own (handle, promise, stream, ...) is accepted, as the
    /// runtime check does.
    fn accepted_tag_set(kinds: i64) -> u32 {
        use lin_common::tags::*;
        let mut set = 0u32;
        let mut add = |tags: &[u8]| tags.iter().for_each(|t| set |= 1 << t);
        let ints = [TAG_INT8, TAG_INT16, TAG_INT32, TAG_INT64, TAG_UINT8, TAG_UINT16, TAG_UINT32, TAG_UINT64];
        if kinds & 1 != 0 { add(&[TAG_NULL]); }
        if kinds & 2 != 0 { add(&[TAG_BOOL]); }
        if kinds & 4 != 0 { add(&ints); }
        if kinds & 8 != 0 { add(&[TAG_FLOAT32, TAG_FLOAT64]); add(&ints); }
        if kinds & 16 != 0 { add(&[TAG_STR]); }
        if kinds & 32 != 0 { add(&[TAG_ARRAY]); }
        if kinds & 64 != 0 { add(&[TAG_OBJECT, TAG_MAP, TAG_RECORD, TAG_SUMNODE]); }
        if kinds & 128 != 0 { add(&[TAG_FUNCTION]); }
        let classified = [TAG_NULL, TAG_BOOL, TAG_FLOAT32, TAG_FLOAT64, TAG_STR, TAG_ARRAY, TAG_OBJECT, TAG_MAP, TAG_RECORD, TAG_SUMNODE, TAG_FUNCTION];
        for t in 0u8..32 {
            if !classified.contains(&t) && !ints.contains(&t) {
                set |= 1 << t;
            }
        }
        set
    }

    fn union_kind_mask(members: &[Type]) -> Option<i64> {
        let mut mask = 0i64;
        for m in members {
            mask |= match m {
                Type::Null => 1,
                Type::Bool => 2,
                Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::UInt64 | Type::IntLit(_) => 4,
                Type::Float32 | Type::Float64 => 8 | 4,
                Type::Str | Type::StrLit(_) => 16,
                Type::Array(_) | Type::FixedArray(_) => 32,
                Type::Map { key, .. } if matches!(**key, Type::TypeVar(_)) => return None,
                Type::Object { .. } | Type::Map { .. } => 64,
                Type::Function { .. } => 128,
                _ => return None,
            };
        }
        Some(mask)
    }

    /// The integer `to_ty` of the boxed `AnyVal` `val`, which may hold a whole float.
    pub(crate) fn emit_anyval_whole_int(&mut self, val: BasicValueEnum<'ctx>, to_ty: &Type) -> BasicValueEnum<'ctx> {
        let (kind, width) = match to_ty {
            Type::Int8 => (0, self.context.i8_type()),
            Type::Int16 => (1, self.context.i16_type()),
            Type::Int32 => (2, self.context.i32_type()),
            Type::Int64 => (3, self.context.i64_type()),
            Type::UInt8 => (4, self.context.i8_type()),
            Type::UInt16 => (5, self.context.i16_type()),
            Type::UInt32 => (6, self.context.i32_type()),
            _ => (7, self.context.i64_type()),
        };
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let f = self.get_or_declare_fn("lin_anyval_whole_int", i64_ty.fn_type(&[ptr_ty.into(), i32_ty.into(), ptr_ty.into()], false));
        let name = self.compile_string_lit(&to_ty.to_string());
        let wide = self
            .builder
            .build_call(f, &[val.into(), i32_ty.const_int(kind, false).into(), name.into()], "av_whole")
            .unwrap()
            .try_as_basic_value()
            .unwrap_basic()
            .into_int_value();
        if width.get_bit_width() == 64 {
            wide.into()
        } else {
            self.builder.build_int_truncate(wide, width, "av_narrow").unwrap().into()
        }
    }

    /// The checked `AnyVal` -> concrete boundary (ADR-009, #536): before a boxed `AnyVal` value is
    /// unboxed / projected into a slot of the concrete type `to_ty`, test that its runtime kind
    /// matches. The target's primary tag is tested inline; any other tag calls the cold
    /// `lin_anyval_expect`, which accepts the other valid encodings (an integer of another width that
    /// fits, any number for a float, a packed record for an object) and otherwise raises a runtime
    /// fault. Targets whose representation is the box itself (unions, generics, handles) and `Null`
    /// (a discarded value) are not checked: nothing is reinterpreted there.
    pub(crate) fn emit_anyval_expect(&mut self, val: BasicValueEnum<'ctx>, to_ty: &Type) {
        use lin_common::tags::*;
        if !val.is_pointer_value() {
            return;
        }
        // A string literal or a union of string literals (and `Null`): compared inline against the
        // literals; the cold call only raises the fault.
        let str_lits: Option<(Vec<&str>, bool)> = match to_ty {
            Type::StrLit(l) => Some((vec![l.as_str()], false)),
            Type::Union(ms)
                if ms.iter().any(|m| matches!(m, Type::StrLit(_)))
                    && ms.iter().all(|m| matches!(m, Type::StrLit(_) | Type::Null)) =>
            {
                Some((
                    ms.iter()
                        .filter_map(|m| match m {
                            Type::StrLit(l) => Some(l.as_str()),
                            _ => None,
                        })
                        .collect(),
                    ms.iter().any(|m| matches!(m, Type::Null)),
                ))
            }
            _ => None,
        };
        // (expect code, inline primary tag; `None` = always take the runtime check)
        let (expect, primary): (u32, Option<u8>) = if str_lits.is_some() {
            (16, None)
        } else {
            match to_ty {
            Type::Int8 => (0, Some(TAG_INT8)),
            Type::Int16 => (1, Some(TAG_INT16)),
            Type::Int32 => (2, Some(TAG_INT32)),
            Type::Int64 => (3, Some(TAG_INT64)),
            Type::UInt8 => (4, Some(TAG_UINT8)),
            Type::UInt16 => (5, Some(TAG_UINT16)),
            Type::UInt32 => (6, Some(TAG_UINT32)),
            Type::UInt64 => (7, Some(TAG_UINT64)),
            Type::IntLit(_) => (8, None),
            Type::Float32 => (9, Some(TAG_FLOAT32)),
            Type::Float64 => (9, Some(TAG_FLOAT64)),
            Type::Bool => (10, Some(TAG_BOOL)),
            Type::Str => (11, Some(TAG_STR)),
            Type::StrLit(_) => (16, None),
            Type::Array(_) | Type::FixedArray(_) => (12, Some(TAG_ARRAY)),
            // A map with a type-variable key is the tag-aware `keys`/`values`/`entries` bridge
            // (ADR-026): a non-object reads as empty there, so it is not a kind error.
            Type::Map { key, .. } if matches!(**key, Type::TypeVar(_)) => return,
            Type::Object { .. } | Type::Map { .. } => (13, Some(TAG_MAP)),
            Type::Function { .. } => (14, Some(TAG_FUNCTION)),
            // A union of records only tells "is an object" from the box, and the conversion into a record or sum
            // representation reads the discriminant itself, so only unions with other kinds are checked.
            Type::Union(members) => match Self::union_kind_mask(members) {
                Some(mask) if mask != 64 => (15, None),
                _ => return,
            },
            _ => return,
            }
        };
        let union_tags = match to_ty {
            Type::Union(members) => Self::union_kind_mask(members).map(Self::accepted_tag_set),
            _ => None,
        };
        let lit = match to_ty {
            Type::IntLit(n) => *n,
            Type::Union(members) => Self::union_kind_mask(members).unwrap_or(0),
            _ => 0,
        };
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let slow_bb = self.context.append_basic_block(llvm_fn, "av_expect_slow");
        let ok_bb = self.context.append_basic_block(llvm_fn, "av_expect_ok");
        if let Some((lits, null_ok)) = &str_lits {
            // Null and non-string boxes go to the fault; a string is compared with each literal.
            let p = val.into_pointer_value();
            let load_bb = self.context.append_basic_block(llvm_fn, "av_expect_tag");
            let str_bb = self.context.append_basic_block(llvm_fn, "av_expect_str");
            let is_null = self.builder.build_is_null(p, "av_isnull").unwrap();
            let null_target = if *null_ok { ok_bb } else { slow_bb };
            let br = self.builder.conditional_branch(is_null, null_target, load_bb);
            self.set_branch_weights(br, 1, 2000);
            self.builder.position_at_end(load_bb);
            let t = self.builder.build_load(i8_ty, p, "av_tag").unwrap().into_int_value();
            let hit = self.builder.int_compare(inkwell::IntPredicate::EQ, t, i8_ty.const_int(TAG_STR as u64, false), "av_hit");
            if *null_ok {
                let not_str_bb = self.context.append_basic_block(llvm_fn, "av_expect_notstr");
                let br = self.builder.conditional_branch(hit, str_bb, not_str_bb);
                self.set_branch_weights(br, 2000, 1);
                self.builder.position_at_end(not_str_bb);
                let is_null_tag = self.builder.int_compare(inkwell::IntPredicate::EQ, t, i8_ty.const_int(TAG_NULL as u64, false), "av_nulltag");
                self.builder.conditional_branch(is_null_tag, ok_bb, slow_bb);
            } else {
                let br = self.builder.conditional_branch(hit, str_bb, slow_bb);
                self.set_branch_weights(br, 2000, 1);
            }
            self.builder.position_at_end(str_bb);
            let payload_ptr = unsafe { self.builder.gep(i8_ty, p, &[i32_ty.const_int(8, false)], "av_payload") };
            let sp = self.builder.build_load(ptr_ty, payload_ptr, "av_str").unwrap().into_pointer_value();
            for (i, l) in lits.iter().enumerate() {
                let lit_ptr = self.compile_string_lit(l).into_pointer_value();
                let eq = self.emit_string_eq_literal(sp, lit_ptr, l.as_bytes());
                let next = if i + 1 == lits.len() {
                    slow_bb
                } else {
                    self.context.append_basic_block(llvm_fn, "av_expect_next")
                };
                self.builder.conditional_branch(eq, ok_bb, next);
                if i + 1 < lits.len() {
                    self.builder.position_at_end(next);
                }
            }
        } else {
        match primary {
            Some(tag) => {
                // The hot path is call-free: a null test and an inline load of the box's tag byte
                // (`TaggedVal.tag`, offset 0; a null box is `Null`, which no primary tag equals). A
                // miss goes to the cold out-of-line check, weighted as unlikely.
                let p = val.into_pointer_value();
                let load_bb = self.context.append_basic_block(llvm_fn, "av_expect_tag");
                let is_null = self.builder.build_is_null(p, "av_isnull").unwrap();
                let br = self.builder.conditional_branch(is_null, slow_bb, load_bb);
                self.set_branch_weights(br, 1, 2000);
                self.builder.position_at_end(load_bb);
                let t = self.builder.build_load(i8_ty, p, "av_tag").unwrap().into_int_value();
                let hit = self.builder.int_compare(inkwell::IntPredicate::EQ, t, i8_ty.const_int(tag as u64, false), "av_hit");
                let br = self.builder.conditional_branch(hit, ok_bb, slow_bb);
                self.set_branch_weights(br, 2000, 1);
            }
            None => match union_tags {
                // A union target: the box's tag is tested inline against the set of tags its members accept
                // (a null box is `Null`); only a miss takes the cold check, which raises the fault.
                Some(accepted) => {
                    let p = val.into_pointer_value();
                    let load_bb = self.context.append_basic_block(llvm_fn, "av_expect_tag");
                    let is_null = self.builder.build_is_null(p, "av_isnull").unwrap();
                    let null_target = if accepted & 1 != 0 { ok_bb } else { slow_bb };
                    let br = self.builder.conditional_branch(is_null, null_target, load_bb);
                    self.set_branch_weights(br, 1, 2000);
                    self.builder.position_at_end(load_bb);
                    let t = self.builder.build_load(i8_ty, p, "av_tag").unwrap().into_int_value();
                    let t32 = self.builder.build_int_z_extend(t, i32_ty, "av_tag32").unwrap();
                    let bit = self.builder.build_left_shift(i32_ty.const_int(1, false), t32, "av_bit").unwrap();
                    let hit = self.builder.build_and(bit, i32_ty.const_int(accepted as u64, false), "av_tagok").unwrap();
                    let hit = self.builder.int_compare(inkwell::IntPredicate::NE, hit, i32_ty.const_zero(), "av_hit");
                    let br = self.builder.conditional_branch(hit, ok_bb, slow_bb);
                    self.set_branch_weights(br, 2000, 1);
                }
                None => {
                    self.builder.unconditional_branch(slow_bb);
                }
            },
        }
        }
        self.builder.position_at_end(slow_bb);
        let f = match self.module.get_function("lin_anyval_expect") {
            Some(f) => f,
            None => {
                let f = self.get_or_declare_fn(
                    "lin_anyval_expect",
                    self.context.void_type().fn_type(&[ptr_ty.into(), i32_ty.into(), i64_ty.into(), ptr_ty.into()], false),
                );
                let cold = inkwell::attributes::Attribute::get_named_enum_kind_id("cold");
                f.add_attribute(inkwell::attributes::AttributeLoc::Function, self.context.create_enum_attribute(cold, 0));
                // `memory(argmem: read, inaccessiblemem: readwrite, errnomem: readwrite, other: read)`
                // (LLVM 22's packing: 2 bits each for argmem, inaccessiblemem, errnomem, other = 1 | 3<<2 |
                // 3<<4 | 1<<6). It reads the box and what it points to and never writes memory
                // the generated module can see: on a kind mismatch it prints and exits, or unwinds to a
                // runtime `catch_fault` (allocator, IO and panic state are all runtime-internal). Without
                // it the cold call clobbers every global and heap load around the hot path, which cost
                // ~5% on cmp_dijkstra. Not `willreturn` (it may exit), so it is never deleted.
                let mem = inkwell::attributes::Attribute::get_named_enum_kind_id("memory");
                if mem != 0 {
                    f.add_attribute(inkwell::attributes::AttributeLoc::Function, self.context.create_enum_attribute(mem, 125));
                }
                f
            }
        };
        let name = self.compile_string_lit(&to_ty.to_string());
        let lit_val = i64_ty.const_int(lit as u64, true);
        self.builder.call(
            f,
            &[val.into(), i32_ty.const_int(expect as u64, false).into(), lit_val.into(), name.into()],
            "",
        );
        self.builder.unconditional_branch(ok_bb);
        self.builder.position_at_end(ok_bb);
    }

    /// Attach `!prof !{"branch_weights", then, else}` to a conditional branch (a cold edge is weighted
    /// down so LLVM lays its block out of line).
    pub(crate) fn set_branch_weights(&self, br: inkwell::values::InstructionValue<'ctx>, then_w: u32, else_w: u32) {
        let i32_ty = self.context.i32_type();
        let md = self.context.metadata_node(&[
            self.context.metadata_string("branch_weights").into(),
            i32_ty.const_int(then_w as u64, false).into(),
            i32_ty.const_int(else_w as u64, false).into(),
        ]);
        let _ = br.set_metadata(md, self.context.get_kind_id("prof"));
    }

    /// `v[i]` on a dynamically typed box (`lin_union_get_int`'s contract: an OWNED +1 box, null =
    /// `Null`), with the common case inline: a non-null `TAG_ARRAY` box and a non-negative index go
    /// straight to `lin_array_get_tagged` on the payload (exactly what `lin_union_get_int` does for that
    /// case, minus its call). A null box, another kind or a negative index takes the cold
    /// `lin_union_get_int` (map / record lookup, `Null`, or the negative-index fault).
    pub(crate) fn emit_union_get_int(&mut self, obj: BasicValueEnum<'ctx>, idx: inkwell::values::IntValue<'ctx>, name: &str) -> BasicValueEnum<'ctx> {
        use lin_common::tags::TAG_ARRAY;
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let idx = if idx.get_type().get_bit_width() == 64 { idx } else { self.builder.int_s_extend_or_bit_cast(idx, i64_ty, "ugi_idx") };
        let slow_fn = self.get_or_declare_fn("lin_union_get_int", ptr_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
        if !obj.is_pointer_value() {
            return self.builder.call(slow_fn, &[obj.into(), idx.into()], name).try_as_basic_value().unwrap_basic();
        }
        let get_tagged = self.get_or_declare_fn("lin_array_get_tagged", ptr_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
        let p = obj.into_pointer_value();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let tag_bb = self.context.append_basic_block(llvm_fn, "ugi_tag");
        let fast_bb = self.context.append_basic_block(llvm_fn, "ugi_arr");
        let slow_bb = self.context.append_basic_block(llvm_fn, "ugi_slow");
        let merge_bb = self.context.append_basic_block(llvm_fn, "ugi_merge");
        let is_null = self.builder.build_is_null(p, "ugi_isnull").unwrap();
        let br = self.builder.conditional_branch(is_null, slow_bb, tag_bb);
        self.set_branch_weights(br, 1, 2000);
        self.builder.position_at_end(tag_bb);
        let tag = self.builder.build_load(i8_ty, p, "ugi_tagv").unwrap().into_int_value();
        let is_arr = self.builder.int_compare(inkwell::IntPredicate::EQ, tag, i8_ty.const_int(TAG_ARRAY as u64, false), "ugi_isarr");
        let nonneg = self.builder.int_compare(inkwell::IntPredicate::SGE, idx, i64_ty.const_zero(), "ugi_nonneg");
        let ok = self.builder.build_and(is_arr, nonneg, "ugi_ok").unwrap();
        let br = self.builder.conditional_branch(ok, fast_bb, slow_bb);
        self.set_branch_weights(br, 2000, 1);
        self.builder.position_at_end(fast_bb);
        let payload_p = unsafe { self.builder.build_gep(i8_ty, p, &[i64_ty.const_int(8, false)], "ugi_pp").unwrap() };
        let arr = self.builder.build_load(ptr_ty, payload_p, "ugi_arrp").unwrap();
        let fast = self.builder.call(get_tagged, &[arr.into(), idx.into()], "ugi_fast").try_as_basic_value().unwrap_basic();
        let fast_end = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(slow_bb);
        let slow = self.builder.call(slow_fn, &[obj.into(), idx.into()], "ugi_slowv").try_as_basic_value().unwrap_basic();
        let slow_end = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(merge_bb);
        let phi = self.builder.build_phi(ptr_ty, name).unwrap();
        phi.add_incoming(&[(&fast, fast_end), (&slow, slow_end)]);
        phi.as_basic_value()
    }

    /// Unbox a tagged union pointer to the concrete type `target_ty`.
    /// Handles the same type set as `unbox_tagged_val_to_type`; call sites in the closure-wrapper
    /// ABI (call.rs) and index key paths use this entry point with concrete scalar/ptr types.
    pub(crate) fn unbox_value(&mut self, ptr: BasicValueEnum<'ctx>, target_ty: &Type) -> BasicValueEnum<'ctx> {
        let ptr_val = ptr.into_pointer_value();
        #[allow(unreachable_patterns)] // _ arm is a future-proof guard; currently exhaustive
        match target_ty {
            Type::Null => self.context.ptr_type(AddressSpace::default()).const_null().into(),
            Type::Bool => {
                let v = self.builder.call(self.rt.unbox_bool, &[ptr_val.into()], "ubool")
                    .try_as_basic_value().unwrap_basic();
                self.builder.int_truncate(v.into_int_value(), self.context.bool_type(), "utobool").into()
            }
            Type::Int8 | Type::Int16 | Type::Int32 | Type::IntLit(_) => {
                let v = self.builder.call(self.rt.unbox_int32, &[ptr_val.into()], "ui32")
                    .try_as_basic_value().unwrap_basic();
                let ity = self.llvm_type(target_ty).into_int_type();
                self.builder.int_truncate_or_bit_cast(v.into_int_value(), ity, "toi").into()
            }
            Type::UInt8 | Type::UInt16 | Type::UInt32 => {
                let v = self.builder.call(self.rt.unbox_int64, &[ptr_val.into()], "uu64")
                    .try_as_basic_value().unwrap_basic();
                let ity = self.llvm_type(target_ty).into_int_type();
                self.builder.int_truncate_or_bit_cast(v.into_int_value(), ity, "toui").into()
            }
            Type::Int64 => {
                self.builder.call(self.rt.unbox_int64, &[ptr_val.into()], "ui64")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::UInt64 => {
                self.builder.call(self.rt.unbox_uint64, &[ptr_val.into()], "uu64v")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::Float32 | Type::Float64 => {
                let v = self.builder.call(self.rt.unbox_float64, &[ptr_val.into()], "uf64")
                    .try_as_basic_value().unwrap_basic();
                if matches!(target_ty, Type::Float32) {
                    self.builder.float_trunc(v.into_float_value(), self.context.f32_type(), "tof32").into()
                } else {
                    v
                }
            }
            Type::Str | Type::StrLit(_) => {
                self.builder.call(self.rt.unbox_ptr, &[ptr_val.into()], "ustr")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::Object { .. } if Self::sealed_scalar_fields(target_ty).is_some() => {
                let fields = Self::sealed_scalar_fields(target_ty).unwrap().clone();
                // Source was boxed FROM the same sealed type (TAG_RECORD roundtrip through the
                // stdlib combinator boxed ABI), so source layout == target layout — pass as hint
                // so the TAG_RECORD arm uses const-offset GEP instead of descriptor walk.
                self.sealed_project_from_hint(ptr, &Type::TypeVar(u32::MAX), &fields, Some(&fields))
            }
            Type::Object { .. } | Type::Array(_) | Type::FixedArray(_) | Type::Iterator(_) | Type::Function { .. } | Type::Map { .. } => {
                self.builder.call(self.rt.unbox_ptr, &[ptr_val.into()], "uptr")
                    .try_as_basic_value().unwrap_basic()
            }
            // PERFORMANCE.md § Nullable sums: a boxed value read at `S | Null` is PROJECTED into a raw nullable `*SumNode`
            // (a fresh +1 node, or null) — the type-determined representation.
            Type::Union(_) if Self::nullable_sum_type(target_ty).is_some() => {
                let sum_ty = Self::nullable_sum_type(target_ty).unwrap();
                let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                self.project_nullable_sumnode(ptr, &Type::TypeVar(u32::MAX), &sum_ty, llvm_fn)
            }
            // Sum-type-eligible Union: the body compiled with Packed(SumNode) repr, so the
            // incoming TaggedVal* (from the stdlib closure-call ABI) must be projected to
            // a *SumNode before forwarding. sumnode_project_from_boxed tag-dispatches:
            // TAG_SUMNODE → unwrap+retain (zero copy); TAG_MAP → run the per-type projector.
            Type::Union(_) if Self::is_sum_type(target_ty) => {
                let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                self.sumnode_project_from_boxed(ptr, target_ty, target_ty, llvm_fn)
            }
            // Already tagged — return as-is.
            Type::Union(_) | Type::TypeVar(_) => ptr,
            // Opaque handle types: their runtime value IS the tagged box pointer.
            Type::Shared(_) | Type::Stream(_) | Type::Promise(_) | Type::Opaque(..)
            | Type::Named(_) | Type::Never => ptr,
            // Sum type: project from the boxed LinMap back to a fresh *SumNode.
            _ if Self::is_sum_type(target_ty) => {
                let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                self.sumnode_project_from_boxed(ptr, target_ty, target_ty, llvm_fn)
            }
            _ => {
                debug_assert!(false, "unbox_value: unhandled type {target_ty:?} — add an explicit arm");
                ptr
            }
        }
    }

    /// Compute the 64-bit TaggedVal payload bits for `val` of type `val_ty`. This is the value
    /// half of a TaggedVal (scalars zero/sign-extended or float-bitcast to i64; pointers
    /// `ptrtoint`-ed). Shared by `build_tagged_val_alloca` and the inline object-construction
    /// fast path, so the two never drift on how a payload is encoded.
    pub(crate) fn tagged_payload_i64(&mut self, val: &BasicValueEnum<'ctx>, val_ty: &Type) -> inkwell::values::IntValue<'ctx> {
        let i64_ty = self.context.i64_type();
        match val_ty {
            Type::Null => i64_ty.const_zero(),
            Type::Bool => {
                if val.is_int_value() {
                    self.builder.int_z_extend(val.into_int_value(), i64_ty, "bext")
                } else { i64_ty.const_zero() }
            }
            // Signed narrow ints are tagged `TAG_INT32` (`type_tag`) and the runtime stores that
            // payload SIGN-extended (`lin_box_int32`: `v as i64`). Zero-extending here turned an
            // `Int8` -100 (0x9C) into 156 for every reader that takes the low 32 bits.
            Type::Int8 | Type::Int16 | Type::Int32 | Type::IntLit(_) => {
                if val.is_int_value() {
                    self.builder.int_s_extend_or_bit_cast(val.into_int_value(), i64_ty, "iext")
                } else { i64_ty.const_zero() }
            }
            Type::UInt8 | Type::UInt16 | Type::UInt32 => {
                if val.is_int_value() {
                    self.builder.int_z_extend_or_bit_cast(val.into_int_value(), i64_ty, "uext")
                } else { i64_ty.const_zero() }
            }
            Type::Int64 | Type::UInt64 => {
                if val.is_int_value() { val.into_int_value() } else { i64_ty.const_zero() }
            }
            Type::Float32 => {
                let fv = if val.is_float_value() { val.into_float_value() }
                    else { self.context.f32_type().const_float(0.0) };
                // TAG_FLOAT32 payload: the f32 bits zero-extended to i64.
                let bits = self.builder.bit_cast(fv, self.context.i32_type(), "f32bits").into_int_value();
                self.builder.int_z_extend_or_bit_cast(bits, i64_ty, "fbits")
            }
            Type::Float64 => {
                let fv = if val.is_float_value() { val.into_float_value() }
                    else { self.context.f64_type().const_float(0.0) };
                // Bitcast f64 bits to i64 (reinterpret, not convert)
                self.builder.bit_cast(fv, i64_ty, "fbits").into_int_value()
            }
            _ => {
                // Pointer types: str, array, object, function — store pointer as u64
                if val.is_pointer_value() {
                    self.builder.ptr_to_int(val.into_pointer_value(), i64_ty, "pti")
                } else { i64_ty.const_zero() }
            }
        }
    }

    /// Build a stack-allocated TaggedVal from a runtime tag and a raw 64-bit payload.
    pub(crate) fn stack_view_box(&mut self, tag: inkwell::values::IntValue<'ctx>, payload: inkwell::values::IntValue<'ctx>) -> PointerValue<'ctx> {
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let tagged_ty = self.context.struct_type(&[i8_ty.into(), i8_ty.array_type(7).into(), i64_ty.into()], false);
        let alloca = self.entry_block_alloca(tagged_ty, "tv");
        let tag_ptr = self.builder.struct_gep(tagged_ty, alloca, 0, "tv_tag");
        self.builder.store(tag_ptr, tag);
        let payload_ptr = self.builder.struct_gep(tagged_ty, alloca, 2, "tv_payload");
        self.builder.store(payload_ptr, payload);
        alloca
    }

    /// Build a stack-allocated TaggedVal from a value + type, return its alloca ptr.
    pub(crate) fn build_tagged_val_alloca(&mut self, val: &BasicValueEnum<'ctx>, val_ty: &Type) -> PointerValue<'ctx> {
        // TaggedVal layout: { tag: u8, pad: [u8;7], payload: u64 } = 16 bytes total
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let tagged_ty = self.context.struct_type(&[i8_ty.into(), i8_ty.array_type(7).into(), i64_ty.into()], false);
        // Place the scratch slot at the TOP of the function entry block, NOT at the current insert
        // point. This TaggedVal is a fixed-size, immediately-consumed temporary (lin_map_set/… copy
        // the value out), so one entry-block slot can be safely reused every iteration. Emitting it
        // at the current position would, on an inlined-combinator loop body (the Layer-1 capturing-
        // lambda inline path), allocate one stack slot PER iteration — `alloca` outside the entry
        // block is not reclaimed until function return — and overflow the stack at scale (the
        // map_flat_scalar segfault). Mirrors the home-alloca hoist in mod.rs.
        let alloca = self.entry_block_alloca(tagged_ty, "tv");

        let tag = Self::type_tag(val_ty);
        let tag_val = i8_ty.const_int(tag as u64, false);
        let tag_ptr = self.builder.struct_gep(tagged_ty, alloca, 0, "tv_tag");
        self.builder.store(tag_ptr, tag_val);

        // Write payload as u64.
        let payload_ptr = self.builder.struct_gep(tagged_ty, alloca, 2, "tv_payload");
        let payload = self.tagged_payload_i64(val, val_ty);
        self.builder.store(payload_ptr, payload);
        alloca
    }

    /// Emit an `alloca` at the TOP of the current function's entry block (not the current insert
    /// point), then restore the builder to its previous position. Use for fixed-size scratch slots
    /// that are written/consumed immediately each time, so a SINGLE entry-block slot is reused for
    /// the whole function rather than leaking one stack slot per loop iteration (an `alloca` in a
    /// loop body is never reclaimed until the function returns — at scale that overflows the stack).
    /// Mirrors the home-alloca hoist in `mod.rs`.
    pub(crate) fn entry_block_alloca<T: inkwell::types::BasicType<'ctx>>(
        &self,
        ty: T,
        name: &str,
    ) -> PointerValue<'ctx> {
        let cur_block = self.builder.get_insert_block().unwrap();
        let llvm_fn = cur_block.get_parent().unwrap();
        let entry_bb = llvm_fn.get_first_basic_block().unwrap();
        match entry_bb.get_first_instruction() {
            Some(first) => self.builder.position_before(&first),
            None => self.builder.position_at_end(entry_bb),
        }
        let slot = self.builder.alloca(ty, name);
        self.builder.position_at_end(cur_block);
        slot
    }

    /// KEEP-PACKED box (repr pass Stage 4): wrap a still-packed `LinArray*` (elem_tag 0xFE) / packed
    /// sealed struct* into a 16-byte `TaggedVal` WITHOUT materializing. O(1), borrows the inner. A
    /// sealed ARRAY uses `lin_box_array` (TAG_ARRAY) and a sealed RECORD uses `lin_box_record`
    /// (TAG_RECORD) — both store the payload pointer verbatim; the runtime dispatches release/free on
    /// the header (`elem_tag` for arrays, the sealed offset-4 size for structs). The box shell is a
    /// fresh +1; the inner's owning reference is supplied by the surrounding container transfer.
    pub(crate) fn compile_ir_box_keep_packed(&mut self, val: BasicValueEnum<'ctx>, arr: bool) -> BasicValueEnum<'ctx> {
        if !val.is_pointer_value() {
            return val;
        }
        if arr {
            self.builder.call(self.rt.box_array, &[val.into()], "kp_boxarr")
                .try_as_basic_value().unwrap_basic()
        } else {
            // Phase 2: non-array keep-packed values are LinMap* (TAG_MAP).
            self.builder.call(self.rt.box_map, &[val.into()], "kp_boxmap")
                .try_as_basic_value().unwrap_basic()
        }
    }

    /// KEEP-PACKED unbox: tag-check + load the payload pointer as the still-packed `LinArray*` /
    /// packed struct*, then retain it (one shell +1). O(1), zero copy. Called DIRECTLY from
    /// `compile_ir_index` for a `{String: Sealed[]}` map-value read, where the slot is known to hold a
    /// still-packed buffer wrapped in a `TaggedVal` (written by `emit_map_set`'s keep-packed store), so
    /// reading the payload as a packed pointer is sound. The retain balances the `Release` the pass
    /// schedules at the read-back temp's last drop. (Not driven by any IR opcode — the never-emitted
    /// `UnboxKeepPacked` instruction was removed.)
    pub(crate) fn compile_ir_unbox_keep_packed(&mut self, val: BasicValueEnum<'ctx>, _arr: bool) -> BasicValueEnum<'ctx> {
        if !val.is_pointer_value() {
            return val;
        }
        let raw = self.builder.call(self.rt.unbox_ptr, &[val.into()], "kp_unbox")
            .try_as_basic_value().unwrap_basic();
        // Retain the packed buffer: the read-back temp is a fresh owner (+1) whose Release the pass
        // schedules. The inline retain increments the offset-0 refcount shared by LinArray and packed
        // sealed structs (both carry it at offset 0), so this is correct for either kind.
        if raw.is_pointer_value() {
            self.emit_rc_retain_inline(raw.into_pointer_value());
        }
        raw
    }

    /// KEEP-PACKED box of an unboxed sum value (`*SumNode`) into a record/object FIELD slot
    /// (keep-packed-through-record-fields). Wraps the still-packed node by-pointer in a 16-byte
    /// `TaggedVal(TAG_SUMNODE)` — O(1), no `lin_summat` materialize. The DISTINCT tag is what makes
    /// this sound: the slot's release routes to `lin_sumnode_release_self` (the node's own size), not
    /// `lin_map_release`. Borrows the inner (shell is +1); the slot's owning reference comes from
    /// the store's consume in `rc_insert`. The read-back twin is `compile_ir_unbox_keep_sumnode`, which
    /// tag-checks before unwrapping — so a slot that was instead MATERIALIZED (TAG_MAP, the
    /// fallback / cross-thread / boundary path) reads back correctly too (runtime-tag dispatch removes
    /// the store/read static asymmetry entirely).
    pub(crate) fn box_sumnode_retained(&mut self, val: BasicValueEnum<'ctx>) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let boxer = self.get_or_declare_fn("lin_sumnode_box_retained", ptr_ty.fn_type(&[ptr_ty.into()], false));
        self.builder.call(boxer, &[val.into()], "boxsum").try_as_basic_value().unwrap_basic()
    }

    pub(crate) fn compile_ir_box_keep_sumnode(&mut self, val: BasicValueEnum<'ctx>) -> BasicValueEnum<'ctx> {
        if !val.is_pointer_value() {
            return val;
        }
        self.builder.call(self.rt.box_sumnode, &[val.into()], "kp_boxsum")
            .try_as_basic_value().unwrap_basic()
    }

    /// Box a raw `LinMap*` pointer directly as TAG_MAP. Replaces the pattern
    /// `box_value(obj, sumnode_first_variant_obj_ty(&sum_ty))` at dynamic-boundary sites
    /// where a materialized SumNode `LinMap*` needs wrapping into a TaggedVal.
    pub(crate) fn box_map_of(&mut self, obj_ptr: BasicValueEnum<'ctx>) -> BasicValueEnum<'ctx> {
        self.builder.call(self.rt.box_map, &[obj_ptr.into()], "boxmap_obj")
            .try_as_basic_value().unwrap_basic()
    }

    pub(crate) fn compile_ir_box(&mut self, val: BasicValueEnum<'ctx>, ty: &Type) -> BasicValueEnum<'ctx> {
        // Heap-box (see compile_ir_coerce) so the boxed value can safely escape.
        self.box_value(val, ty)
    }

    pub(crate) fn compile_ir_unbox(&mut self, val: BasicValueEnum<'ctx>, result_ty: &Type) -> BasicValueEnum<'ctx> {
        self.unbox_tagged_val_to_type(val, result_ty)
    }

    /// True for a concrete scalar arg type that `box_arg_for_closure_abi` boxes into a FRESH (or
    /// cached-immutable) payload-free 16-byte shell the caller owns and must reclaim after the call.
    pub(crate) fn is_scalar_boxed_by_abi(ty: &Type) -> bool {
        matches!(ty,
            Type::Int8 | Type::Int16 | Type::Int32 | Type::IntLit(_)
            | Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::Int64 | Type::UInt64
            | Type::Float32 | Type::Float64 | Type::Bool
            // BORROWING heap boxes: `lin_box_str`/`_array`/`_function`/`_map` wrap the raw pointer in
            // a fresh 16-byte shell WITHOUT taking a reference, so the shell alone is the caller's
            // to reclaim (#202: one leaked shell per element at a generic `filter` predicate call).
            // A sealed record / sum (box_record retains, materialize allocates) is NOT here.
            | Type::Str | Type::StrLit(_) | Type::Array(_) | Type::FixedArray(_) | Type::Iterator(_)
            | Type::Function { .. } | Type::Map { .. })
            || matches!(ty, Type::Object { .. }) && Self::sealed_scalar_fields(ty).is_none()
    }

    /// Free the 16-byte shells of boxed scalar args after an indirect call, but only those that are
    /// pointer-DISTINCT from the call's boxed result: a union-returning closure may hand back one
    /// of its arg boxes at +0 (`(a, b) => b`), and that box is then the result the caller owns.
    /// `lin_tagged_free_box_if_distinct` is null/cached-box safe.
    pub(crate) fn free_arg_shells_if_distinct(&mut self, shells: &[BasicValueEnum<'ctx>], result: BasicValueEnum<'ctx>) {
        if shells.is_empty() || !result.is_pointer_value() { return; }
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let f = self.get_or_declare_fn("lin_tagged_free_box_if_distinct", self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        for sh in shells {
            if sh.is_pointer_value() {
                self.builder.call(f, &[(*sh).into(), result.into()], "");
            }
        }
    }

    /// FULLY release the fresh +1 boxes (a sealed record boxed by `box_value`, or by pointer as a
    /// `TAG_RECORD`) that an indirect closure call's args were boxed into. The boxed-ABI callee only
    /// borrows its args (its wrapper projects or aliases them), so the caller owns these (#262). Skipped
    /// when pointer-equal to the call's result (a union-returning closure may return an arg box +0).
    pub(crate) fn release_owned_arg_boxes_if_distinct(&mut self, boxes: &[BasicValueEnum<'ctx>], result: BasicValueEnum<'ctx>) {
        if boxes.is_empty() || !result.is_pointer_value() { return; }
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let f = self.get_or_declare_fn("lin_tagged_release_if_distinct", self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        for b in boxes {
            if b.is_pointer_value() {
                self.builder.call(f, &[(*b).into(), result.into()], "");
            }
        }
    }

    /// An indirect closure call (`call`) whose argument boxes are the caller's: when the callee faults inside an async
    /// boundary the unwind frees the shells and releases the owned boxes the call site made, as the normal path does
    /// after the call. A box the callee hands back as its result cannot exist on that path.
    pub(crate) fn with_arg_boxes_unwind<R>(&mut self, scalar_arg_shells: &[BasicValueEnum<'ctx>], owned_arg_boxes: &[BasicValueEnum<'ctx>], call: impl FnOnce(&mut Self) -> R) -> R {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let void_fn = self.context.void_type().fn_type(&[ptr_ty.into()], false);
        let free_shell = self.get_or_declare_fn("lin_tagged_free_box", void_fn);
        let release_box = self.get_or_declare_fn("lin_tagged_release", void_fn);
        let mut vals: Vec<(BasicValueEnum<'ctx>, inkwell::values::FunctionValue<'ctx>)> = scalar_arg_shells.iter().map(|v| (*v, free_shell)).collect();
        vals.extend(owned_arg_boxes.iter().map(|v| (*v, release_box)));
        self.with_unwind_releases(&vals, call)
    }

    /// After an INDIRECT closure call whose concrete (non-union) return was unboxed out of the
    /// boxed-ABI return `TaggedVal*`: free that box's 16-byte SHELL. The wrapper boxed the callee's
    /// result into a fresh box (cached small-int/bool boxes are immutable statics, which
    /// `lin_tagged_free_box` skips); the unboxed scalar / +1-owned inner pointer now lives in the
    /// caller, so the shell is garbage and leaked once per call otherwise (#179). Only the plain
    /// payload-unwrap return kinds are handled — a sealed/sum return is PROJECTED from the box (the
    /// `TAG_RECORD` struct is aliased when the layouts match, otherwise copied) and keeps its
    /// existing behaviour.
    pub(crate) fn free_indirect_ret_shell(&mut self, boxed: BasicValueEnum<'ctx>, ret_ty: &Type) {
        if !boxed.is_pointer_value() { return; }
        let plain = match ret_ty {
            Type::Int8 | Type::Int16 | Type::Int32 | Type::IntLit(_)
            | Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::Int64 | Type::UInt64
            | Type::Float32 | Type::Float64 | Type::Bool
            | Type::Str | Type::StrLit(_)
            | Type::Array(_) | Type::FixedArray(_) | Type::Iterator(_) | Type::Function { .. } | Type::Map { .. } => true,
            Type::Object { .. } => Self::sealed_scalar_fields(ret_ty).is_none(),
            _ => false,
        };
        if !plain { return; }
        // An unsealed object is unboxed by `lin_union_force_to_map`, which hands back a FRESH +1 map
        // (it retains a `TAG_MAP` payload and builds a new map from a `TAG_RECORD` one): the box still
        // owns its own payload reference, so release the whole box, not just its shell (#516).
        if matches!(ret_ty, Type::Object { .. }) {
            self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
            return;
        }
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let f = self.get_or_declare_fn("lin_tagged_free_box", self.context.void_type().fn_type(&[ptr_ty.into()], false));
        self.builder.call(f, &[boxed.into()], "");
    }

    /// Whether `unbox_tagged_val_to_type` hands back a reference its caller owns: a record or a sum
    /// node projected out of the box, or retained from it. Every other payload is borrowed.
    pub(crate) fn unbox_is_fresh(ty: &Type) -> bool {
        matches!(ty, Type::Object { .. }) || Self::is_sum_type(ty) || Self::nullable_sum_type(ty).is_some()
    }

    /// Unbox a tagged union value to a concrete type.
    pub(crate) fn unbox_tagged_val_to_type(&mut self, tagged: BasicValueEnum<'ctx>, ty: &Type) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        if !tagged.is_pointer_value() { return tagged; }
        let ptr = tagged.into_pointer_value();
        #[allow(unreachable_patterns)] // _ arm is a future-proof guard; currently exhaustive
        match ty {
            Type::Int8 | Type::Int16 | Type::Int32 | Type::IntLit(_) => {
                // Boxed as TAG_INT32 (sign-extended at box time). Read i32 and truncate to the
                // target width (a no-op bitcast for Int32). Without the Int8/Int16 arms these fell
                // through to `_ => tagged`, leaking the raw box pointer where a narrow scalar was
                // expected — the gate-divergence inline path's `for(x => push(buf, x))` over a
                // `UInt8[]`/`Int8[]` with an AnyVal-typed lambda param (codegen signature mismatch).
                // IntLit(_) is Int32 at runtime; unbox the same way.
                let v = self.builder.call(self.rt.unbox_int32, &[ptr.into()], "ir_i32").try_as_basic_value().unwrap_basic().into_int_value();
                let ity = self.llvm_type(ty).into_int_type();
                self.builder.int_truncate_or_bit_cast(v, ity, "ir_inarrow").into()
            }
            Type::UInt8 | Type::UInt16 | Type::UInt32 => {
                // Boxed as TAG_INT64 (zero-extended); read i64 and truncate to the target width.
                let v = self.builder.call(self.rt.unbox_int64, &[ptr.into()], "ir_u_64").try_as_basic_value().unwrap_basic().into_int_value();
                let ity = self.llvm_type(ty).into_int_type();
                self.builder.int_truncate_or_bit_cast(v, ity, "ir_unarrow").into()
            }
            Type::Int64 => {
                self.builder.call(self.rt.unbox_int64, &[ptr.into()], "ir_i64").try_as_basic_value().unwrap_basic()
            }
            Type::UInt64 => {
                self.builder.call(self.rt.unbox_uint64, &[ptr.into()], "ir_u64").try_as_basic_value().unwrap_basic()
            }
            Type::Float64 | Type::Float32 => {
                let v = self.builder.call(self.rt.unbox_float64, &[ptr.into()], "ir_uf64").try_as_basic_value().unwrap_basic();
                if matches!(ty, Type::Float32) {
                    self.builder.float_trunc(v.into_float_value(), self.context.f32_type(), "tof32").into()
                } else {
                    v
                }
            }
            Type::Bool => {
                let i8v = self.builder.call(self.rt.unbox_bool, &[ptr.into()], "ir_ubool").try_as_basic_value().unwrap_basic().into_int_value();
                self.builder.int_truncate_or_bit_cast(i8v, self.context.bool_type(), "ub_bool").into()
            }
            Type::Str | Type::StrLit(_) => {
                self.builder.call(self.rt.unbox_ptr, &[ptr.into()], "ir_ustr").try_as_basic_value().unwrap_basic()
            }
            // Unboxing a boxed AnyVal/object into a SEALED scalar record target = a PROJECTION:
            // the boxed value is a TaggedVal* (or raw LinMap*); project it into a fresh sealed
            // struct. Routed through the central projection helper so the source representation is
            // handled correctly (it unboxes a union box to the raw LinMap internally).
            Type::Object { .. } if Self::sealed_scalar_fields(ty).is_some() => {
                let fields = Self::sealed_scalar_fields(ty).unwrap().clone();
                // Source was boxed FROM the same sealed type (TAG_RECORD roundtrip through the
                // stdlib combinator boxed ABI), so source layout == target layout — pass as hint
                // so the TAG_RECORD arm uses const-offset GEP instead of descriptor walk.
                self.sealed_project_from_hint(tagged, &Type::TypeVar(u32::MAX), &fields, Some(&fields))
            }
            // Typed index-signature map (`{ String: T }`, ADR-026): a `m[k]` whose value type is
            // itself a Map is boxed as TAG_MAP. Unbox the payload back to the raw `LinMap*` so a
            // nested store (`m[a][b] = v`) and a chained read both operate on the SHARED inner
            // container, not on the TaggedVal box (which a missing arm here would leak through,
            // making nested-map mutation a no-op).
            // An UNSEALED object target: the box holds a packed `TAG_RECORD` or a `TAG_MAP`; hand back
            // a fresh +1 `LinMap` either way (conv table: `Unbox` to an unsealed object is Fresh).
            Type::Object { .. } => {
                self.builder.call(self.rt.map_force, &[ptr.into()], "ir_uobj").try_as_basic_value().unwrap_basic()
            }
            Type::Array(_) | Type::FixedArray(_) | Type::Iterator(_) | Type::Function { .. } | Type::Map { .. } => {
                self.builder.call(self.rt.unbox_ptr, &[ptr.into()], "ir_uptr").try_as_basic_value().unwrap_basic()
            }
            // PERFORMANCE.md § Nullable sums: a (borrowed) box read at `S | Null` is PROJECTED into a raw nullable
            // `*SumNode` — a fresh +1 node, or null — the type-determined representation.
            Type::Union(_) if Self::nullable_sum_type(ty).is_some() => {
                let sum_ty = Self::nullable_sum_type(ty).unwrap();
                let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                self.project_nullable_sumnode(tagged, &Type::TypeVar(u32::MAX), &sum_ty, llvm_fn)
            }
            // UNBOXED SUM TYPE (unboxed-sumtype Stage 3): unboxing a boxed AnyVal/object into a sum-typed
            // target is a PROJECTION back into a fresh `*SumNode` — the consumer (a SumNode param / a
            // `match` over the packed scrutinee / a recursive eval) requires the packed repr the type
            // implies, NOT the boxed LinMap. Without this arm the sum union fell to `_ => tagged`,
            // returning the boxed value where a SumNode was expected → garbage tag read. Reads the
            // discriminant + scalar/recursive-child fields from the boxed map (recursing for
            // children). This is the read-back twin of the `box_value` sum-materialize boundary above.
            _ if Self::is_sum_type(ty) => {
                // KEEP-PACKED-THROUGH-RECORD-FIELDS read-back: `sumnode_project_from_boxed` tag-dispatches
                // on the boxed value — a keep-packed `TAG_SUMNODE` (cursor zero-copy store) is unwrapped
                // to the still-packed `*SumNode` (+retain, zero copy); a materialized `TAG_MAP` is
                // projected into a fresh node. Sound with NO static store/read agreement. (`ty` is a
                // union here, so the tag probe is on a genuine box.)
                let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                self.sumnode_project_from_boxed(tagged, ty, ty, llvm_fn)
            }
            Type::Null => ptr_ty.const_null().into(),
            // Already-tagged values: the caller has a boxed TaggedVal* and the target type is
            // itself tagged — return the box unchanged. Includes generic unions, TypeVar (unknown
            // concrete type at compile time), opaque handle types (Shared/Stream/Promise/Opaque
            // whose runtime rep IS a tagged box), Named aliases, and Never (unreachable in
            // practice).
            Type::Union(_) | Type::TypeVar(_)
            | Type::Shared(_) | Type::Stream(_) | Type::Promise(_) | Type::Opaque(..)
            | Type::Named(_) | Type::Never => tagged,
            // Any Type variant that reaches here was not expected to be unboxed via this entry
            // point. Preserve old fall-through in release builds; panic in debug/test so the
            // corpus gate catches the gap immediately.
            _ => {
                debug_assert!(false, "unbox_tagged_val_to_type: unhandled type {ty:?} — add an explicit arm");
                tagged
            }
        }
    }

}