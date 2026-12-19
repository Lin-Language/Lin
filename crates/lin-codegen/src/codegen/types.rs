use super::builder_ext::BuilderExt;
use inkwell::types::{BasicMetadataTypeEnum, BasicTypeEnum};
use inkwell::values::BasicValueEnum;
use inkwell::AddressSpace;

use lin_check::types::Type;
use lin_common::tags::*;
use super::Codegen;

impl<'ctx> Codegen<'ctx> {
    pub(crate) fn llvm_type(&self, ty: &Type) -> BasicTypeEnum<'ctx> {
        match ty {
            Type::Bool => self.context.bool_type().into(),
            Type::Int8 => self.context.i8_type().into(),
            Type::Int16 => self.context.i16_type().into(),
            Type::Int32 => self.context.i32_type().into(),
            Type::Int64 => self.context.i64_type().into(),
            Type::UInt8 => self.context.i8_type().into(),
            Type::UInt16 => self.context.i16_type().into(),
            Type::UInt32 => self.context.i32_type().into(),
            Type::UInt64 => self.context.i64_type().into(),
            Type::Float32 => self.context.f32_type().into(),
            Type::Float64 => self.context.f64_type().into(),
            Type::Str | Type::StrLit(_) => self.string_ptr_type.into(),
            // IntLit is held at its storage type (`Int32`, or `Int64` when the value does not fit) — no
            // boxing, same LLVM integer type.
            Type::IntLit(_) if ty.int_lit_storage() == Some(Type::Int64) => self.context.i64_type().into(),
            Type::IntLit(_) => self.context.i32_type().into(),
            Type::Null => {
                // Null is represented as a pointer (null ptr), same as Union/TypeVar.
                // This ensures Null-typed vars can hold tagged values assigned later.
                self.context.ptr_type(AddressSpace::default()).into()
            }
            Type::Array(_) | Type::FixedArray(_) => self.array_ptr_type.into(),
            // Every object type, sealed or not, is an opaque pointer — sealed records are packed
            // structs, unsealed objects are `LinMap*`; both are pointer-sized at the LLVM level.
            Type::Object { .. } => self.context.ptr_type(AddressSpace::default()).into(),
            // A typed index-signature map (`{ String: T }`, ADR-026) is a `LinMap*` — an opaque
            // pointer to the hashed container.
            Type::Map { .. } => self.context.ptr_type(AddressSpace::default()).into(),
            Type::Union(_) => {
                // Tagged union: { i8 tag, [8 x i8] payload } — 9 bytes total.
                // We use an opaque pointer to a heap-allocated tagged value.
                self.context.ptr_type(AddressSpace::default()).into()
            }
            Type::Function { .. } => {
                // Closures are represented as { fn_ptr, env_ptr } pairs.
                // Returns a pointer to the closure struct.
                self.context.ptr_type(AddressSpace::default()).into()
            }
            Type::Iterator(_) => self.context.ptr_type(AddressSpace::default()).into(),
            // Shared<T> is a boxed TaggedVal*(TAG_SHARED) at runtime — an opaque pointer.
            Type::Shared(_) => self.context.ptr_type(AddressSpace::default()).into(),
            // Stream<T> is a boxed TaggedVal*(TAG_STREAM) at runtime — an opaque pointer.
            Type::Stream(_) => self.context.ptr_type(AddressSpace::default()).into(),
            // Promise<T> is a boxed TaggedVal*(TAG_PROMISE) at runtime — an opaque pointer.
            Type::Promise(_) => self.context.ptr_type(AddressSpace::default()).into(),
            // Opaque handles (e.g. TarEntry) are all boxed TaggedVal* pointers at runtime.
            Type::Opaque(..) => self.context.ptr_type(AddressSpace::default()).into(),
            Type::Never => self.context.i8_type().into(), // unreachable
            Type::TypeVar(_) => {
                // Unresolved type var — use opaque pointer (AnyVal/"any" type at runtime)
                self.context.ptr_type(AddressSpace::default()).into()
            }
            Type::Named(_) => {
                // Named recursive type reference — use opaque pointer (heap-allocated object)
                self.context.ptr_type(AddressSpace::default()).into()
            }
        }
    }

    pub(crate) fn llvm_param_type(&self, ty: &Type) -> BasicMetadataTypeEnum<'ctx> {
        if Self::flat_box_scalar_type(ty).is_some() {
            return self.fb_struct_type().into();
        }
        self.llvm_type(ty).into()
    }

    /// True if `ty` is a union or TypeVar (i.e., needs tagged representation). `Shared<T>` is
    /// included: its runtime value is a boxed `TaggedVal*(TAG_SHARED)`, so box/unbox sites must
    /// treat it as an already-boxed tagged value (never re-box or reinterpret it as a scalar).
    pub(crate) fn is_union_type(ty: &Type) -> bool {
        // PERFORMANCE.md § Nullable sums: `S | Null` (S an eligible sum) is a raw nullable `*SumNode`, not a TaggedVal.
        lin_check::classify::classify(ty).is_boxed_union_codegen()
    }

    /// KEEP-PACKED-INTO-UNION gate. `true` iff a SEALED record may be stored into a slot of this
    /// `Type::Union` as an O(1) `lin_box_record` (TAG_RECORD) wrapper instead of being O(n)
    /// materialized to a boxed `LinMap` (TAG_MAP). This is the BRIEF's keep-packed boundary for a
    /// mixed `Connection | Transfer` (tuple | record) union value.
    ///
    /// The store is sound iff EVERY read-back of the union tag-dispatches TAG_RECORD. The only
    /// read-back path that reads a union box as a raw `LinMap*` via `lin_unbox_ptr` (and would
    /// misread a TAG_RECORD payload — the sealed struct ptr — as a map header) is a
    /// `Coerce(union → unsealed-Object / Map)`. That path is reachable only when a variant is an
    /// UNSEALED open object or a `Map`. So restrict to unions whose every object-shaped variant is
    /// a SEALED record (or a NullableRecord-style inner) and which contain no `Map` variant; the
    /// remaining read-backs (`is`-discrimination dual-tag accept TAG_RECORD; union field-access and
    /// `sealed_project_from`/`force_to_map` materialize TAG_RECORD on demand; toString/eq/keys
    /// dispatch TAG_RECORD) are all already TAG_RECORD-aware.
    ///
    /// EXCLUDES sum-type unions (handled by the dedicated `*SumNode` projection path) and any union
    /// containing a TypeVar/Named/opaque variant (those flow through other boxed paths).
    pub(crate) fn union_keep_packed_record_safe(ty: &Type) -> bool {
        ty.union_keep_packed_record_safe()
    }

    /// Stage 6a: Returns true if `ty` represents a value whose tagged-box payload is a HEAP POINTER
    /// (LinString*, LinArray*, sealed-struct*, LinMap*) — as opposed to a scalar (Int, Float, Bool,
    /// Null) whose payload is an integer or zero. Used to decide whether to retain the inner before
    /// releasing an owned box (e.g. a TAG_RECORD field-lookup result from `lin_record_get_field`).
    /// A concrete heap `Index` result read through the union/`Named` string-key path that is a plain
    /// unboxed pointer (borrowed from / owned by the container or box) and therefore needs a retain
    /// to hand back +1. A sealed record (or sum) result is PROJECTED into a fresh +1 struct instead.
    pub(crate) fn index_heap_result_needs_retain(ty: &Type) -> bool {
        Self::result_is_heap_pointer(ty)
            && Self::sealed_scalar_fields(ty).is_none()
            && !Self::is_sum_type(ty)
    }

    pub(crate) fn result_is_heap_pointer(ty: &Type) -> bool {
        matches!(ty, Type::Str | Type::StrLit(_) | Type::Array(_) | Type::FixedArray(_)
            | Type::Object { .. } | Type::Map { .. } | Type::Function { .. }
            | Type::Shared(_) | Type::Stream(_) | Type::Promise(_) | Type::Opaque(..))
    }

    // ── VA.1 CPR flat-union return ─────────────────────────────────────────────────────────────
    //
    // A function returning `T | Null` where `T` is a scalar (Int32/Int64/Bool/Float64/…) currently
    // boxes the value into a heap `TaggedVal*` at every return site, and the caller immediately
    // calls `lin_get_tag` + `lin_unbox_*` + `lin_tagged_release` to unpack it — three opaque
    // external calls around every hot scalar-nullable boundary. The flat-union return ABI replaces
    // the `ptr` return with a register-resident `{ i1 is_null, i64 value }` struct. No heap
    // allocation, no RC, no opaque calls — LLVM can fold the entire branch-and-extract sequence.
    //
    // `T | Null` where T is a *sealed struct* is already handled by the NullableRecord repr
    // (raw pointer or null) and does NOT go through this path. The scalar variants are the
    // remaining gap.
    //
    // Qualifying types (scalar-nullable union): exactly `Union([scalar, Null])` or the reversed
    // order, where `scalar` is one fixed-width numeric type. Floats are bitcast to i64 on store
    // and back on load, so the struct is always `{ i1, i64 }`.

    /// If `ty` is a flat-union–qualifying type (`T | Null` with scalar T), return `T`.
    pub(crate) fn flat_union_scalar_type(ty: &Type) -> Option<Type> {
        lin_ir::repr::flat_nullable_scalar(ty).cloned()
    }

    /// True for types that qualify as the scalar member of a flat-union `T | Null`.
    pub(crate) fn is_flat_union_scalar(ty: &Type) -> bool {
        lin_ir::repr::is_flat_nullable_scalar(ty)
    }

    /// The LLVM struct type for a flat-union return: `{ i1 is_null, i64 value }`.
    /// `is_null = 1` ⟹ the Null arm; `is_null = 0` ⟹ T arm (value in `value`).
    /// Floats are bitcast to i64-bits on store and back on load.
    pub(crate) fn flat_union_struct_type(&self) -> inkwell::types::StructType<'ctx> {
        self.context.struct_type(
            &[self.context.bool_type().into(), self.context.i64_type().into()],
            false,
        )
    }

    /// The flat-union value for a NULL return arm: `{ i1 1, i64 0 }`.
    pub(crate) fn flat_union_null_value(&self) -> inkwell::values::StructValue<'ctx> {
        let i1_true = self.context.bool_type().const_int(1, false);
        let i64_zero = self.context.i64_type().const_int(0, false);
        self.context.const_struct(&[i1_true.into(), i64_zero.into()], false)
    }

    /// Build a flat-union value from a concrete scalar LLVM value.
    /// Widens the scalar to i64 bits (int → sext/zext; float → bitcast double bits to i64).
    pub(crate) fn flat_union_scalar_value(
        &mut self,
        scalar: BasicValueEnum<'ctx>,
        scalar_ty: &Type,
    ) -> inkwell::values::StructValue<'ctx> {
        let i1_false = self.context.bool_type().const_int(0, false);
        let i64_ty = self.context.i64_type();
        let value_i64 = match scalar_ty {
            Type::Bool => {
                let b = scalar.into_int_value();
                self.builder.int_z_extend_or_bit_cast(b, i64_ty, "fu_b2i64")
            }
            Type::Int8 | Type::Int16 | Type::Int32 | Type::IntLit(_) => {
                let i = scalar.into_int_value();
                self.builder.int_s_extend_or_bit_cast(i, i64_ty, "fu_sext")
            }
            Type::UInt8 | Type::UInt16 | Type::UInt32 => {
                let i = scalar.into_int_value();
                self.builder.int_z_extend_or_bit_cast(i, i64_ty, "fu_zext")
            }
            Type::Int64 | Type::UInt64 => {
                // Already i64 (Int64 and UInt64 both map to i64 at the LLVM level).
                scalar.into_int_value()
            }
            Type::Float32 => {
                let f32v = scalar.into_float_value();
                let f64v = self.builder.float_ext(f32v, self.context.f64_type(), "fu_f32ext");
                self.builder.bit_cast(f64v, i64_ty, "fu_f64bits").into_int_value()
            }
            Type::Float64 => {
                let f64v = scalar.into_float_value();
                self.builder.bit_cast(f64v, i64_ty, "fu_f64bits").into_int_value()
            }
            _ => i64_ty.const_zero(),
        };
        let st = self.flat_union_struct_type();
        let s0 = self.builder.insert_value(st.const_zero(), i1_false, 0, "fu_set0").into_struct_value();
        self.builder.insert_value(s0, value_i64, 1, "fu_set1").into_struct_value()
    }

    /// Extract the scalar T from a flat-union struct `{ i1, i64 }`, narrowing to `scalar_ty`.
    pub(crate) fn flat_union_extract_scalar(
        &mut self,
        flat: inkwell::values::StructValue<'ctx>,
        scalar_ty: &Type,
    ) -> BasicValueEnum<'ctx> {
        let raw_i64 = self.builder.extract_value(flat, 1, "fu_val").into_int_value();
        match scalar_ty {
            Type::Bool => {
                self.builder.int_truncate_or_bit_cast(raw_i64, self.context.bool_type(), "fu_bool").into()
            }
            Type::Int8 => self.builder.int_truncate_or_bit_cast(raw_i64, self.context.i8_type(), "fu_i8").into(),
            Type::Int16 => self.builder.int_truncate_or_bit_cast(raw_i64, self.context.i16_type(), "fu_i16").into(),
            Type::Int32 | Type::IntLit(_) => self.builder.int_truncate_or_bit_cast(raw_i64, self.context.i32_type(), "fu_i32").into(),
            Type::UInt8 => self.builder.int_truncate_or_bit_cast(raw_i64, self.context.i8_type(), "fu_u8").into(),
            Type::UInt16 => self.builder.int_truncate_or_bit_cast(raw_i64, self.context.i16_type(), "fu_u16").into(),
            Type::UInt32 => self.builder.int_truncate_or_bit_cast(raw_i64, self.context.i32_type(), "fu_u32").into(),
            Type::Int64 | Type::UInt64 => raw_i64.into(),
            Type::Float32 => {
                let f64_ty = self.context.f64_type();
                let f64v = self.builder.bit_cast(raw_i64, f64_ty, "fu_bitf64").into_float_value();
                self.builder.float_trunc(f64v, self.context.f32_type(), "fu_f32").into()
            }
            Type::Float64 => {
                let f64_ty = self.context.f64_type();
                self.builder.bit_cast(raw_i64, f64_ty, "fu_f64").into()
            }
            _ => raw_i64.into(),
        }
    }

    /// Materialize a flat-union `{ i1, i64 }` struct into a boxed `TaggedVal*` for use at
    /// escape boundaries (e.g. passing to `lin_tagged_to_string`, an intrinsic, or a
    /// runtime-named call that expects a boxed `ptr`).
    ///
    /// If `v` is not a struct (already a ptr), returns it unchanged.
    /// If `v` is a flat-union struct, emits: if is_null → lin_box_null() else lin_box_scalar(val).
    pub(crate) fn materialize_flat_union_if_needed(
        &mut self,
        v: BasicValueEnum<'ctx>,
        lin_ty: &Type,
        llvm_fn: inkwell::values::FunctionValue<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        if !v.is_struct_value() {
            return v;
        }
        let scalar_ty = match Self::flat_union_scalar_type(lin_ty) {
            Some(s) => s,
            None => return v, // not a flat-union type, return as-is
        };
        let flat = v.into_struct_value();
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let is_null = self.builder.extract_value(flat, 0, "mat_isnull").into_int_value();
        let null_bb = self.context.append_basic_block(llvm_fn, "mat_null");
        let val_bb  = self.context.append_basic_block(llvm_fn, "mat_val");
        let mrg_bb  = self.context.append_basic_block(llvm_fn, "mat_mrg");
        self.builder.conditional_branch(is_null, null_bb, val_bb);
        self.builder.position_at_end(null_bb);
        let null_box = self.builder.call(self.rt.box_null, &[], "mat_boxnull")
            .try_as_basic_value().unwrap_basic();
        let null_pred = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(mrg_bb);
        self.builder.position_at_end(val_bb);
        let scalar_val = self.flat_union_extract_scalar(flat, &scalar_ty);
        let scalar_box = self.box_value(scalar_val, &scalar_ty);
        let val_pred = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(mrg_bb);
        self.builder.position_at_end(mrg_bb);
        let phi = self.builder.phi(ptr_ty, "mat_box");
        phi.add_incoming(&[(&null_box, null_pred), (&scalar_box, val_pred)]);
        phi.as_basic_value()
    }

    /// `p`, or a pointer to a constant zero `TaggedVal` (tag `TAG_NULL`, payload 0) when `p` is
    /// null, so the tag and payload can be loaded unconditionally and without a branch.
    pub(crate) fn tagged_or_null_box(&mut self, p: inkwell::values::PointerValue<'ctx>) -> inkwell::values::PointerValue<'ctx> {
        let i64_ty = self.context.i64_type();
        let null_box = match self.module.get_global("lin_null_tagged_val") {
            Some(g) => g,
            None => {
                let ty = i64_ty.array_type(2);
                let g = self.module.add_global(ty, None, "lin_null_tagged_val");
                g.set_initializer(&ty.const_zero());
                g.set_constant(true);
                g.set_linkage(inkwell::module::Linkage::Internal);
                g
            }
        };
        let is_nullptr = self.builder.int_compare(
            inkwell::IntPredicate::EQ,
            self.builder.ptr_to_int(p, i64_ty, "tn_p2i"),
            i64_ty.const_zero(),
            "tn_isnullptr",
        );
        self.builder.select(is_nullptr, null_box.as_pointer_value(), p, "tn_safe").into_pointer_value()
    }

    /// Inline `lin_tagged_eq(p, null)`: true iff `p` is a null pointer or its tag is `TAG_NULL`.
    pub(crate) fn emit_tagged_is_null(&mut self, p: inkwell::values::PointerValue<'ctx>) -> inkwell::values::IntValue<'ctx> {
        let i8_ty = self.context.i8_type();
        let safe = self.tagged_or_null_box(p);
        let tag = self.builder.load(i8_ty, safe, "tn_tag").into_int_value();
        self.builder.int_compare(
            inkwell::IntPredicate::EQ, tag, i8_ty.const_int(TAG_NULL as u64, false), "tn_isnull")
    }

    /// Read a BORROWED `TaggedVal*` (null pointer or `TAG_NULL` meaning absent) holding a
    /// `scalar_ty` payload into a flat `{ i1, i64 }` value. Nothing is allocated or released.
    pub(crate) fn borrowed_tagged_to_flat_union(
        &mut self,
        p: inkwell::values::PointerValue<'ctx>,
        scalar_ty: &Type,
    ) -> BasicValueEnum<'ctx> {
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let safe = self.tagged_or_null_box(p);
        let tag = self.builder.load(i8_ty, safe, "fb_tag").into_int_value();
        let is_null = self.builder.int_compare(
            inkwell::IntPredicate::EQ, tag, i8_ty.const_int(TAG_NULL as u64, false), "fb_isnull");
        let payload_p = unsafe { self.builder.gep(i8_ty, safe, &[i64_ty.const_int(8, false)], "fb_payload_p") };
        let raw = self.builder.load(i64_ty, payload_p, "fb_payload").into_int_value();
        let scalar = match scalar_ty {
            Type::Bool => self.builder.int_truncate_or_bit_cast(raw, self.context.bool_type(), "fb_bool").into(),
            Type::Int8 | Type::UInt8 => self.builder.int_truncate_or_bit_cast(raw, i8_ty, "fb_i8").into(),
            Type::Int16 | Type::UInt16 => self.builder.int_truncate_or_bit_cast(raw, self.context.i16_type(), "fb_i16").into(),
            Type::Int32 | Type::IntLit(_) | Type::UInt32 => {
                self.builder.int_truncate_or_bit_cast(raw, self.context.i32_type(), "fb_i32").into()
            }
            Type::Int64 | Type::UInt64 => raw.into(),
            // Tag-aware (the box may be TAG_FLOAT32 f32-bits or TAG_FLOAT64 f64-bits).
            Type::Float32 => {
                let f64v = self.builder.call(self.rt.unbox_float64, &[safe.into()], "fb_uf64")
                    .try_as_basic_value().unwrap_basic().into_float_value();
                self.builder.float_trunc(f64v, self.context.f32_type(), "fb_f32").into()
            }
            Type::Float64 => self.builder.call(self.rt.unbox_float64, &[safe.into()], "fb_uf64")
                .try_as_basic_value().unwrap_basic(),
            _ => self.builder.bit_cast(raw, self.context.f64_type(), "fb_f64"),
        };
        let flat = self.flat_union_scalar_value(scalar, scalar_ty);
        self.builder.insert_value(flat, is_null, 0, "fb_flat").into_struct_value().into()
    }

    /// Convert a boxed `TaggedVal*` to a flat-union `{ i1, i64 }` struct at a return boundary.
    ///
    /// Emits:
    ///   tag = lin_get_tag(ptr)
    ///   is_null = (tag == TAG_NULL)
    ///   if is_null → release ptr, return { i1=1, i64=0 }
    ///   else       → i64 = lin_unbox_*(ptr), release ptr, return { i1=0, i64=i64 }
    ///
    /// This is the "Return boundary" conversion: a flat-union function that produced its
    /// return value via an opaque box (e.g. `lin_map_get` + `lin_tagged_clone`) needs to
    /// convert at the return site. The owned box is released after unboxing (HARD RC RULE).
    pub(crate) fn build_ptr_to_flat_union(
        &mut self,
        ptr: inkwell::values::PointerValue<'ctx>,
        scalar_ty: &Type,
        llvm_fn: inkwell::values::FunctionValue<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        let i8_ty = self.context.i8_type();
        let tag = self.builder.call(self.rt.get_tag, &[ptr.into()], "fu_tag")
            .try_as_basic_value().unwrap_basic().into_int_value();
        let is_null = self.builder.int_compare(
            inkwell::IntPredicate::EQ, tag,
            i8_ty.const_int(TAG_NULL as u64, false),
            "fu_isnull",
        );
        let null_bb = self.context.append_basic_block(llvm_fn, "fu_ret_null");
        let val_bb  = self.context.append_basic_block(llvm_fn, "fu_ret_val");
        let mrg_bb  = self.context.append_basic_block(llvm_fn, "fu_ret_mrg");
        self.builder.conditional_branch(is_null, null_bb, val_bb);

        // Null arm: release the box, produce {1, 0}.
        self.builder.position_at_end(null_bb);
        self.builder.call(self.rt.tagged_release, &[ptr.into()], "");
        let null_pred = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(mrg_bb);

        // Value arm: unbox scalar, release the box, produce {0, bits}.
        self.builder.position_at_end(val_bb);
        let scalar_llvm = self.unbox_value(ptr.into(), scalar_ty);
        self.builder.call(self.rt.tagged_release, &[ptr.into()], "");
        let scalar_struct = self.flat_union_scalar_value(scalar_llvm, scalar_ty);
        let val_pred = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(mrg_bb);

        // Merge.
        self.builder.position_at_end(mrg_bb);
        let st_ty = self.flat_union_struct_type();
        let phi = self.builder.phi(st_ty, "fu_ret_phi");
        phi.add_incoming(&[
            (&self.flat_union_null_value(), null_pred),
            (&scalar_struct, val_pred),
        ]);
        phi.as_basic_value()
    }

    // ── end VA.1 CPR helpers ───────────────────────────────────────────────────────────────────

    /// Returns the LLVM struct type for a closure header.
    ///
    /// Layout (32 bytes):
    ///   field 0: i32  refcount
    ///   field 1: i32  _pad
    ///   field 2: ptr  fn_ptr
    ///   field 3: ptr  env_ptr
    ///
    /// A trailing u64 env_size lives at offset 24 and is written directly via GEP on the
    /// raw allocation rather than as a struct field, because the closure struct type is
    /// referenced in many places and keeping it to 4 fields keeps all the call-site GEPs
    /// consistent.  The env_size write is done once at closure creation.
    pub(crate) fn closure_struct_type(&self) -> inkwell::types::StructType<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i32_ty = self.context.i32_type();
        self.context.struct_type(&[i32_ty.into(), i32_ty.into(), ptr_ty.into(), ptr_ty.into()], false)
    }

    /// Concrete (non-boxed) reference-counted heap types: the IR lowerer tracks these for
    /// scope-exit release (mirrors `lin_ir`'s `is_rc_type`), and a cell/global holding one
    /// owns an independent reference (the lowerer retains on store). Boxed AnyVal/union/Named
    /// values are excluded: they follow the legacy borrow model where the value's true owner
    /// frees it, so a cell/global must NOT release them on reassignment (double-free).
    ///
    /// This MUST stay in lockstep with `lin_ir::lower::is_rc_type`: codegen releases the old
    /// value on reassignment only for types the lowerer also retained on store. A type present
    /// here but absent there would be released without a matching retain — a refcount underflow.
    /// (`Iterator` IS included: an `Iterator<T>` value is a freshly-materialised heap `LinArray`
    /// — `lin_range`/`lin_iter`/`iterOf` all allocate one with no borrowed alias — so it follows
    /// the same owning model as `Array`. Omitting it leaked every `range(...)`/combinator-iterator
    /// result, since the lowerer then never released it at scope exit.)
    pub(crate) fn ty_is_concrete_rc(ty: &Type) -> bool {
        // PERFORMANCE.md § Nullable sums: a `S | Null` sum value is a raw refcounted `*SumNode` (or null).
        lin_check::classify::classify(ty).is_concrete_rc_codegen()
    }

    /// True when `ty` is a sealed (packed) record carrying at least one HEAP field (String / Array /
    /// Map / nested-sealed — anything `field_slot` classifies as a heap slot). Such a record is a heap-
    /// allocated `lin_sealed_*` struct whose header refcount + per-field heap pointers must be
    /// released (`lin_sealed_release` walks the heap fields). A PURELY-scalar sealed record, by
    /// contrast, holds no owned heap references — it is (or may be) a stack-resident immortal-rc
    /// value, so releasing it is at best a no-op (and may defeat SROA). This distinction is the
    /// basis of the TCO-param carve-out narrowing below.
    pub(crate) fn sealed_record_is_heap_bearing(ty: &Type) -> bool {
        match Self::sealed_fields(ty) {
            Some(fields) => fields.values().any(|fty| Self::field_slot(fty).is_heap()),
            None => false,
        }
    }

    /// Whether user parameter slot `slot` of a self-tail-calling `func`, of an all-scalar sealed record
    /// type, can hold a heap record a back edge stored: some tail call passes it an argument that is
    /// neither the slot's own parameter nor a stack-resident literal (`MakeObject { stack: true }`).
    /// Such a record is released like any other loop-owned value. A slot fed only by stack literals
    /// gets no release, which would keep the stack record from being promoted to registers.
    pub(crate) fn tco_slot_holds_heap_scalar_record(func: &lin_ir::ir::LinFunction, slot: usize, ty: &Type) -> bool {
        use lin_ir::ir::{Instruction, Terminator};
        if Self::sealed_fields(ty).is_none() || Self::sealed_record_is_heap_bearing(ty) {
            return false;
        }
        let Some((param, _)) = func.user_params().get(slot) else { return false };
        let stack_literals: std::collections::HashSet<lin_ir::ir::Temp> = func
            .blocks
            .iter()
            .flat_map(|b| b.instructions.iter())
            .filter_map(|i| match i {
                Instruction::MakeObject { dst, stack: true, .. } => Some(*dst),
                _ => None,
            })
            .collect();
        func.blocks.iter().any(|b| match &b.terminator {
            Terminator::TailCall { args, .. } => args.get(slot).is_some_and(|a| a != param && !stack_literals.contains(a)),
            _ => false,
        })
    }

    /// True if a TCO-loop param of type `ty` holds an owned, heap-refcounted value whose PRIOR
    /// slot value must be released before a tail-call back-edge overwrites it (the per-iteration
    /// TCO leak fix). This is the owning set (`ty_is_concrete_rc` ∪ `is_union_type`) plus
    /// HEAP-BEARING sealed records, but MINUS purely-scalar sealed records.
    ///
    /// Path 9 packs heap-field records (e.g. `Trip { id: String, stops: StopTime[] }`) as
    /// `lin_sealed_*` structs. When such a record is threaded through a self-tail-recursive
    /// param slot, each iteration overwrites the slot with a fresh packed struct WITHOUT releasing
    /// the prior one — the old struct + ALL its heap fields (stopTimes buffer, maps, strings) leak
    /// once per iteration (linear scaling). Including heap-bearing sealed records here arms the
    /// back-edge and loop-exit releases (`emit_tco_release_owned` / `emit_tco_release_exit`) for them
    /// (both route through `emit_release_repr` → `emit_sealed_release`, which decrements the header rc
    /// and walks the heap fields). Whether the loop owns the slot's value is `rc_insert`'s protocol
    /// (`tco_exact_slots` / `TailCall::fresh`).
    ///
    /// A purely scalar sealed record is decided per slot by [`Self::tco_slot_holds_heap_scalar_record`]:
    /// one the escape pass built in a stack slot has no count to drop, one built on the heap does.
    pub(crate) fn tco_param_needs_release(ty: &Type) -> bool {
        if Self::sealed_fields(ty).is_some() {
            // A sealed record participates in TCO param-slot release ONLY when it carries heap
            // fields (those are what leak). Purely-scalar sealed records stay suppressed.
            return Self::sealed_record_is_heap_bearing(ty);
        }
        Self::ty_is_concrete_rc(ty) || Self::is_union_type(ty)
    }

    /// Tag for how a value of `ty` is BOXED as a scalar TaggedVal — i.e. the byte stored in
    /// the tag field and matched by `is`-checks. This must EXACTLY mirror `box_value` /
    /// `tagged_payload_i64` so the runtime reads the payload back the same way it was written.
    ///
/// Floats: Float32 boxes as TAG_FLOAT32 with the exact f32 bits in the payload; Float64 as
    /// TAG_FLOAT64 with f64 bits. `is Float32` / `is Float64` accept EITHER float tag
    /// (`compile_ir_is_type_single`), since a runtime float is one kind regardless of width.
    pub(crate) fn type_tag(ty: &Type) -> u8 {
        match ty {
            Type::Null => TAG_NULL,
            Type::Bool => TAG_BOOL,
            Type::Int8 | Type::Int16 | Type::Int32 | Type::IntLit(_) => TAG_INT32,
            // UInt8/16/32 are zero-extended and boxed as TAG_INT64 (always-positive i64) so
            // a u32 >= 2^31 reads back correctly. Must match box_value / build_tagged_val_alloca.
            Type::UInt8 | Type::UInt16 | Type::UInt32 => TAG_INT64,
            Type::Int64 => TAG_INT64,
            // UInt64 — read back unsigned.
            Type::UInt64 => TAG_UINT64,
            // Float32 boxes exactly as TAG_FLOAT32 (f32 bits); Float64 as TAG_FLOAT64 (f64 bits).
            Type::Float32 => TAG_FLOAT32,
            Type::Float64 => TAG_FLOAT64,
            Type::Str | Type::StrLit(_) => TAG_STR,
            // After Phase 3: non-sealed open objects are TAG_MAP (LinMap); sealed objects are
            // packed structs (TAG_RECORD in union slots). type_tag returns TAG_MAP for both since
            // sealed records boxed into union slots use TAG_RECORD (handled by sealed arm in
            // compile_ir_is_type_single), and open objects are always TAG_MAP.
            Type::Object { .. } => TAG_MAP,
            Type::Map { .. } => TAG_MAP,
            Type::Array(_) | Type::FixedArray(_) | Type::Iterator(_) => TAG_ARRAY,
            Type::Function { .. } => TAG_FUNCTION,
            _ => TAG_NULL,
        }
    }

/// Byte size of `SEALED_HEADER` (refcount u32 + size u32 + heap_desc_ptr u64 + named_desc_ptr u64).
    /// Kept in lockstep with `lin_runtime::sealed::SEALED_HEADER` (24). Sealed-record field payload begins here.
    /// Stage 6a: the 3rd slot (offset 16) is the named descriptor pointer (all fields + names) for TAG_RECORD
    /// field access via `lin_record_get_field`.
    pub(crate) const SEALED_HEADER: u64 = 24;

    /// Immortal-refcount sentinel for STACK-allocated sealed records (sealed-records Stage 4). A
    /// record whose header rc is `>= IMMORTAL_RC` is inert to refcounting: `lin_rc_retain` and
    /// `lin_sealed_release` are no-ops on it (it lives on the stack and is never heap-freed). This
    /// is defense-in-depth — with RC-emission suppression the lowerer omits Retain/Release on a
    /// stack value entirely. MUST stay in lockstep with `lin_runtime::string::IMMORTAL_RC`
    /// (0x8000_0000).
    pub(crate) const SEALED_IMMORTAL_RC: u32 = 0x8000_0000;

    /// True when `ty` is an unboxed scalar field of a sealed record: a fixed-width numeric,
    /// `Bool`, or `IntLit` (Int32 at runtime). Delegates to the canonical definition in
    /// `lin_check::types::Type::is_sealed_scalar_field`.
    pub(crate) fn is_sealed_scalar_field(ty: &Type) -> bool {
        ty.is_sealed_scalar_field()
    }

    /// THE slot classifier (simplification stage 8): which physical slot a record field of type `ty`
    /// occupies. Every per-field decision (descriptor heap kind, named kind, slot size/alignment, who
    /// retains/releases, whether a read is a borrowed `TaggedVal*`) is a `match` on this enum, so a new
    /// slot kind is a compile error at every site instead of a silently missed `if`.
    ///
    /// - `Ptr(_)`: an 8-byte owned pointer (nullable where the type is `T | Null` for a record/sum).
    /// - `Tagged`: a 16-byte inline `TaggedVal` (any other union, `AnyVal`, function, handle).
    /// - `Scalar`: an unboxed value of its natural width (also what a non-field type classifies as;
    ///   `sealed_fields` rules those out upstream).
    pub(crate) fn field_slot(ty: &Type) -> FieldSlot {
        match ty {
            Type::Str | Type::StrLit(_) => FieldSlot::Ptr(PtrSlot::Str),
            Type::Array(_) | Type::FixedArray(_) => FieldSlot::Ptr(PtrSlot::Array),
            // A `{ String: T }` index-signature map is a `*LinMap` owned-pointer heap field.
            Type::Map { .. } => FieldSlot::Ptr(PtrSlot::Map),
            // A nested sealed record (a field whose type is itself sealed-eligible). The recursion
            // bottoms out: a field's eligibility is decided by `sealed_fields` on that field type.
            Type::Object { .. } if Self::sealed_fields(ty).is_some() => FieldSlot::Ptr(PtrSlot::Sealed),
            // A sum-type union: runtime value is a `*SumNode` owned pointer slot.
            Type::Union(_) if Self::is_sum_type(ty) => FieldSlot::Ptr(PtrSlot::SumNode),
            // A NullableRecord `T | Null` where T is a sealed record: physically a nullable
            // `*sealed_T` pointer. Uses the sealed kind: `release_field` and `lin_sealed_release_self`
            // are both null-safe, so a null pointer in the slot is a drop no-op. The retain path
            // (`emit_rc_retain_inline`) is already null-safe. Comes AFTER the sum-type check so a
            // discriminated union with Null variants stays a SumNode, not a NullableRecord.
            Type::Union(_) if Self::nullable_sealed_record_type(ty).is_some() => FieldSlot::Ptr(PtrSlot::Sealed),
            // Named-alias nullable form: `Union([Named(n), Null])` — a self-recursive type alias where
            // `Named("Tree")` is the opaque cycle-breaking ref. By construction the named type seals; we
            // accept it eagerly here (same reasoning as `is_nullable_record_param` in lin-ir). The IR
            // repr pass has already assigned a NullableRecord layout to this position.
            Type::Union(members) if {
                let mut has_named = false;
                let mut ok = true;
                for m in members { match m { Type::Null => {} Type::Named(n) if !Type::is_sum_alias_name(n) => { has_named = true; } _ => { ok = false; break; } } }
                has_named && ok
            } => FieldSlot::Ptr(PtrSlot::Sealed),
            // Stage 7 / D2: a TAGGED field is a 16-byte inline `TaggedVal` slot (see
            // `Type::is_sealed_tagged_field`), released / retained by tag.
            _ if ty.is_sealed_tagged_field() => FieldSlot::Tagged,
            _ => FieldSlot::Scalar,
        }
    }

    /// Descriptor heap-field kind codes. MUST stay in lockstep with `lin_runtime::sealed::KIND_*`.
    pub(crate) const KIND_STRING: u32 = 1;
    pub(crate) const KIND_ARRAY: u32 = 2;
    pub(crate) const KIND_SEALED: u32 = 3;
    /// `{ String: T }` index-signature map heap field (`*LinMap` owned pointer). MUST stay in
    /// lockstep with `lin_runtime::sealed::KIND_MAP`. (Numerically equals `KIND_SUMNODE = 4`, but the
    /// two are in DISJOINT descriptor namespaces — see the runtime const's doc comment.)
    pub(crate) const KIND_MAP: u32 = 4;
    /// Unboxed sum-type (`*SumNode`) field stored in a sealed record. Drop → `lin_sumnode_release_self`.
    /// Transfer → `clone_sumnode`. Freeze → `lin_sumnode_freeze`. MUST stay in lockstep with
    /// `lin_runtime::sealed::KIND_SUMNODE_FIELD`.
    pub(crate) const KIND_SUMNODE_FIELD: u32 = 5;
    /// Inline 16-byte `TaggedVal` field slot. MUST stay in lockstep with
    /// `lin_runtime::sealed::KIND_TAGGED`.
    pub(crate) const KIND_TAGGED: u32 = 6;

    /// NAMED full-field descriptor kind codes — canonical definitions live in `lin_common::tags`.
    /// Re-exported here as associated constants for call-site clarity. The boxing each code implies
    /// matches `type_tag` / `box_value` exactly (so a materialized field reads back identically to a
    /// directly-boxed value).
    pub(crate) const NKIND_INT32: u32 = lin_common::tags::NKIND_INT32;
    pub(crate) const NKIND_INT64: u32 = lin_common::tags::NKIND_INT64;
    pub(crate) const NKIND_UINT64: u32 = lin_common::tags::NKIND_UINT64;
    pub(crate) const NKIND_FLOAT64: u32 = lin_common::tags::NKIND_FLOAT64;
    pub(crate) const NKIND_FLOAT32: u32 = lin_common::tags::NKIND_FLOAT32;
    pub(crate) const NKIND_BOOL: u32 = lin_common::tags::NKIND_BOOL;
    pub(crate) const NKIND_STRING: u32 = lin_common::tags::NKIND_STRING;
    pub(crate) const NKIND_ARRAY: u32 = lin_common::tags::NKIND_ARRAY;
    pub(crate) const NKIND_SEALED: u32 = lin_common::tags::NKIND_SEALED;
    pub(crate) const NKIND_MAP: u32 = lin_common::tags::NKIND_MAP;
    /// SumNode pointer field in named descriptor. On materialize: `lin_sumnode_materialize` → TAG_MAP.
    pub(crate) const NKIND_SUMNODE: u32 = lin_common::tags::NKIND_SUMNODE;
    /// Narrow unsigned ints — native physical width; zero-extended to i64 on dynamic read (TAG_INT64).
    pub(crate) const NKIND_UINT32: u32 = lin_common::tags::NKIND_UINT32;
    pub(crate) const NKIND_UINT16: u32 = lin_common::tags::NKIND_UINT16;
    pub(crate) const NKIND_UINT8:  u32 = lin_common::tags::NKIND_UINT8;
    /// Narrow signed ints — native physical width; sign-extended to i32 on dynamic read (TAG_INT32).
    pub(crate) const NKIND_INT16:  u32 = lin_common::tags::NKIND_INT16;
    pub(crate) const NKIND_INT8:   u32 = lin_common::tags::NKIND_INT8;
    pub(crate) const NKIND_TAGGED: u32 = lin_common::tags::NKIND_TAGGED;

    /// The NAMED-descriptor kind for `ty` (a sealed-record field). Covers every permissible sealed
    /// field — scalar OR heap. Returns `None` only for a type that is not a valid sealed field (which
    /// `sealed_fields` already rules out upstream). Mirrors `type_tag`'s boxing choices.
    pub(crate) fn sealed_named_field_kind(ty: &Type) -> Option<u32> {
        match Self::field_slot(ty) {
            FieldSlot::Tagged => Some(Self::NKIND_TAGGED),
            FieldSlot::Ptr(k) => Some(k.named_kind()),
            FieldSlot::Scalar => Self::scalar_named_kind(ty),
        }
    }

    /// The named-descriptor kind of an unboxed scalar slot (`None` for a type that is not one).
    fn scalar_named_kind(ty: &Type) -> Option<u32> {
        match ty {
            Type::Bool => Some(Self::NKIND_BOOL),
            // Int8/Int16 occupy 1/2-byte slots in the packed struct (physical i8/i16). The dynamic
            // boxing path sign-extends to i32 and uses TAG_INT32 (matching type_tag / box_value).
            // Distinct from NKIND_INT32 so nkind_size_align returns (1,1)/(2,2) and
            // struct_size_from_named_desc / sealed_elem_payload_to_record_box use the correct slot size.
            Type::Int8 => Some(Self::NKIND_INT8),
            Type::Int16 => Some(Self::NKIND_INT16),
            Type::Int32 | Type::IntLit(_) => Some(Self::NKIND_INT32),
            // Pure IntLit-union: stored as i32 in the sealed slot, boxed as TAG_INT32 on
            // materialize — same runtime kind as Int32/IntLit.
            Type::Union(_) if ty.is_pure_int_lit_union() => Some(Self::NKIND_INT32),
            Type::Int64 => Some(Self::NKIND_INT64),
            // UInt8/UInt16/UInt32 occupy 1/2/4-byte slots in the packed struct (native unsigned widths).
            // The dynamic boxing path zero-extends to i64 and uses TAG_INT64 (matching type_tag /
            // box_value for UInt8/16/32). Distinct from NKIND_INT64 so nkind_size_align returns
            // (1,1)/(2,2)/(4,4) and the materializer reads the correct slot width.
            Type::UInt8 => Some(Self::NKIND_UINT8),
            Type::UInt16 => Some(Self::NKIND_UINT16),
            Type::UInt32 => Some(Self::NKIND_UINT32),
            Type::UInt64 => Some(Self::NKIND_UINT64),
            // Float32 occupies a 4-byte slot in the packed struct (physical f32). The dynamic boxing
            // path fpext's to f64 and uses TAG_FLOAT64 (matching type_tag / box_value). Distinct from
            // NKIND_FLOAT64 so nkind_size_align returns (4,4) and struct_size_from_named_desc
            // reconstructs the correct slot size instead of over-sizing to 8 bytes.
            Type::Float32 => Some(Self::NKIND_FLOAT32),
            Type::Float64 => Some(Self::NKIND_FLOAT64),
            _ => None,
        }
    }

    /// THE sealed-record gate. Delegates to the canonical `Type::sealed_fields`
    /// (`lin_check::types`). See that function for the full contract and fail-safe semantics.
    pub(crate) fn sealed_fields(ty: &Type) -> Option<&indexmap::IndexMap<String, Type>> {
        Type::sealed_fields(ty)
    }

    /// Backwards-compatible alias; delegates to `sealed_fields`.
    pub(crate) fn sealed_scalar_fields(ty: &Type) -> Option<&indexmap::IndexMap<String, Type>> {
        Self::sealed_fields(ty)
    }

    /// Byte width of a field SLOT in a sealed record. A scalar occupies its natural width (1/2/4/8);
    /// a HEAP field occupies an 8-byte pointer slot. Used by both layout and size.
    pub(crate) fn sealed_slot_size(fty: &Type) -> u64 {
        match Self::field_slot(fty) {
            // A tagged field is a 16-byte inline `TaggedVal` slot (8-aligned: see `sealed_slot_align`).
            FieldSlot::Tagged => 16,
            // A heap field: an owned pointer slot.
            FieldSlot::Ptr(_) => 8,
            // Pure IntLit-union: stored as i32 (4 bytes). bit_width() returns None for Union, so
            // it must be special-cased before the fallback to avoid a wrong 1-byte slot.
            FieldSlot::Scalar if fty.is_pure_int_lit_union() => 4,
            FieldSlot::Scalar => fty.bit_width().map(|b| (b as u64) / 8).unwrap_or(1).max(1),
        }
    }

    /// Alignment of a field slot: its natural width, except a 16-byte tagged slot which is 8-aligned.
    fn sealed_slot_align(fty: &Type) -> u64 {
        Self::sealed_slot_size(fty).min(8)
    }

    /// Byte offset (from the struct base, including the header) of `field` within a sealed record,
    /// and the total struct byte size. Fields are packed in declaration order with NATURAL alignment
    /// (each slot aligned to its own width — heap pointer slots to 8); the struct is padded to an
    /// 8-byte multiple so arrays/successive allocs stay aligned. Returns `(offset_of_field,
    /// total_size)`. Panics if `field` is not in the record (a compile error rules this out upstream).
    pub(crate) fn sealed_field_layout(fields: &indexmap::IndexMap<String, Type>, field: &str) -> (u64, u64) {
        let mut offset = Self::SEALED_HEADER;
        let mut found: Option<u64> = None;
        for (k, fty) in fields.iter() {
            let sz = Self::sealed_slot_size(fty);
            let align = Self::sealed_slot_align(fty); // natural alignment (1/2/4/8; a tagged slot is 8)
            offset = (offset + align - 1) / align * align;
            if k == field {
                found = Some(offset);
            }
            offset += sz;
        }
        let total = (offset + 7) / 8 * 8;
        (found.unwrap_or_else(|| panic!("sealed_field_layout: field {field:?} not in record")), total)
    }

    /// Total byte size of a sealed record (header + packed fields, padded to 8).
    pub(crate) fn sealed_struct_size(fields: &indexmap::IndexMap<String, Type>) -> u64 {
        let mut offset = Self::SEALED_HEADER;
        for fty in fields.values() {
            let sz = Self::sealed_slot_size(fty);
            let align = Self::sealed_slot_align(fty);
            offset = (offset + align - 1) / align * align;
            offset += sz;
        }
        (offset + 7) / 8 * 8
    }

    // Note: the inline sealed-record-array `elem_tag` sentinel (0xFE) is only ever produced by the
    // runtime (`frozen()` repack, thread transfer, detached projection copies). Compiled code
    // allocates 0xFD arrays and reads dispatch on the runtime `elem_tag`.

    /// Does `box_value(v, ty)` produce a FRESH +1-owned heap value (which the boxing caller must
    /// later `tagged_release` to reclaim), as opposed to wrapping a BORROWED inner pointer in a box
    /// shell (which the caller frees with `lin_tagged_free_box`, leaving the borrowed inner alone)?
    ///
    /// `box_value` MATERIALIZES — i.e. allocates a fresh +1 — only for nested SEALED records
    /// (`Type::Object` with sealed fields) → fresh boxed `LinMap` (`sealed_materialize_to_map`).
    ///
    /// For sealed-record ARRAYS (Stage-2a: 0xFD pointer-backed), `box_value` calls `lin_box_array`
    /// which wraps the raw `LinArray*` pointer directly (BORROWED, no retain and no fresh
    /// materialization). The `else if is_heap` branch (free box shell only via `lin_tagged_free_box`)
    /// is the correct cleanup path for sealed-array heap fields — NOT `tagged_release`.
    ///
    /// For every other heap field (plain String, plain/flat Array, Map) `box_value` also boxes the
    /// borrowed pointer with no retain.
    ///
    /// This is the single source of truth for the sealed→AnyVal materializers' post-`object_set_fresh`
    /// cleanup (`sealed_materialize_to_object`): a fresh-owned inner needs a full `tagged_release`;
    /// a borrowed inner needs only the box shell freed. Getting this wrong UAF-s the sealed array
    /// (the RAPTOR `Trip { stopTimes: StopTime[] }` shape and the `unionproj3.lin` TCO crash).
    ///
    /// NOTE: a raw NullableRecord (`{…sealed…} | Null`) boxed via `box_value_repr(.., true)` is also
    /// a fresh +1 (`box_nullable_record`); callers that box through that path must treat it as fresh
    /// themselves (the type alone cannot say — an already-boxed value of the same type is borrowed).
    pub(crate) fn box_value_yields_fresh_owned(ty: &Type) -> bool {
        // Nested sealed record: materialized to a fresh boxed object. NOT sealed-record arrays:
        // Stage-2a changed box_value for those to lin_box_array (borrowed pointer, no fresh alloc).
        // Sum type: box_value materializes *SumNode → fresh LinMap (via sumnode_materialize_to_object),
        // boxes as TAG_MAP → fresh +1. Same lifecycle as sealed-record materialization.
        (matches!(ty, Type::Object { .. }) && Self::sealed_fields(ty).is_some())
            || (matches!(ty, Type::Union(_)) && Self::is_sum_type(ty))
            // Self-recursive Named nullable record: `box_value` wraps a retained struct as TAG_RECORD.
            || Self::is_named_nullable_union(ty)
    }

    /// THE sealed-record-ARRAY gate. Delegates to the canonical `Type::sealed_array_elem`
    /// (`lin_check::types`). See that function for the full contract and fail-safe semantics.
    pub(crate) fn sealed_array_elem(ty: &Type) -> Option<&indexmap::IndexMap<String, Type>> {
        Type::sealed_array_elem(ty)
    }

    // ── Unboxed tagged sum type (`SumNode`) — unboxed-sumtype Stage 1 ─────────────────────────────
    //
    // A sum type `type T = A | B | …` where every variant is a sealed record sharing a distinct
    // StrLit discriminant and (Stage 1) every OTHER field is an unboxed scalar gets the `SumNode`
    // representation (`lin_runtime::sumnode`). NON-RECURSIVE, SCALAR-ONLY this stage: any variant
    // with a heap/Named/union/nested-record field → fall back to the BOXED union (fail-safe).

    /// SumNode header bytes: `u32 rc | u32 size | u64 desc_ptr | u32 tag | u32 _pad`. Payload begins
    /// at offset 24. Kept in lockstep with `lin_runtime::sumnode::SUMNODE_HEADER`.
    pub(crate) const SUMNODE_HEADER: u64 = 24;
    /// Byte offset of the inline discriminant tag. Lockstep with `sumnode::SUMNODE_TAG_OFFSET`.
    pub(crate) const SUMNODE_TAG_OFFSET: u64 = 16;

    /// Descriptor kind code for a RECURSIVE child (`*SumNode`) slot of a sum-type variant
    /// (unboxed-sumtype Stage 2). MUST stay in lockstep with `lin_runtime::sumnode::KIND_SUMNODE`.
    pub(crate) const KIND_SUMNODE: u32 = 4;
    /// A `{ String: T }` map field of a sum variant. MUST stay in lockstep with `lin_runtime::sumnode::KIND_VARIANT_MAP`.
    pub(crate) const KIND_VARIANT_MAP: u32 = 7;

    /// True when `ty` is a permissible scalar field of a Stage-1 sum-type variant. Delegates to
    /// `Type::is_sealed_scalar_field` (the canonical definition in `lin_check::types`).
    pub(crate) fn is_sum_scalar_field(ty: &Type) -> bool {
        ty.is_sealed_scalar_field()
    }

    /// The UNIQUE recursive self-reference name of a candidate sum union. Delegates to the
    /// canonical `Type::sum_recursive_self_name` (`lin_check::types`).
    pub(crate) fn sum_recursive_self_name(ty: &Type) -> Option<String> {
        Type::sum_recursive_self_name(ty)
    }

    /// True when `fty` is a recursive self-child field: a `Type::Named(self_name)` slot, or a
    /// NULLABLE one (`Named(self_name) | Null`, PERFORMANCE.md § Nullable sum children) — both are an 8-byte `*SumNode` slot (the
    /// nullable one may hold null; the drop/freeze/clone walks are null-safe). Use
    /// [`Self::is_sum_nullable_child`] where null needs its own arm (materialize, project).
    pub(crate) fn is_sum_recursive_child(fty: &Type, self_name: &str) -> bool {
        matches!(fty, Type::Named(n) if n == self_name) || Self::is_sum_nullable_child(fty, self_name)
    }

    /// True when `fty` is a NULLABLE RECORD slot of a sum variant (PERFORMANCE.md § Nullable record fields in sums): `P | Null` with `P` a
    /// sealed record (resolved), or the `Named(n) | Null` self-reference of a variant record's own
    /// alias. The slot holds a raw nullable `*sealed P` (`KIND_SEALED`). Callers test
    /// [`Self::is_sum_recursive_child`] FIRST: a nullable SUM child is also `Named(n) | Null`.
    pub(crate) fn is_sum_nullable_record_field(fty: &Type) -> bool {
        Self::nullable_sealed_record_type(fty).is_some() || Self::is_named_nullable_union(fty)
    }

    /// The record of a nullable record slot of a sum variant (PERFORMANCE.md § Nullable record fields in sums): the resolved `P` of a
    /// `P | Null` field, or — for a variant record's own `Named(n) | Null` — the enclosing
    /// variant itself (`variant_full`, its fields including the discriminant). The sum gate only
    /// admits a `Named(n) | Null` slot whose `n` is that variant's own record, so no name lookup
    /// (which may miss an imported alias) is needed. Returns a label and the record's fields.
    pub(crate) fn sum_nullable_record_slot(
        fty: &Type,
        variant_full: &indexmap::IndexMap<String, Type>,
    ) -> Option<(String, indexmap::IndexMap<String, Type>)> {
        if let Some(f) = Self::nullable_sealed_record_type(fty) {
            return Some(("anon".to_string(), f.clone()));
        }
        let Type::Union(ms) = fty else { return None };
        let n = ms.iter().find_map(|m| if let Type::Named(n) = m { Some(n.clone()) } else { None })?;
        Some((n, variant_full.clone()))
    }

    /// True when `fty` is a NULLABLE recursive self-child slot (`Named(self_name) | Null`) of an
    /// eligible sum — the sum gate admits that shape only when `self_name` names the sum itself.
    pub(crate) fn is_sum_nullable_child(fty: &Type, self_name: &str) -> bool {
        Type::is_nullable_named(fty, self_name)
    }

    /// THE Stage-1 sum-type gate. Delegates to the canonical `Type::sum_type_discriminant`
    /// (`lin_check::types`). See that function for the full contract.
    pub(crate) fn sum_type_discriminant(ty: &Type) -> Option<String> {
        Type::sum_type_discriminant(ty)
    }

    /// True when `ty` is a Stage-1-eligible unboxed sum type. Delegates to `Type::sum_type_eligible`.
    pub(crate) fn is_sum_type(ty: &Type) -> bool {
        Type::sum_type_eligible(ty)
    }

    /// True when `ty` is `Union([Named(n), Null])` — a self-recursive Named alias union where the
    /// sealed fields cannot be resolved (Named isn't an inlined Object). A PackedStruct → Named-nullable
    /// coerce is a pass-through ONLY when the source has exactly the named record's layout;
    /// otherwise `compile_ir_coerce` re-projects it into a fresh struct (#481). The layout lives in
    /// codegen's `named_records`, so the conversion table cannot tell the two apart.
    pub(crate) fn is_named_nullable_union(ty: &Type) -> bool {
        lin_check::classify::is_named_nullable_union(ty)
    }

    /// Stage-3 NullableRecord gate. Delegates to the canonical `Type::nullable_sealed_record`
    /// (`lin_check::types`). See that function for the full contract.
    pub(crate) fn nullable_sealed_record_type(ty: &Type) -> Option<&indexmap::IndexMap<String, Type>> {
        Type::nullable_sealed_record(ty)
    }

    /// PERFORMANCE.md § Nullable sums NullableSumNode gate: `Some(S)` iff `ty` is an eligible sum `S` plus `Null`
    /// (flattened or nested). Delegates to the canonical `Type::nullable_sum`.
    pub(crate) fn nullable_sum_type(ty: &Type) -> Option<Type> {
        Type::nullable_sum(ty)
    }

/// The PAYLOAD field map of one variant (the discriminant key removed — it is the inline tag).
    /// Only the scalar fields remain. Declaration order is preserved (the layout key).
    pub(crate) fn sumnode_variant_payload_fields(
        variant: &indexmap::IndexMap<String, Type>,
        disc_key: &str,
    ) -> indexmap::IndexMap<String, Type> {
        variant
            .iter()
            .filter(|(k, _)| k.as_str() != disc_key)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// `Union([Named(n), Null])` where `n` names a registered sum/union alias: an 8-byte nullable
    /// pointer slot inside a sum node (PERFORMANCE.md § Nullable sum children nullable child). Outside a sum node such a slot is NOT a
    /// sealed-record pointer (#224), which is why `field_slot` no longer claims it.
    pub(crate) fn is_nullable_sum_alias_ref(fty: &Type) -> bool {
        let Type::Union(ms) = fty else { return false };
        let mut named = false;
        for m in ms {
            match m {
                Type::Null => {}
                Type::Named(n) if Type::is_sum_alias_name(n) => named = true,
                _ => return false,
            }
        }
        named
    }

    /// Byte width of one variant-payload field SLOT. A scalar occupies its natural width (1/2/4/8); a
    /// RECURSIVE child (`Type::Named`, Stage 2) occupies an 8-byte `*SumNode` pointer slot. A HEAP
    /// field (String/Array/nested-sealed, Stage 3) occupies an 8-byte owned pointer slot (same as the
    /// recursive child — both are RC heap pointers). Scalars use their natural width.
    pub(crate) fn sumnode_slot_size(fty: &Type) -> u64 {
        if matches!(fty, Type::Named(_)) || Type::nullable_sum(fty).is_some() || Self::is_nullable_sum_alias_ref(fty) {
            // recursive child: owned *SumNode pointer slot. A NULLABLE child (PERFORMANCE.md § Nullable sum children) is the same
            // slot — `Named(self) | Null` (KIND_SEALED below would agree) or, in a narrowed
            // variant whose child the checker unrolled, the `S | Null` union itself.
            8
        } else if Self::field_slot(fty).is_tagged() {
            16 // inline `TaggedVal` slot (8-aligned)
        } else if Self::field_slot(fty).is_heap() && !Self::is_sum_scalar_field(fty) {
            8 // heap field (String/Array/nested-sealed): owned heap pointer slot (Stage 3)
        } else if fty.is_pure_int_lit_union() || matches!(fty, Type::IntLit(_)) {
            4 // stored as i32, like a sealed record field; `bit_width()` is None for a union
        } else {
            fty.bit_width().map(|b| (b as u64) / 8).unwrap_or(1).max(1)
        }
    }

    /// `offset` rounded up to the alignment of a `size`-byte slot: natural alignment, capped at 8
    /// (a 16-byte tagged slot is 8-aligned).
    fn sumnode_align_to_slot(offset: u64, size: u64) -> u64 {
        let al = size.min(8);
        (offset + al - 1) / al * al
    }

    /// Byte offset (from the node base, INCLUDING the 24-byte header) of `field` within a variant's
    /// payload, packed in declaration order with natural alignment. The header end (offset 24) is the
    /// payload base. Returns the field offset. Panics if `field` is not in the payload.
    pub(crate) fn sumnode_field_offset(
        payload_fields: &indexmap::IndexMap<String, Type>,
        field: &str,
    ) -> u64 {
        let mut offset = Self::SUMNODE_HEADER;
        for (k, fty) in payload_fields.iter() {
            let sz = Self::sumnode_slot_size(fty);
            offset = Self::sumnode_align_to_slot(offset, sz);
            if k == field {
                return offset;
            }
            offset += sz;
        }
        panic!("sumnode_field_offset: field {field:?} not in variant payload")
    }

    /// Byte size of one variant's node (header + that variant's packed payload, padded to 8).
    pub(crate) fn sumnode_variant_size(payload_fields: &indexmap::IndexMap<String, Type>) -> u64 {
        let mut offset = Self::SUMNODE_HEADER;
        for fty in payload_fields.values() {
            let sz = Self::sumnode_slot_size(fty);
            offset = Self::sumnode_align_to_slot(offset, sz);
            offset += sz;
        }
        (offset + 7) / 8 * 8
    }

    /// The total (max-variant-sized) node byte size for a whole sum type. Every variant fits in one
    /// fixed-size node. `ty` must be a sum type (`is_sum_type`).
    pub(crate) fn sumnode_total_size(ty: &Type) -> u64 {
        let canon = Type::sum_canon(ty);
        let ty = &canon;
        let key = Self::sum_type_discriminant(ty).expect("sumnode_total_size on non-sum type");
        let variants = match ty {
            Type::Union(vs) => vs,
            _ => unreachable!(),
        };
        let mut max = Self::SUMNODE_HEADER;
        for v in variants {
            if let Type::Object { fields, .. } = v {
                let payload = Self::sumnode_variant_payload_fields(fields, &key);
                max = max.max(Self::sumnode_variant_size(&payload));
            }
        }
        max
    }

    /// The dense variant tag (declaration order) for the variant whose discriminant value is `disc`.
    pub(crate) fn sumnode_variant_tag(ty: &Type, disc: &str) -> Option<u32> {
        let canon = Type::sum_canon(ty);
        let ty = &canon;
        let key = Self::sum_type_discriminant(ty)?;
        let variants = match ty {
            Type::Union(vs) => vs,
            _ => return None,
        };
        for (i, v) in variants.iter().enumerate() {
            if let Type::Object { fields, .. } = v {
                if let Some(Type::StrLit(s)) = fields.get(&key) {
                    if s == disc {
                        return Some(i as u32);
                    }
                }
            }
        }
        None
    }

    /// The payload field map of the variant whose discriminant value is `disc`.
    pub(crate) fn sumnode_variant_by_disc(
        ty: &Type,
        disc: &str,
    ) -> Option<indexmap::IndexMap<String, Type>> {
        let canon = Type::sum_canon(ty);
        let ty = &canon;
        let key = Self::sum_type_discriminant(ty)?;
        let variants = match ty {
            Type::Union(vs) => vs,
            _ => return None,
        };
        for v in variants {
            if let Type::Object { fields, .. } = v {
                if let Some(Type::StrLit(s)) = fields.get(&key) {
                    if s == disc {
                        return Some(Self::sumnode_variant_payload_fields(fields, &key));
                    }
                }
            }
        }
        None
    }

    /// Returns true when the element type maps to a flat unboxed scalar array.
    /// Only concrete fixed-width numeric scalars qualify — not Bool (stored as i1,
    /// awkward to pack densely), not pointers, not unions.
    pub(crate) fn is_flat_scalar(ty: &Type) -> bool {
        matches!(ty,
            Type::Int8 | Type::UInt8 |
            Type::Int16 | Type::UInt16 |
            Type::Int32 | Type::UInt32 |
            Type::Int64 | Type::UInt64 |
            Type::Float32 | Type::Float64
        )
    }

    /// The runtime FLAT-array `elem_tag` byte for a flat scalar element type — the distinct flat
    /// element tag (e.g. UInt8 → TAG_UINT8, UInt32 → TAG_UINT32), NOT the boxed-scalar tag
    /// (`type_tag`, which collapses UInt8/16/32 onto TAG_INT64). Used when building a flat scalar
    /// array directly (e.g. `lin_keys_flat`), where the element width must round-trip through the
    /// `lin_flat_array_get_<suffix>` / `lin_array_free` width dispatch (`flat_elem_size_align`).
    pub(crate) fn flat_elem_tag(&self, ty: &Type) -> u8 {
        match ty {
            Type::Int8 => TAG_INT8,
            Type::UInt8 => TAG_UINT8,
            Type::Int16 => TAG_INT16,
            Type::UInt16 => TAG_UINT16,
            Type::Int32 => TAG_INT32,
            Type::UInt32 => TAG_UINT32,
            Type::Int64 => TAG_INT64,
            Type::UInt64 => TAG_UINT64,
            Type::Float32 => TAG_FLOAT32,
            Type::Float64 => TAG_FLOAT64,
            _ => unreachable!("flat_elem_tag called with non-flat-scalar type"),
        }
    }

    /// Suffix used in runtime function names for flat array variants.
    pub(crate) fn flat_suffix(ty: &Type) -> &'static str {
        match ty {
            Type::Int8 => "i8",
            Type::UInt8 => "u8",
            Type::Int16 => "i16",
            Type::UInt16 => "u16",
            Type::Int32 => "i32",
            Type::UInt32 => "u32",
            Type::Int64 => "i64",
            Type::UInt64 => "u64",
            Type::Float32 => "f32",
            Type::Float64 => "f64",
            _ => unreachable!("flat_suffix called with non-scalar type"),
        }
    }

    /// Narrow/widen an integer value to the integer width of `target_ty`. Non-integer
    /// values and non-integer targets are returned unchanged. Used to reconcile a runtime
    /// intrinsic that returns a fixed width (e.g. lin_array_length → i64) with a declared
    /// result type of a different width (e.g. Int32).
    pub(crate) fn coerce_int_width(&self, val: BasicValueEnum<'ctx>, target_ty: &Type) -> BasicValueEnum<'ctx> {
        if !val.is_int_value() || !target_ty.is_integer() {
            return val;
        }
        let iv = val.into_int_value();
        let target_llvm = self.llvm_type(target_ty).into_int_type();
        let iv_bits = iv.get_type().get_bit_width();
        let tgt_bits = target_llvm.get_bit_width();
        if tgt_bits == iv_bits {
            val
        } else if tgt_bits > iv_bits {
            if target_ty.is_signed() {
                self.builder.int_s_extend(iv, target_llvm, "ir_len_sext").into()
            } else {
                self.builder.int_z_extend(iv, target_llvm, "ir_len_zext").into()
            }
        } else {
            self.builder.int_truncate(iv, target_llvm, "ir_len_trunc").into()
        }
    }


}
/// Which owned-pointer kind an 8-byte record slot holds (see [`FieldSlot`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PtrSlot {
    /// `*LinString`
    Str,
    /// `*LinArray` (flat, boxed or packed-record array)
    Array,
    /// `*LinMap` (`{ String: T }`)
    Map,
    /// a nested packed record, or a nullable one (`T | Null`: the same pointer, possibly null)
    Sealed,
    /// a `*SumNode` (also a nullable one)
    SumNode,
}

impl PtrSlot {
    /// The heap-descriptor kind code (`lin_runtime::sealed::KIND_*`).
    pub(crate) fn heap_kind(self) -> u32 {
        match self {
            PtrSlot::Str => Codegen::KIND_STRING,
            PtrSlot::Array => Codegen::KIND_ARRAY,
            PtrSlot::Map => Codegen::KIND_MAP,
            PtrSlot::Sealed => Codegen::KIND_SEALED,
            PtrSlot::SumNode => Codegen::KIND_SUMNODE_FIELD,
        }
    }

    /// The named-descriptor kind code (`lin_common::tags::NKIND_*`).
    pub(crate) fn named_kind(self) -> u32 {
        match self {
            PtrSlot::Str => Codegen::NKIND_STRING,
            PtrSlot::Array => Codegen::NKIND_ARRAY,
            PtrSlot::Map => Codegen::NKIND_MAP,
            PtrSlot::Sealed => Codegen::NKIND_SEALED,
            PtrSlot::SumNode => Codegen::NKIND_SUMNODE,
        }
    }
}

/// The physical slot a record field occupies (`Codegen::field_slot`). The ONE classification every
/// per-field decision derives from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FieldSlot {
    /// An unboxed scalar of its natural width (no reference counting).
    Scalar,
    /// An 8-byte owned pointer (retain on store, release on drop; null-safe).
    Ptr(PtrSlot),
    /// A 16-byte inline `TaggedVal` (copied/retained/released by tag; its address is a borrowed box).
    Tagged,
}

impl FieldSlot {
    /// The heap-descriptor kind, `None` for a scalar slot.
    pub(crate) fn heap_kind(self) -> Option<u32> {
        match self {
            FieldSlot::Scalar => None,
            FieldSlot::Ptr(k) => Some(k.heap_kind()),
            FieldSlot::Tagged => Some(Codegen::KIND_TAGGED),
        }
    }

    /// True for a 16-byte inline `TaggedVal` slot.
    pub(crate) fn is_tagged(self) -> bool {
        self == FieldSlot::Tagged
    }

    /// True for any slot that owns heap data (a pointer or a tagged slot).
    pub(crate) fn is_heap(self) -> bool {
        !matches!(self, FieldSlot::Scalar)
    }
}

#[cfg(test)]
mod slot_tests {
    use super::*;
    use indexmap::IndexMap;

    fn rec(fields: &[(&str, Type)]) -> Type {
        let mut m = IndexMap::new();
        for (k, t) in fields {
            m.insert(k.to_string(), t.clone());
        }
        Type::sealed_object(m)
    }

    #[test]
    fn classification_is_total_and_consistent() {
        let nested = rec(&[("x", Type::Int32)]);
        let cases: Vec<(Type, FieldSlot, u64)> = vec![
            (Type::Int32, FieldSlot::Scalar, 4),
            (Type::Int64, FieldSlot::Scalar, 8),
            (Type::Bool, FieldSlot::Scalar, 1),
            (Type::Str, FieldSlot::Ptr(PtrSlot::Str), 8),
            (Type::Array(Box::new(Type::Int32)), FieldSlot::Ptr(PtrSlot::Array), 8),
            (nested.clone(), FieldSlot::Ptr(PtrSlot::Sealed), 8),
            (Type::Union(vec![nested, Type::Null]), FieldSlot::Ptr(PtrSlot::Sealed), 8),
            (Type::Union(vec![Type::Str, Type::Null]), FieldSlot::Tagged, 16),
            (Type::Union(vec![Type::Int32, Type::Null]), FieldSlot::Tagged, 16),
            (Type::TypeVar(u32::MAX), FieldSlot::Tagged, 16),
        ];
        for (ty, want, size) in cases {
            let got = Codegen::field_slot(&ty);
            assert_eq!(got, want, "{ty:?}");
            assert_eq!(Codegen::sealed_slot_size(&ty), size, "{ty:?}");
            assert!(Codegen::sealed_named_field_kind(&ty).is_some(), "{ty:?}");
            assert_eq!(got.heap_kind().is_some(), got.is_heap(), "{ty:?}");
        }
        for k in [PtrSlot::Str, PtrSlot::Array, PtrSlot::Map, PtrSlot::Sealed, PtrSlot::SumNode] {
            assert_ne!(k.heap_kind(), Codegen::KIND_TAGGED);
            assert_ne!(k.named_kind(), Codegen::NKIND_TAGGED);
        }
    }
}

/// How a value reaches a record slot (`Codegen::store_field_slot`).
#[derive(Clone, Copy)]
pub(crate) struct SlotStore {
    /// The caller hands over a +1 it will not release itself (a fresh literal field): an OWNED value is
    /// moved into the slot (or released, for a tagged slot, which copies).
    pub owned: bool,
    /// The slot already holds a value that must be released (a field write; a fresh struct's slot is empty).
    pub replace_old: bool,
    /// The value is a RAW nullable record pointer (boxed fresh before a tagged slot copies it).
    pub raw_nullable_record: bool,
}
