use super::builder_ext::BuilderExt;
use inkwell::basic_block::BasicBlock;
use inkwell::values::{BasicValueEnum, PointerValue};
use inkwell::{AddressSpace, IntPredicate};

use lin_check::types::Type;
use lin_ir::ir as lir;
use super::Codegen;
use super::data::KeepSum;
use lin_common::tags::{TAG_NULL, TAG_RECORD, TAG_MAP, TAG_SUMNODE, TAG_FLOAT32, TAG_FLOAT64, TAG_BIGNUM, TAG_DECIMAL, TAG_TAR_ENTRY};

/// `LIN_VERIFY_STATIC_IS=1`: compile every statically decided `is` test with the structural probe
/// beside it and abort at run time when the two disagree.
pub(crate) fn verify_static_is() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LIN_VERIFY_STATIC_IS").is_some_and(|v| v != "0"))
}

/// `LIN_VERIFY_ARRAY_FORM=1`: compile every sum-array element read with a report of each in-bounds
/// element that is not a packed node of the array's sum type (#883).
pub(crate) fn verify_array_form() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LIN_VERIFY_ARRAY_FORM").is_some_and(|v| v != "0"))
}

/// Whether this compiler run is one the verifier jobs use: a debug build of `lin` (how the test suite
/// runs) or any of `LIN_VERIFY_ARRAY_FORM` / `LIN_VERIFY_RC` / `LIN_VERIFY_IMMUT` set. Facts the optimiser
/// is told by `unreachable` (an exhaustive sum switch's tag range) trap instead there, so a
/// representation bug that breaks them is caught rather than turned into undefined behaviour.
pub(crate) fn verifier_mode() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        cfg!(debug_assertions)
            || ["LIN_VERIFY_ARRAY_FORM", "LIN_VERIFY_RC", "LIN_VERIFY_IMMUT"]
                .iter()
                .any(|k| std::env::var_os(k).is_some_and(|v| v != "0"))
    })
}

impl<'ctx> Codegen<'ctx> {
    pub(crate) fn compile_ir_is_type(&mut self, val: BasicValueEnum<'ctx>, ty: &Type) -> inkwell::values::IntValue<'ctx> {
        self.compile_ir_is_type_with(val, ty, None)
    }

    /// `is` on a raw packed record (not a box): its header is a reference count, not a tag, so the
    /// decision is made against the `TAG_RECORD` a box of it would carry, never by reading the value.
    pub(crate) fn compile_ir_is_type_of_packed_record(&mut self, val: BasicValueEnum<'ctx>, ty: &Type) -> inkwell::values::IntValue<'ctx> {
        self.compile_ir_is_type_with(val, ty, Some(TAG_RECORD))
    }

    fn compile_ir_is_type_with(&mut self, val: BasicValueEnum<'ctx>, ty: &Type, known_tag: Option<u8>) -> inkwell::values::IntValue<'ctx> {
        let bool_ty = self.context.bool_type();
        // `is <AnyVal wildcard or unresolved generic TypeVar>`: after monomorphization an `is T`
        // whose `T` resolved to the AnyVal wildcard (or stayed a generically-erased TypeVar) means
        // "the type is unknown / AnyVal-erased". A boxed value of any tag conforms to AnyVal, so the
        // sound answer is "always true" — NOT the historical 0xFF sentinel that matched nothing
        // (the silent-wrong-result bug for `is <type-variable>`). A non-pointer (unboxed scalar)
        // still cannot be an AnyVal box here, so it stays false.
        if matches!(ty, Type::TypeVar(_)) {
            return if val.is_pointer_value() {
                bool_ty.const_int(1, false)
            } else {
                bool_ty.const_zero()
            };
        }
        if !val.is_pointer_value() {
            return bool_ty.const_zero();
        }
        // `is <MapAlias>` over a string-keyed `{ String: T }` (#143): a cheap structural test (an
        // object-shaped value with string keys that is not the decode `Error`), NOT a bare tag
        // compare — a decoded map may be TAG_RECORD, and an Error object must not match. Values
        // are not validated against `T`.
        if let Type::Map { key, .. } = ty {
            if known_tag.is_some() && !key.is_integer() {
                return bool_ty.const_int(1, false);
            }
            if !key.is_integer() {
                let ptr_ty = self.context.ptr_type(AddressSpace::default());
                let i8_ty = self.context.i8_type();
                let f = self.get_or_declare_fn("lin_is_string_map", i8_ty.fn_type(&[ptr_ty.into()], false));
                let r = self.builder.call(f, &[val.into()], "ir_is_smap")
                    .try_as_basic_value().unwrap_basic().into_int_value();
                return self.builder.int_truncate_or_bit_cast(r, bool_ty, "ir_is_smap_b");
            }
        }
        // `is <Opaque>` (ADR-040): a real runtime test on the handle's kind / tag.
        if let Type::Opaque(..) = ty {
            if known_tag.is_some() {
                return bool_ty.const_zero();
            }
            return self.compile_ir_is_opaque(val, ty);
        }
        let tag = match known_tag {
            Some(t) => self.context.i8_type().const_int(t as u64, false),
            None => self
                .builder
                .call(self.rt.get_tag, &[val.into()], "ir_tag")
                .try_as_basic_value()
                .unwrap_basic()
                .into_int_value(),
        };
        // `is <Union>` (e.g. a generic `is T` specialized to `Int32 | String`): match if the
        // runtime tag equals ANY member's tag. Members that are not a recognised scalar tag
        // (nested unions / TypeVars) are skipped here — a nested union is flattened by the
        // checker, and an AnyVal-erased member is the wildcard handled above.
        if let Type::Union(members) = ty {
            let mut acc = bool_ty.const_zero();
            for m in members {
                if matches!(m, Type::TypeVar(_) | Type::Union(_)) {
                    continue;
                }
                let eq = if let Type::Opaque(..) = m {
                    if known_tag.is_some() { bool_ty.const_zero() } else { self.compile_ir_is_opaque(val, m) }
                } else {
                    self.compile_ir_is_type_single(tag, m)
                };
                acc = self.builder.or(acc, eq, "ir_is_union_acc");
            }
            return acc;
        }
        self.compile_ir_is_type_single(tag, ty)
    }

    /// `is <Opaque>`: `Worker` / `ThreadPool` are both `TAG_HANDLE` boxes told apart by the kind word
    /// in the handle header (`lin_is_handle_kind`); `BigInt` / `Decimal` / `TarEntry` have their own
    /// tag. (The checker rejects `is` on any other opaque type, so none reaches here.)
    fn compile_ir_is_opaque(&mut self, val: BasicValueEnum<'ctx>, ty: &Type) -> inkwell::values::IntValue<'ctx> {
        let bool_ty = self.context.bool_type();
        let Type::Opaque(id, _) = ty else { return bool_ty.const_zero() };
        let i8_ty = self.context.i8_type();
        let kind = match Type::decl_display_name(id) {
            "ThreadPool" => Some(1u64),
            "Worker" => Some(2u64),
            _ => None,
        };
        if let Some(kind) = kind {
            let ptr_ty = self.context.ptr_type(AddressSpace::default());
            let f = self.get_or_declare_fn(
                "lin_is_handle_kind",
                i8_ty.fn_type(&[ptr_ty.into(), self.context.i32_type().into()], false),
            );
            let r = self.builder
                .call(f, &[val.into(), self.context.i32_type().const_int(kind, false).into()], "ir_is_handle")
                .try_as_basic_value().unwrap_basic().into_int_value();
            return self.builder.int_truncate_or_bit_cast(r, bool_ty, "ir_is_handle_b");
        }
        let want = match Type::decl_display_name(id) {
            "BigInt" => TAG_BIGNUM,
            "Decimal" => TAG_DECIMAL,
            "TarEntry" => TAG_TAR_ENTRY,
            _ => return bool_ty.const_zero(),
        };
        let tag = self.builder.call(self.rt.get_tag, &[val.into()], "ir_tag")
            .try_as_basic_value().unwrap_basic().into_int_value();
        self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(want as u64, false), "ir_is_opq")
    }

    /// Test a single concrete type `ty` against an already-extracted tag integer. Returns an i1.
    /// Handles the Stage-6a dual-tag case: sealed Object types can appear as TAG_MAP (when
    /// materialized as a LinMap) OR TAG_RECORD (when boxed via `lin_box_record` in a union
    /// slot) — both are valid runtime representations of the same Lin type.
    fn compile_ir_is_type_single(&mut self, tag: inkwell::values::IntValue<'ctx>, ty: &Type) -> inkwell::values::IntValue<'ctx> {
        let i8_ty = self.context.i8_type();
        // Cluster D / Phase 3: a sealed record in a dynamic slot can be TAG_RECORD (wrapped
        // sealed struct) OR TAG_MAP (Phase-3 materialized via `materialize_sealed_to_map`,
        // e.g. read out of a dynamic array/field). TAG_OBJECT removed (no producers).
        // Accept both — otherwise `v is SomeRecord` is false for a record read as TAG_MAP.
        if Self::sealed_fields(ty).is_some() {
            let eq_rec = self.builder.int_compare(
                IntPredicate::EQ, tag, i8_ty.const_int(TAG_RECORD as u64, false), "ir_is_rec");
            let eq_map = self.builder.int_compare(
                IntPredicate::EQ, tag, i8_ty.const_int(TAG_MAP as u64, false), "ir_is_map");
            return self.builder.or(eq_rec, eq_map, "ir_is_seal");
        }
        if matches!(ty, Type::Float32 | Type::Float64) {
            // A boxed float is TAG_FLOAT32 or TAG_FLOAT64; `is Float32`/`is Float64` accept both.
            let e32 = self.builder.int_compare(
                IntPredicate::EQ, tag, i8_ty.const_int(TAG_FLOAT32 as u64, false), "ir_is_f32");
            let e64 = self.builder.int_compare(
                IntPredicate::EQ, tag, i8_ty.const_int(TAG_FLOAT64 as u64, false), "ir_is_f64");
            return self.builder.or(e32, e64, "ir_is_float");
        }
        let want = if matches!(ty, Type::Stream(_)) { lin_common::tags::TAG_STREAM } else { Self::type_tag(ty) };
        let expected = i8_ty.const_int(want as u64, false);
        self.builder.int_compare(IntPredicate::EQ, tag, expected, "ir_is")
    }

    /// Box a NullableRecord value (a raw sealed-struct pointer, or null) into a proper boxed
    /// `TaggedVal*`: `lin_box_null()` when the pointer is null, else `lin_box_record(ptr)`
    /// (TAG_RECORD, retains the struct). Used wherever a NullableRecord must cross into a boxed
    /// (AnyVal/union) world — the coerce path AND tagged equality — so the consumer reads a real tag
    /// rather than the struct's offset-0 refcount word. (For a frozen record that word's low byte is
    /// 0x00 = TAG_NULL, which is exactly the misread this prevents.)
    pub(crate) fn box_nullable_record(
        &mut self,
        p: inkwell::values::PointerValue<'ctx>,
        llvm_fn: inkwell::values::FunctionValue<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let pi = self.builder.ptr_to_int(p, i64_ty, "nr_box_p2i");
        let is_null = self.builder.int_compare(
            inkwell::IntPredicate::EQ, pi, i64_ty.const_zero(), "nr_box_isnull");
        let null_bb = self.context.append_basic_block(llvm_fn, "nr_box_null");
        let nn_bb = self.context.append_basic_block(llvm_fn, "nr_box_nn");
        let merge_bb = self.context.append_basic_block(llvm_fn, "nr_box_merge");
        self.builder.conditional_branch(is_null, null_bb, nn_bb);
        self.builder.position_at_end(null_bb);
        let null_box = self.builder.call(self.rt.box_null, &[], "nr_boxnull")
            .try_as_basic_value().unwrap_basic();
        let null_pred = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(nn_bb);
        // box_record: retain the sealed struct + wrap as TAG_RECORD.
        let rec_box = self.builder.call(self.rt.box_record, &[p.into()], "nr_boxrec")
            .try_as_basic_value().unwrap_basic();
        let nn_pred = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(merge_bb);
        let phi = self.builder.phi(ptr_ty, "nr_box_phi");
        phi.add_incoming(&[(&null_box, null_pred), (&rec_box, nn_pred)]);
        phi.as_basic_value()
    }

    /// Box a NullableSumNode value (PERFORMANCE.md § Nullable sums: a raw `*SumNode`, or null) into a `TaggedVal*` for a
    /// dynamic consumer: null stays the null box (`lin_box_null` is the null pointer), a node is
    /// MATERIALIZED to a fresh `LinMap` and boxed `TAG_MAP` (the same shape `box_value` gives a
    /// non-null sum value). The result is a fresh +1 (or null); release with `lin_tagged_release`.
    pub(crate) fn box_nullable_sumnode(
        &mut self,
        p: inkwell::values::PointerValue<'ctx>,
        sum_ty: &Type,
        llvm_fn: inkwell::values::FunctionValue<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let pi = self.builder.ptr_to_int(p, i64_ty, "ns_box_p2i");
        let is_null = self.builder.int_compare(inkwell::IntPredicate::EQ, pi, i64_ty.const_zero(), "ns_box_isnull");
        let null_bb = self.context.append_basic_block(llvm_fn, "ns_box_null");
        let nn_bb = self.context.append_basic_block(llvm_fn, "ns_box_nn");
        let merge_bb = self.context.append_basic_block(llvm_fn, "ns_box_merge");
        self.builder.conditional_branch(is_null, null_bb, nn_bb);
        self.builder.position_at_end(null_bb);
        let null_box = self.builder.call(self.rt.box_null, &[], "ns_boxnull").try_as_basic_value().unwrap_basic();
        let null_pred = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(nn_bb);
        let boxed = self.box_sumnode_retained(p.into());
        let nn_pred = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(merge_bb);
        let phi = self.builder.phi(ptr_ty, "ns_box_phi");
        phi.add_incoming(&[(&null_box, null_pred), (&boxed, nn_pred)]);
        phi.as_basic_value()
    }

    /// Project a boxed / AnyVal value (`val`, statically `from_ty`) into a NullableSumNode (PERFORMANCE.md § Nullable sums):
    /// a null / `TAG_NULL` source becomes the null pointer, anything else goes through
    /// `sumnode_project_from_boxed` (a kept-packed `TAG_SUMNODE` is unwrapped + retained, a
    /// `TAG_MAP` is projected into a fresh node). The result is a fresh +1 node, or null.
    pub(crate) fn project_nullable_sumnode(
        &mut self,
        val: BasicValueEnum<'ctx>,
        from_ty: &Type,
        sum_ty: &Type,
        llvm_fn: inkwell::values::FunctionValue<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        if matches!(from_ty, Type::Null) || !val.is_pointer_value() {
            return ptr_ty.const_null().into();
        }
        // A raw (non-union) object source is a non-null `LinMap*`: project directly.
        if !Self::is_union_type(from_ty) {
            return self.sumnode_project_from_boxed(val, from_ty, sum_ty, llvm_fn);
        }
        let i8_ty = self.context.i8_type();
        let tag = self.builder.call(self.rt.get_tag, &[val.into()], "ns_proj_tag")
            .try_as_basic_value().unwrap_basic().into_int_value();
        let is_null = self.builder.int_compare(
            inkwell::IntPredicate::EQ, tag, i8_ty.const_int(TAG_NULL as u64, false), "ns_proj_isnull");
        let null_bb = self.context.append_basic_block(llvm_fn, "ns_proj_null");
        let nn_bb = self.context.append_basic_block(llvm_fn, "ns_proj_nn");
        let merge_bb = self.context.append_basic_block(llvm_fn, "ns_proj_merge");
        self.builder.conditional_branch(is_null, null_bb, nn_bb);
        self.builder.position_at_end(null_bb);
        let null_pred = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(nn_bb);
        let node = self.sumnode_project_from_boxed(val, from_ty, sum_ty, llvm_fn);
        let nn_pred = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(merge_bb);
        let phi = self.builder.phi(ptr_ty, "ns_proj_phi");
        phi.add_incoming(&[(&ptr_ty.const_null(), null_pred), (&node, nn_pred)]);
        phi.as_basic_value()
    }

    /// Whether `tag` is one of the object tags (a record, a map, a kept-packed sum node), the tags
    /// `lin_value_has_field` treats as an object.
    pub(crate) fn is_object_tag(&mut self, tag: inkwell::values::IntValue<'ctx>) -> inkwell::values::IntValue<'ctx> {
        let i8_ty = self.context.i8_type();
        let eq_rec = self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(TAG_RECORD as u64, false), "has_is_rec");
        let eq_map = self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(TAG_MAP as u64, false), "has_is_map");
        let eq_sum = self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(TAG_SUMNODE as u64, false), "has_is_sum");
        let rec_or_map = self.builder.or(eq_rec, eq_map, "has_is_rec_map");
        self.builder.or(rec_or_map, eq_sum, "has_is_obj")
    }

    /// An object pattern decided by the scrutinee's static type (`HasDesc::by_type`): the boxed
    /// value `val` matches exactly when it is an object.
    pub(crate) fn compile_ir_object_tag_test(&mut self, val: BasicValueEnum<'ctx>) -> inkwell::values::IntValue<'ctx> {
        if !val.is_pointer_value() {
            return self.context.bool_type().const_zero();
        }
        let tag = self.builder.call(self.rt.get_tag, &[val.into()], "ir_has_tag").try_as_basic_value().unwrap_basic().into_int_value();
        self.is_object_tag(tag)
    }

    /// `LIN_VERIFY_STATIC_IS`: abort when the structural probe and the tag test of a `by_type`
    /// pattern disagree, i.e. a value entered a union without satisfying its static type.
    pub(crate) fn emit_static_is_check(&mut self, probed: inkwell::values::IntValue<'ctx>, by_tag: inkwell::values::IntValue<'ctx>) {
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let agree = self.builder.int_compare(IntPredicate::EQ, probed, by_tag, "static_is_agree");
        let bad = self.context.append_basic_block(llvm_fn, "static_is_bad");
        let ok = self.context.append_basic_block(llvm_fn, "static_is_ok");
        self.builder.conditional_branch(agree, ok, bad);
        self.builder.position_at_end(bad);
        let f = self.get_or_declare_fn("lin_verify_static_is_failed", self.context.void_type().fn_type(&[], false));
        self.add_fn_attrs(f, &["noreturn"]);
        self.builder.call(f, &[], "");
        self.builder.unreachable();
        self.builder.position_at_end(ok);
    }

    pub(crate) fn compile_ir_has_pattern(&mut self, val: BasicValueEnum<'ctx>, pattern: &lir::HasDesc) -> inkwell::values::IntValue<'ctx> {
        let bool_ty = self.context.bool_type();
        if !val.is_pointer_value() { return bool_ty.const_zero(); }
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        // The field probes run behind one inline object-tag guard (a branch plus a phi); the block
        // this leaves the builder in is the IR block's exit, tracked by `ir_block_exit`. The runtime
        // calls themselves return 0 for null and non-object values.
        let has_fn = self.get_or_declare_fn("lin_value_has_field",
            i8_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        // No required field (`has {}`, or an `is { "f": f }` whose every field is nullable and so
        // irrefutable): the value must still be an object. An all-true fold matched any value, a
        // `String` included (#571).
        if pattern.require_object && pattern.required_fields.is_empty() {
            let tag = self.builder.call(self.rt.get_tag, &[val.into()], "ir_has_tag").try_as_basic_value().unwrap_basic().into_int_value();
            let eq_rec = self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(TAG_RECORD as u64, false), "has_is_rec");
            let eq_map = self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(TAG_MAP as u64, false), "has_is_map");
            // A kept-packed sum node is an object too, as `lin_value_has_field` treats it.
            let eq_sum = self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(TAG_SUMNODE as u64, false), "has_is_sum");
            let rec_or_map = self.builder.or(eq_rec, eq_map, "has_is_rec_map");
            return self.builder.or(rec_or_map, eq_sum, "has_is_obj");
        }
        let probe_bb = if pattern.require_object {
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            let tag = self.builder.call(self.rt.get_tag, &[val.into()], "ir_has_tag").try_as_basic_value().unwrap_basic().into_int_value();
            let eq_rec = self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(TAG_RECORD as u64, false), "has_is_rec");
            let eq_map = self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(TAG_MAP as u64, false), "has_is_map");
            let eq_sum = self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(TAG_SUMNODE as u64, false), "has_is_sum");
            let rec_or_map = self.builder.or(eq_rec, eq_map, "has_is_rec_map");
            let is_obj = self.builder.or(rec_or_map, eq_sum, "has_is_obj");
            let entry_bb = self.builder.get_insert_block().unwrap();
            let probe = self.context.append_basic_block(llvm_fn, "has_probe");
            let merge = self.context.append_basic_block(llvm_fn, "has_merge");
            self.builder.conditional_branch(is_obj, probe, merge);
            self.builder.position_at_end(probe);
            Some((entry_bb, merge))
        } else {
            None
        };
        let layouts = self.known_layouts(pattern);
        let by_layout = (!layouts.is_empty()).then(|| {
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            let done = self.context.append_basic_block(llvm_fn, "layout_done");
            let descs: Vec<_> = layouts.iter().map(|(desc, _)| *desc).collect();
            let (other, _, hits) = self.emit_layout_switch(val.into_pointer_value(), &descs);
            let answers: Vec<_> = layouts.iter().zip(hits).map(|((_, has), hit)| {
                self.builder.position_at_end(hit);
                self.builder.unconditional_branch(done);
                (bool_ty.const_int(*has as u64, false), hit)
            }).collect();
            self.builder.position_at_end(other);
            (done, answers)
        });
        let mut all_present = bool_ty.const_int(1, false);
        for (key, lit) in &pattern.str_fields {
            let key_str = self.compile_string_lit(key).into_pointer_value();
            let lit_str = self.compile_string_lit(lit).into_pointer_value();
            let is_fn = self.get_or_declare_fn("lin_value_field_is_str",
                i8_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), ptr_ty.into()], false));
            let hit_i8 = self.builder.call(is_fn, &[val.into(), key_str.into(), lit_str.into()], "ir_has_str").try_as_basic_value().unwrap_basic().into_int_value();
            let hit = self.builder.int_truncate_or_bit_cast(hit_i8, bool_ty, "has_str_b");
            all_present = self.builder.and(all_present, hit, "has_acc");
        }
        for field in &pattern.required_fields {
            if pattern.str_fields.iter().any(|(k, _)| k == field) { continue; }
            let key_str = self.compile_string_lit(field).into_pointer_value();
            let has_i8 = self.builder.call(has_fn, &[val.into(), key_str.into()], "ir_has").try_as_basic_value().unwrap_basic().into_int_value();
            // No string_release: compile_string_lit returns an immortal interned key
            // (refcount == IMMORTAL_RC), so releasing it is a runtime no-op call. Drop it.
            let has_bool = self.builder.int_truncate_or_bit_cast(has_i8, bool_ty, "has_b");
            all_present = self.builder.and(all_present, has_bool, "has_acc");
        }
        if let Some((done, mut answers)) = by_layout {
            answers.push((all_present, self.builder.get_insert_block().unwrap()));
            self.builder.unconditional_branch(done);
            self.builder.position_at_end(done);
            let phi = self.builder.phi(bool_ty, "has_layout_phi");
            for (answer, from) in &answers {
                phi.add_incoming(&[(answer, *from)]);
            }
            all_present = phi.as_basic_value().into_int_value();
        }
        if !pattern.string_fields.is_empty() {
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            let entry = self.builder.get_insert_block().unwrap();
            let check = self.context.append_basic_block(llvm_fn, "has_strings");
            let done = self.context.append_basic_block(llvm_fn, "has_strings_done");
            self.builder.conditional_branch(all_present, check, done);
            self.builder.position_at_end(check);
            let mut strings = bool_ty.const_int(1, false);
            for field in &pattern.string_fields {
                let key_str = self.compile_string_lit(field).into_pointer_value();
                let is_fn = self.get_or_declare_fn("lin_value_field_is_string",
                    i8_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                let hit = self.builder.call(is_fn, &[val.into(), key_str.into()], "ir_has_string").try_as_basic_value().unwrap_basic().into_int_value();
                let hit = self.builder.int_truncate_or_bit_cast(hit, bool_ty, "has_string_b");
                strings = self.builder.and(strings, hit, "has_acc");
            }
            let check_exit = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(done);
            self.builder.position_at_end(done);
            let phi = self.builder.phi(bool_ty, "has_strings_phi");
            phi.add_incoming(&[(&bool_ty.const_zero(), entry), (&strings, check_exit)]);
            all_present = phi.as_basic_value().into_int_value();
        }
        match probe_bb {
            Some((entry_bb, merge)) => {
                let probe_exit = self.builder.get_insert_block().unwrap();
                self.builder.unconditional_branch(merge);
                self.builder.position_at_end(merge);
                let phi = self.builder.phi(bool_ty, "has_phi");
                phi.add_incoming(&[(&bool_ty.const_zero(), entry_bb), (&all_present, probe_exit)]);
                phi.as_basic_value().into_int_value()
            }
            None => all_present,
        }
    }

    /// The record layouts `pattern` names whose descriptor alone answers it, with the answer. A
    /// layout without a probed field answers false whatever its values, as the probe for that field
    /// would. A layout with them all answers true unless a literal is still to be compared.
    fn known_layouts(&mut self, pattern: &lir::HasDesc) -> Vec<(PointerValue<'ctx>, bool)> {
        let mut known: Vec<(PointerValue<'ctx>, bool)> = Vec::new();
        let held_by_membership = pattern.layouts.iter().any(Type::is_record_by_union_membership);
        for ty in &pattern.layouts {
            let Some(fields) = Self::sealed_fields(ty) else { continue };
            let desc = self.sealed_named_descriptor(fields);
            if known.iter().all(|(d, _)| *d != desc) {
                let mut probed = pattern.required_fields.iter().chain(pattern.str_fields.iter().map(|(k, _)| k)).chain(&pattern.string_fields);
                let has_all = probed.all(|f| fields.contains_key(f));
                // A literal field's value is stated by the descriptor, which tells the variants apart.
                let stated = || pattern.str_fields.iter().try_fold(true, |all, (key, lit)| match fields.get(key) {
                    Some(Type::StrLit(value)) if held_by_membership => Some(all && value == lit),
                    _ => None,
                });
                if !has_all || pattern.str_fields.is_empty() {
                    known.push((desc, has_all));
                } else if let Some(matches) = stated() {
                    known.push((desc, matches));
                }
            }
        }
        known
    }

    /// Branches on the layout of `val`: to the block paired with each of `layouts`, holding the
    /// record's pointer, for a record laid out so, and to the returned block for any other value. The
    /// caller fills every block; the builder is left nowhere.
    pub(crate) fn emit_layout_switch(
        &mut self,
        val: PointerValue<'ctx>,
        layouts: &[PointerValue<'ctx>],
    ) -> (BasicBlock<'ctx>, PointerValue<'ctx>, Vec<BasicBlock<'ctx>>) {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let (i8_ty, i64_ty) = (self.context.i8_type(), self.context.i64_type());
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let [record, compare, other] = ["layout_rec", "layout_cmp", "layout_other"].map(|name| self.context.append_basic_block(llvm_fn, name));
        let tag = self.builder.call(self.rt.get_tag, &[val.into()], "layout_tag").try_as_basic_value().unwrap_basic().into_int_value();
        let is_record = self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(TAG_RECORD as u64, false), "layout_is_rec");
        self.builder.conditional_branch(is_record, record, other);
        self.builder.position_at_end(record);
        let payload_at = unsafe { self.builder.gep(i8_ty, val, &[i64_ty.const_int(8, false)], "layout_payload_at") };
        let payload = self.builder.load(ptr_ty, payload_at, "layout_payload").into_pointer_value();
        let is_null = self.builder.build_is_null(payload, "layout_null").unwrap();
        self.builder.conditional_branch(is_null, other, compare);
        self.builder.position_at_end(compare);
        let desc_at = unsafe { self.builder.gep(i8_ty, payload, &[i64_ty.const_int(16, false)], "layout_desc_at") };
        let desc = self.builder.load(ptr_ty, desc_at, "layout_desc").into_pointer_value();
        let desc = self.builder.ptr_to_int(desc, i64_ty, "layout_desc_i");
        let mut hits = Vec::new();
        for known in layouts {
            let known = self.builder.ptr_to_int(*known, i64_ty, "layout_known");
            let hit = self.builder.int_compare(IntPredicate::EQ, desc, known, "layout_hit");
            let [found, next] = ["layout_found", "layout_next"].map(|name| self.context.append_basic_block(llvm_fn, name));
            self.builder.conditional_branch(hit, found, next);
            hits.push(found);
            self.builder.position_at_end(next);
        }
        self.builder.unconditional_branch(other);
        (other, payload, hits)
    }

    /// `is <ObjectType>` deep type validation (ADR-029). Emits the SAME schema descriptor the
    /// `fromJson` path builds (`emit_from_json_descriptor`) and calls `lin_matches_schema(value,
    /// descriptor)`, which runs the `fromJson` structural walker and returns an `i8` bool (`1` iff
    /// `val` recursively conforms to `target`). `val` is a boxed `TaggedVal*`, borrowed (no
    /// ownership change). Branchless — one runtime call, single basic block — so it composes
    /// inside match-arm test blocks just like `compile_ir_has_pattern`.
    pub(crate) fn compile_ir_matches_schema(
        &mut self,
        val: BasicValueEnum<'ctx>,
        target: &Type,
        named_defs: &[(String, Type)],
        deferred: bool,
    ) -> inkwell::values::IntValue<'ctx> {
        let bool_ty = self.context.bool_type();
        if !val.is_pointer_value() {
            return bool_ty.const_zero();
        }
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let desc_ptr = self.emit_from_json_descriptor(target, named_defs);
        // A compound pattern changes nothing until all of it has matched, so its lists stay as they are.
        let layout = if !deferred && Self::holds_record_list(target, named_defs) {
            self.typed_layout(target, named_defs)
        } else {
            None
        };
        let mut params = vec![ptr_ty.into(), ptr_ty.into()];
        let mut args = vec![val.into(), desc_ptr.into()];
        let name = match layout {
            Some(layout) => {
                params.push(ptr_ty.into());
                args.push(layout.into());
                "lin_matches_schema_typed"
            }
            None if deferred => "lin_matches_schema_deferred",
            None => "lin_matches_schema",
        };
        let matches_fn = self.get_or_declare_fn(name, i8_ty.fn_type(&params, false));
        let r_i8 = self
            .builder
            .call(matches_fn, &args, "ir_matches_schema")
            .try_as_basic_value()
            .unwrap_basic()
            .into_int_value();
        self.builder.int_truncate_or_bit_cast(r_i8, bool_ty, "matches_b")
    }

    /// Repr-aware Coerce entry (unboxed-sumtype Stage 1 — the CALL ABI boundary machinery). When the
    /// SOURCE operand is physically an unboxed `SumNode` (its repr is `Packed(SumNode)`, proven by the
    /// repr pass + verify), a Coerce out of the sum type must use the `sumnode_*` helpers, NOT the
    /// type-driven `compile_ir_coerce` boxed path (which would read the SumNode pointer as a boxed
    /// `TaggedVal` → UAF). Three directions:
    ///   - sum → SAME sum type: a no-op carry (same SumNode pointer).
    ///   - sum → a concrete VARIANT record (the `match`-arm narrowing): project to a sealed struct.
    ///   - sum → AnyVal / union / generic / anything else: materialize the node to a boxed `LinMap`,
    ///     then box to a union/AnyVal `TaggedVal` if the target is union/AnyVal.
    /// All other coercions (numeric, sealed-record, array, boxed sources) delegate to the existing
    /// type-driven `compile_ir_coerce`.
    fn union_to_map_fn(&self) -> &'static str {
        if self.marks_record_copies { "lin_to_map_view" } else { "lin_to_map" }
    }

    pub(crate) fn compile_ir_coerce_with_repr(
        &mut self,
        val: BasicValueEnum<'ctx>,
        from_ty: &Type,
        to_ty: &Type,
        src_repr: &lin_ir::repr::Repr,
        llvm_fn: inkwell::values::FunctionValue<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        // A packed value coerced to `Null` is DISCARDED (a function whose body ends in an assignment
        // expression but is declared `: Null`, e.g. `set`): produce the null constant, never the
        // materialisation (a fresh map the discard would leak). A sum value held as a `*SumNode` is
        // discarded the same way (#556): the source keeps its own Release.
        if matches!(to_ty, Type::Null)
            && !matches!(from_ty, Type::Null)
            && (Self::sealed_fields(from_ty).is_some()
                || Self::sealed_array_elem(from_ty).is_some()
                || src_repr.sumnode_sum_ty().is_some())
        {
            return self.context.ptr_type(AddressSpace::default()).const_null().into();
        }
        let retags = lin_check::compat::number_retags(from_ty, to_ty);
        if retags != 0 && val.is_pointer_value() {
            let ptr_ty = self.context.ptr_type(AddressSpace::default());
            let i64_ty = self.context.i64_type();
            let retag = self.get_or_declare_fn("lin_tagged_retag", ptr_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
            return self
                .builder
                .call(retag, &[val.into(), i64_ty.const_int(retags, false).into()], "retag")
                .try_as_basic_value()
                .unwrap_basic();
        }
        if let Some(graph) = lin_ir::map_copy::map_record_copy(from_ty, to_ty) {
            return self.compile_map_copy(val, from_ty, to_ty, &graph);
        }
        if let (Type::FixedArray(from), Type::FixedArray(to)) = (from_ty, to_ty) {
            if lin_ir::map_copy::tuple_relayout(from_ty, to_ty) {
                return self.tuple_reprojected(val, from, to);
            }
        }
        if lin_ir::map_copy::sum_widens(from_ty, to_ty) && val.is_pointer_value() {
            if let Some(sum) = src_repr.sumnode_sum_ty().or_else(|| src_repr.nullable_sumnode_sum_ty()).cloned() {
                return self.sum_to_own_record(val, &sum, llvm_fn);
            }
        }
        if let Some(element) = lin_ir::map_copy::sum_list_relayout(from_ty, to_ty) {
            return self.compile_sum_list_copy(val, element);
        }
        if let Some(copy) = lin_ir::map_copy::function_copy(from_ty, to_ty) {
            return self.compile_function_copy(val.into_pointer_value(), &copy);
        }
        // The conversion table (`lin_ir::conv::repr_conversions`) lists, in order, the repr-dependent
        // conversions whose static guard holds for this (source repr, from, to); an executor may still
        // decline on the LLVM value's shape, and the type-driven cascade is the final fallback.
        for conv in lin_ir::conv_repr_conversions(src_repr, from_ty, to_ty) {
            if let Some(v) = self.exec_repr_conv(conv, val, from_ty, to_ty, src_repr, llvm_fn) {
                return v;
            }
        }
        self.compile_ir_coerce(val, from_ty, to_ty)
    }

    /// The record of the node `val` as a map of its own, boxed, or `Null` for no node.
    fn sum_to_own_record(
        &mut self,
        val: BasicValueEnum<'ctx>,
        sum: &Type,
        llvm_fn: inkwell::values::FunctionValue<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let entry = self.builder.get_insert_block().unwrap();
        let made = self.context.append_basic_block(llvm_fn, "sum_record");
        let done = self.context.append_basic_block(llvm_fn, "sum_record_done");
        let address = self.builder.ptr_to_int(val.into_pointer_value(), i64_ty, "sum_record_p2i");
        let absent = self.builder.int_compare(IntPredicate::EQ, address, i64_ty.const_zero(), "sum_record_isnull");
        self.builder.conditional_branch(absent, done, made);
        self.builder.position_at_end(made);
        let map = self.sumnode_materialize_shallow(val, sum);
        let boxed = self.builder.call(self.rt.box_map, &[map.into()], "sum_record_box").try_as_basic_value().unwrap_basic();
        let made = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(done);
        self.builder.position_at_end(done);
        let result = self.builder.phi(ptr_ty, "sum_record_value");
        result.add_incoming(&[(&ptr_ty.const_null(), entry), (&boxed, made)]);
        result.as_basic_value()
    }

    /// An owned copy of the records of `val`, held as maps, in the form a `to_ty` slot takes.
    pub(crate) fn compile_map_copy(
        &mut self,
        val: BasicValueEnum<'ctx>,
        from_ty: &Type,
        to_ty: &Type,
        graph: &lin_ir::map_copy::CopyGraph,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let any = Type::TypeVar(u32::MAX);
        let node = self.map_copy_nodes(graph);
        let release = self.rt.tagged_release;
        if matches!((from_ty, to_ty), (Type::Array(_), Type::Array(_)) | (Type::FixedArray(_), Type::FixedArray(_))) {
            let copy = self.get_or_declare_fn("lin_record_copy_list", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
            let list = self.builder.call(copy, &[val.into(), node.into()], "record_copy_list").try_as_basic_value().unwrap_basic();
            if Self::sealed_array_elem(to_ty).is_none() {
                return list;
            }
            let boxed = self.box_value(list, &Type::Array(Box::new(any.clone())));
            let packed = self.sealed_array_project_owned(boxed, &any, to_ty, false);
            self.builder.call(release, &[boxed.into()], "");
            let free = self.get_or_declare_fn("lin_array_release", self.context.void_type().fn_type(&[ptr_ty.into()], false));
            self.builder.call(free, &[list.into()], "");
            return packed;
        }
        let record = Self::sealed_fields(from_ty).is_some();
        let copied = if !record && !Self::is_union_type(from_ty) {
            let copy = self.get_or_declare_fn("lin_record_copy_map", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
            let map = self.builder.call(copy, &[val.into(), node.into()], "record_copy").try_as_basic_value().unwrap_basic();
            if !Self::is_union_type(to_ty) && Self::sealed_fields(to_ty).is_none() {
                return map;
            }
            self.box_value(map, from_ty)
        } else {
            let source = if record { self.builder.call(self.rt.box_record, &[val.into()], "record_copy_box").try_as_basic_value().unwrap_basic() } else { val };
            let copy = self.get_or_declare_fn("lin_record_copy_boxed", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
            let copied = self.builder.call(copy, &[source.into(), node.into()], "record_copy").try_as_basic_value().unwrap_basic();
            if record {
                self.builder.call(release, &[source.into()], "");
            }
            copied
        };
        if Self::is_union_type(to_ty) {
            return copied;
        }
        if Self::sealed_fields(to_ty).is_some() {
            let projected = self.compile_ir_coerce(copied, &any, to_ty);
            self.builder.call(release, &[copied.into()], "");
            return projected;
        }
        let map = self.builder.call(self.rt.unbox_ptr, &[copied.into()], "record_copy_map").try_as_basic_value().unwrap_basic();
        let free = self.get_or_declare_fn("lin_tagged_free_box", self.context.void_type().fn_type(&[ptr_ty.into()], false));
        self.builder.call(free, &[copied.into()], "");
        map
    }

    fn compile_sum_list_copy(&mut self, val: BasicValueEnum<'ctx>, element: &Type) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let name = format!("lin_sumlist_elem_{:x}", Self::sum_layout_hash(element));
        let copier = match self.module.get_function(&name) {
            Some(copier) => copier,
            None => {
                let saved_block = self.builder.get_insert_block().unwrap();
                let saved_dbg = self.enter_helper_fn_dbg();
                let copier = self.module.add_function(&name, ptr_ty.fn_type(&[ptr_ty.into()], false), None);
                copier.set_linkage(inkwell::module::Linkage::Internal);
                let entry = self.context.append_basic_block(copier, "entry");
                self.builder.position_at_end(entry);
                let boxed = self.sum_box_copy(copier.get_nth_param(0).unwrap(), element);
                self.builder.r#return(Some(&boxed));
                self.builder.position_at_end(saved_block);
                self.leave_helper_fn_dbg(saved_dbg);
                copier
            }
        };
        let copy = self.get_or_declare_fn("lin_sum_copy_list", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        let copier = copier.as_global_value().as_pointer_value();
        self.builder.call(copy, &[val.into(), copier.into()], "sum_copy_list").try_as_basic_value().unwrap_basic()
    }

    /// A box of a new node of `sum` holding what the boxed node `value` holds.
    pub(crate) fn sum_box_copy(&mut self, value: BasicValueEnum<'ctx>, sum: &Type) -> BasicValueEnum<'ctx> {
        let sum = Self::nullable_sum_type(sum).unwrap_or_else(|| sum.clone());
        let node = self.sumnode_from_boxed(value, &Type::TypeVar(u32::MAX), &sum, true);
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let boxer = self.get_or_declare_fn("lin_box_sumnode", ptr_ty.fn_type(&[ptr_ty.into()], false));
        self.builder.call(boxer, &[node.into()], "sum_box_copy").try_as_basic_value().unwrap_basic()
    }

    fn exec_repr_conv(
        &mut self,
        conv: lin_ir::ReprConv,
        val: BasicValueEnum<'ctx>, from_ty: &Type, to_ty: &Type, src_repr: &lin_ir::repr::Repr, llvm_fn: inkwell::values::FunctionValue<'ctx>
    ) -> Option<BasicValueEnum<'ctx>> {
        use lin_ir::ReprConv::*;
        match conv {
            // A `Named("T") | Null` the repr pass proves BOXED (a field read off a boxed record `T`
            // that is not sealable, #181) already IS a `TaggedVal*`; re-wrapping it as TAG_RECORD would
            // box a box.
            NamedBoxedPassthrough => if val.is_pointer_value() { Some(val) } else { None },
            NullableSumSource => Some(self.conv_nullable_sum_source(val, from_ty, to_ty, src_repr, llvm_fn)),
            NullableSumTarget => Some(self.conv_nullable_sum_target(val, from_ty, to_ty, src_repr, llvm_fn)),
            NullableRecordSource => Some(self.conv_nullable_record_source(val, from_ty, to_ty, src_repr, llvm_fn)),
            NullableRecordTarget => {
                if src_repr.packed_struct_fields().is_some() {
                    // A sealed struct with EXACTLY the destination record's layout is the same pointer; a
                    // different layout (width subtyping, a literal that omitted nullable fields) is
                    // re-projected by offset into a fresh struct (stage 7). `rc_insert` reads the same predicate, which
                    // resolves a self-recursive `Named("T") | Null` target through the record-alias registry (#495).
                    if lin_ir::conv_nullable_record_target_is_identity(src_repr, to_ty) {
                        return Some(val); // sealed struct ptr -> NullableRecord: identity
                    }
                    return self.project_into_nullable_record(val, from_ty, to_ty, llvm_fn);
                }
                // A null/Null source into a NullableRecord slot: return null ptr.
                if matches!(from_ty, Type::Null) || !val.is_pointer_value() {
                    return Some(self.context.ptr_type(inkwell::AddressSpace::default()).const_null().into());
                }
                // A sum node is not a box: read the variant's fields out of the node.
                if let Some(sum) = src_repr.sumnode_sum_ty() {
                    let fields = Self::nullable_sealed_record_type(to_ty)?.clone();
                    return Some(self.sumnode_project_to_sealed(val, sum, &fields));
                }
                // A boxed/union source -> project into the sealed inner type, null-guarded (the record's
                // fields come from `named_nullable_record`, which resolves BOTH the inline `{...} | Null`
                // form and the self-recursive `Named("T") | Null` alias, #181). `None` falls through.
                self.project_into_nullable_record(val, from_ty, to_ty, llvm_fn)
            }
            SumNodeSource => Some(self.conv_sumnode_source(val, from_ty, to_ty, src_repr, llvm_fn)),
            SumTarget => Some(self.conv_sum_target(val, from_ty, to_ty, src_repr, llvm_fn)),
        }
    }

    /// PERFORMANCE.md § Nullable sums NullableSumNode SOURCE: a raw `*SumNode` or null.
    fn conv_nullable_sum_source(&mut self, val: BasicValueEnum<'ctx>, from_ty: &Type, to_ty: &Type, src_repr: &lin_ir::repr::Repr, llvm_fn: inkwell::values::FunctionValue<'ctx>) -> BasicValueEnum<'ctx> {
        let sum_ty = src_repr.nullable_sumnode_sum_ty().expect("guarded").clone();
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        // → `S | Null` / `S` with the same tag layout, or the `Named` alias (narrowed non-null):
        // the same pointer.
        if Type::same_sum_tags(from_ty, to_ty)
            || Type::same_sum_tags(&sum_ty, to_ty)
            || matches!(to_ty, Type::Named(_))
        {
            return val;
        }
        if matches!(to_ty, Type::Null) {
            return ptr_ty.const_null().into();
        }
        // → a sealed VARIANT record (match-arm narrowing; non-null by the arm test).
        if let Some(tf) = Self::sealed_scalar_fields(to_ty) {
            let tf = tf.clone();
            return self.sumnode_project_to_sealed(val, &sum_ty, &tf);
        }
        if !val.is_pointer_value() {
            return val;
        }
        // → a sealed variant record or `null` (the other variants narrowed away).
        if let Some(tf) = Self::nullable_sealed_record_type(to_ty).cloned() {
            let ptr_ty = self.context.ptr_type(AddressSpace::default());
            let null_bb = self.context.append_basic_block(llvm_fn, "sum_nr_null");
            let nn_bb = self.context.append_basic_block(llvm_fn, "sum_nr_nn");
            let merge_bb = self.context.append_basic_block(llvm_fn, "sum_nr_merge");
            let i64_ty = self.context.i64_type();
            let address = self.builder.ptr_to_int(val.into_pointer_value(), i64_ty, "sum_nr_p2i");
            let is_null = self.builder.int_compare(IntPredicate::EQ, address, i64_ty.const_zero(), "sum_nr_isnull");
            self.builder.conditional_branch(is_null, null_bb, nn_bb);
            self.builder.position_at_end(null_bb);
            self.builder.unconditional_branch(merge_bb);
            self.builder.position_at_end(nn_bb);
            let rec = self.sumnode_project_to_sealed(val, &sum_ty, &tf);
            let rec_bb = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(merge_bb);
            self.builder.position_at_end(merge_bb);
            let phi = self.builder.phi(ptr_ty, "sum_nr");
            phi.add_incoming(&[(&ptr_ty.const_null(), null_bb), (&rec, rec_bb)]);
            return phi.as_basic_value();
        }
        // → an unsealed object / map (narrowed non-null): a fresh materialized map.
        if !Self::is_union_type(to_ty) && !matches!(to_ty, Type::TypeVar(_))
            && !Self::is_sum_type(to_ty) && Self::nullable_sum_type(to_ty).is_none()
        {
            return self.sumnode_materialize_to_object(val, &sum_ty, llvm_fn);
        }
        // → a different sum layout (nullable, or non-null by narrowing).
        if Self::nullable_sum_type(to_ty).is_some() || Self::is_sum_type(to_ty) {
            return self.sumnode_copy_or_null(val, to_ty);
        }
        let boxed = self.box_nullable_sumnode(val.into_pointer_value(), &sum_ty, llvm_fn);
        // → AnyVal / union / generic: the fresh +1 box (or null).
        return boxed;
    }

    /// PERFORMANCE.md § Nullable sums NullableSumNode TARGET from a non-NullableSumNode source.
    fn conv_nullable_sum_target(&mut self, val: BasicValueEnum<'ctx>, from_ty: &Type, to_ty: &Type, src_repr: &lin_ir::repr::Repr, llvm_fn: inkwell::values::FunctionValue<'ctx>) -> BasicValueEnum<'ctx> {
        let to_sum = Self::nullable_sum_type(to_ty).expect("guarded");
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        if let Some(src_sum) = src_repr.sumnode_sum_ty() {
            if Type::same_sum_tags(src_sum, &to_sum) || !val.is_pointer_value() {
                return val; // `*SumNode` → `S | Null`: the same pointer
            }
        }
        if matches!(from_ty, Type::Named(_)) {
            return val; // the recursive alias of the sum: the same pointer
        }
        if matches!(from_ty, Type::Null) || !val.is_pointer_value() {
            return ptr_ty.const_null().into();
        }
        // A `*SumNode` with a DIFFERENT tag layout (a sub-union): materialize, then project
        // into the destination layout (a fresh +1 node).
        if src_repr.sumnode_sum_ty().is_some() {
            return self.sumnode_copy_or_null(val, &Type::flatten_union(vec![to_sum, Type::Null]));
        }
        // A sealed-variant source goes through the sum projection, non-null.
        if Self::sealed_scalar_fields(from_ty).is_some() {
            return self.compile_ir_coerce_with_repr(val, from_ty, &to_sum, src_repr, llvm_fn);
        }
        return self.project_nullable_sumnode(val, from_ty, &to_sum, llvm_fn);
    }

    /// Stage 3 NullableRecord: the source is a raw nullable sealed struct pointer.
    /// The record layouts of two raw nullable-record types (`R | Null` inline, or the self-recursive
    /// `Named("R") | Null` alias resolved through `named_records`), when both resolve.
    fn nullable_record_layouts(&self, from_ty: &Type, to_ty: &Type) -> Option<(indexmap::IndexMap<String, Type>, indexmap::IndexMap<String, Type>)> {
        let (_, f) = self.named_nullable_record(from_ty)?;
        let (_, t) = self.named_nullable_record(to_ty)?;
        Some((f, t))
    }

    /// True when a raw nullable record of `from_ty` cannot be reinterpreted as `to_ty` (another
    /// raw nullable record) because the two records' field layouts differ.
    pub(crate) fn nullable_record_layouts_differ(&self, from_ty: &Type, to_ty: &Type) -> bool {
        self.nullable_record_layouts(from_ty, to_ty)
            .is_some_and(|(f, t)| !lin_ir::anon_safety::declared_alike(from_ty, to_ty) || !self.deep_same_layout(&f, &t))
    }

    /// `Type::same_layout`, with `Named` references (the recursive fields of a self-referential
    /// record) resolved through `named_records` and compared structurally. Two differently named
    /// recursive records with the same fields in the same order (`Node2` and `Node`) have the same
    /// physical layout all the way down, so the pointer is reused and no deep re-projection is
    /// emitted (#501). Coinductive: a pair of names already being compared counts as equal.
    pub(crate) fn deep_same_layout(&self, a: &indexmap::IndexMap<String, Type>, b: &indexmap::IndexMap<String, Type>) -> bool {
        let mut assumed = std::collections::HashSet::new();
        self.deep_same_layout_in(a, b, &mut assumed)
    }

    fn deep_same_layout_in(&self, a: &indexmap::IndexMap<String, Type>, b: &indexmap::IndexMap<String, Type>, assumed: &mut std::collections::HashSet<(String, String)>) -> bool {
        a.len() == b.len() && a.iter().all(|(k, ta)| b.get(k).is_some_and(|tb| self.deep_layout_eq(ta, tb, assumed)))
    }

    fn deep_layout_eq(&self, x: &Type, y: &Type, assumed: &mut std::collections::HashSet<(String, String)>) -> bool {
        if !lin_ir::anon_safety::declared_alike(x, y) {
            return false;
        }
        match (x, y) {
            _ if x.is_boxed_record_union() && y.is_boxed_record_union() => x.layout_eq(y),
            (Type::Named(n), Type::Named(m)) => {
                if n == m || !assumed.insert((n.clone(), m.clone())) {
                    return true;
                }
                match (self.named_records.get(n).cloned(), self.named_records.get(m).cloned()) {
                    (Some(fa), Some(fb)) => self.deep_same_layout_in(&fa, &fb, assumed),
                    _ => false,
                }
            }
            (Type::Union(_), Type::Union(_)) => Type::union_members_match(x, y, |p, q| self.deep_layout_eq(p, q, assumed)),
            (Type::Object { fields: fa, .. }, Type::Object { fields: fb, .. })
                if Type::sealed_fields(x).is_some() && Type::sealed_fields(y).is_some() =>
            {
                self.deep_same_layout_in(fa, fb, assumed)
            }
            _ => x.layout_eq(y),
        }
    }

    /// A raw nullable record into a raw nullable-record slot of ANOTHER layout (narrower, or the same
    /// fields in another order; inline `R | Null` or the `Named("R") | Null` alias on either side):
    /// null stays null, otherwise the record is re-projected by offset into a fresh struct of the
    /// destination layout (+1; the source keeps its own reference). `None` when the layouts are the
    /// same (the pointer carries over) or do not resolve. `same_layout`, not `!=`: field-map equality
    /// ignores ORDER, so a reordered record compared equal and was read from the wrong slots (#490,
    /// #495).
    pub(crate) fn reproject_nullable_record(&mut self, val: BasicValueEnum<'ctx>, from_ty: &Type, to_ty: &Type, _llvm_fn: inkwell::values::FunctionValue<'ctx>) -> Option<BasicValueEnum<'ctx>> {
        if !val.is_pointer_value() {
            return None;
        }
        let (from_fields, to_fields) = self.nullable_record_layouts(from_ty, to_ty)?;
        // The SHALLOW test (names compared as names), as the IR conversion table decides
        // `NullableRecordReproject` (a fresh +1 the lowerer owns): a top-level crossing the table
        // calls a re-projection must produce a fresh struct. Inside it, a nested field whose layout
        // matches all the way down (`deep_same_layout`) keeps its pointer, so a differently named
        // but identical recursive record costs one node copy, not a walk.
        if Type::same_layout(&from_fields, &to_fields) && lin_ir::anon_safety::declared_alike(from_ty, to_ty) {
            return None;
        }
        let f = self.nullable_record_reproject_fn(&from_fields, &to_fields);
        Some(self.builder.call(f, &[val.into()], "nr_rp").try_as_basic_value().unwrap_basic())
    }

    pub(crate) fn record_reproject_recurses(&self, from: &indexmap::IndexMap<String, Type>, to: &indexmap::IndexMap<String, Type>) -> bool {
        (Self::fields_mention_named(from) || Self::fields_mention_named(to))
            && to.iter().any(|(k, tf)| from.get(k).is_some_and(|sf| self.nullable_record_layouts_differ(sf, tf)))
    }

    /// The helper `ptr(ptr)` that re-projects one raw nullable record of layout `from` into a fresh
    /// struct of layout `to` (null -> null), emitted once per layout pair. It is DEEP (#501): a
    /// nested nullable-record field whose layouts differ too (the `next` of a reordered recursive
    /// list) is re-projected as well, so the whole structure ends up in the target layout. The cost
    /// is one copy per record reached through differing layouts; nothing is emitted (the pointer is
    /// reused) when the layouts match.
    ///
    /// A non-recursive record cannot nest deeper than its type, so its helper projects directly, as
    /// does a recursive one none of whose own record fields needs re-projecting. Otherwise (a field
    /// type mentions a `Named` record and some nested nullable-record field's layout differs) it goes
    /// through `nrrp_worker_fn`, which is cycle-safe and drains an explicit worklist rather than recursing.
    pub(crate) fn nullable_record_reproject_fn(&mut self, from: &indexmap::IndexMap<String, Type>, to: &indexmap::IndexMap<String, Type>) -> inkwell::values::FunctionValue<'ctx> {
        let fname = format!("__lin_nrrp_{}", Self::nrrp_key(from, to));
        if let Some(f) = self.module.get_function(&fname) {
            return f;
        }
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i64_ty = self.context.i64_type();
        // Only a record with a nested nullable-record field that itself needs re-projecting can be
        // walked (or be cyclic through the walk); any other pair copies one level directly.
        let recursive = self.record_reproject_recurses(from, to);
        // Declared before the body is emitted so a nested field of the same pair can call it.
        let f = self.module.add_function(&fname, ptr_ty.fn_type(&[ptr_ty.into()], false), None);
        let worker = if recursive { Some(self.nrrp_worker_fn(from, to)) } else { None };
        let saved_bb = self.builder.get_insert_block().unwrap();
        // No subprogram of its own: drop the caller's DILocation while emitting the body (as
        // `project_named_nullable_field` does) and restore it afterwards.
        let saved_loc = if self.debug_info.is_some() { self.current_dbg_loc.get() } else { None };
        self.unset_dbg_loc();
        let entry = self.context.append_basic_block(f, "entry");
        let null_bb = self.context.append_basic_block(f, "nr_rp_null");
        let nn_bb = self.context.append_basic_block(f, "nr_rp_nn");
        self.builder.position_at_end(entry);
        let arg = f.get_nth_param(0).unwrap().into_pointer_value();
        let pi = self.builder.ptr_to_int(arg, i64_ty, "nr_rp_p2i");
        let is_null = self.builder.int_compare(inkwell::IntPredicate::EQ, pi, i64_ty.const_zero(), "nr_rp_isnull");
        self.builder.conditional_branch(is_null, null_bb, nn_bb);
        self.builder.position_at_end(null_bb);
        self.builder.build_return(Some(&ptr_ty.const_null())).unwrap();
        self.builder.position_at_end(nn_bb);
        if let Some(worker) = worker {
            // One source->copy map per conversion: it is what makes a cyclic source terminate.
            let new_fn = self.get_or_declare_fn("lin_ptrmap_new", ptr_ty.fn_type(&[], false));
            let free_fn = self.get_or_declare_fn("lin_ptrmap_free", self.context.void_type().fn_type(&[ptr_ty.into()], false));
            let map = self.builder.call(new_fn, &[], "nr_rp_map").try_as_basic_value().unwrap_basic();
            let r = self.builder.call(worker, &[arg.into(), map.into()], "nr_rp_w").try_as_basic_value().unwrap_basic();
            self.builder.call(free_fn, &[map.into()], "");
            self.builder.build_return(Some(&r)).unwrap();
        } else {
            let inner_from = Type::sealed_object(from.clone());
            let proj = self.sealed_project_from_hint(arg.into(), &inner_from, to, None);
            self.builder.build_return(Some(&proj)).unwrap();
        }
        self.builder.position_at_end(saved_bb);
        if let Some(loc) = saved_loc {
            self.set_dbg_loc(loc);
        }
        f
    }

    fn nrrp_key(from: &indexmap::IndexMap<String, Type>, to: &indexmap::IndexMap<String, Type>) -> String {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let spelled = |fields: &indexmap::IndexMap<String, Type>| fields.iter().map(|(k, t)| (k.clone(), t.by_name())).collect::<Vec<_>>();
        format!("{:?}->{:?}", spelled(from), spelled(to)).hash(&mut h);
        format!("{:x}", h.finish())
    }

    /// True when some field type mentions a `Named` record reference, i.e. the record is recursive
    /// (directly or through another record) and a value of it can be arbitrarily deep or cyclic.
    fn fields_mention_named(fields: &indexmap::IndexMap<String, Type>) -> bool {
        fn mentions(t: &Type) -> bool {
            match t {
                Type::Named(_) => true,
                Type::Union(ms) => ms.iter().any(mentions),
                Type::Object { fields, .. } => fields.values().any(mentions),
                _ => false,
            }
        }
        fields.values().any(mentions)
    }

    /// The cycle-safe worker `ptr(ptr src, ptr map)` behind a recursive pair's helper. It copies
    /// `src` with the pair's step function, then drains the map's explicit worklist (heap, not the
    /// call stack) until it is back to the length it had on entry, so a deep or long structure costs
    /// no stack whatever shape its recursive fields take. Returns the copy of `src`.
    fn nrrp_worker_fn(&mut self, from: &indexmap::IndexMap<String, Type>, to: &indexmap::IndexMap<String, Type>) -> inkwell::values::FunctionValue<'ctx> {
        let key = Self::nrrp_key(from, to);
        let fname = format!("__lin_nrrpw_{key}");
        if let Some(f) = self.module.get_function(&fname) {
            return f;
        }
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let void_ty = self.context.void_type();
        let f = self.module.add_function(&fname, ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false), None);
        let step = self.nrrp_step_fn(from, to);
        let saved_bb = self.builder.get_insert_block();
        let saved_loc = if self.debug_info.is_some() { self.current_dbg_loc.get() } else { None };
        self.unset_dbg_loc();
        let base_fn = self.get_or_declare_fn("lin_ptrmap_work_len", i64_ty.fn_type(&[ptr_ty.into()], false));
        let pop_fn = self.get_or_declare_fn("lin_ptrmap_work_pop", self.context.bool_type().fn_type(&[ptr_ty.into(), i64_ty.into(), ptr_ty.into()], false));

        let entry = self.context.append_basic_block(f, "entry");
        let loop_bb = self.context.append_basic_block(f, "nrw_loop");
        let run_bb = self.context.append_basic_block(f, "nrw_run");
        let done_bb = self.context.append_basic_block(f, "nrw_done");
        self.builder.position_at_end(entry);
        let src = f.get_nth_param(0).unwrap().into_pointer_value();
        let map = f.get_nth_param(1).unwrap().into_pointer_value();
        let head = self.builder.build_alloca(ptr_ty, "nrw_head").unwrap();
        self.builder.store(head, ptr_ty.const_null());
        let item = self.builder.build_alloca(i64_ty.array_type(3), "nrw_item").unwrap();
        let base = self.builder.call(base_fn, &[map.into()], "nrw_base").try_as_basic_value().unwrap_basic();
        self.builder.call(step, &[src.into(), head.into(), map.into()], "");
        self.builder.unconditional_branch(loop_bb);

        self.builder.position_at_end(loop_bb);
        let more = self.builder.call(pop_fn, &[map.into(), base.into(), item.into()], "nrw_more").try_as_basic_value().unwrap_basic().into_int_value();
        self.builder.conditional_branch(more, run_bb, done_bb);

        self.builder.position_at_end(run_bb);
        let i8_ty = self.context.i8_type();
        let word = |b: &Self, n: u64| unsafe { b.builder.gep(i8_ty, item, &[i64_ty.const_int(n * 8, false)], "nrw_w") };
        let isrc = { let p = word(self, 0); self.builder.load(ptr_ty, p, "nrw_isrc") };
        let islot = { let p = word(self, 1); self.builder.load(ptr_ty, p, "nrw_islot") };
        let istep = { let p = word(self, 2); self.builder.load(ptr_ty, p, "nrw_istep") }.into_pointer_value();
        let step_ty = void_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), ptr_ty.into()], false);
        self.builder.indirect_call(step_ty, istep, &[isrc.into(), islot.into(), map.into()], "");
        self.builder.unconditional_branch(loop_bb);

        self.builder.position_at_end(done_bb);
        let r = self.builder.load(ptr_ty, head, "nrw_ret");
        self.builder.build_return(Some(&r)).unwrap();
        if let Some(bb) = saved_bb {
            self.builder.position_at_end(bb);
        }
        if let Some(loc) = saved_loc {
            self.set_dbg_loc(loc);
        }
        f
    }

    /// The step `void(ptr src, ptr slot, ptr map)` of a layout pair: store into `slot` the copy of
    /// one source struct. `map` takes each source struct already copied in this conversion to its copy:
    ///
    /// - a source found in `map` is not copied again; `slot` gets another reference to the existing
    ///   copy, so a cycle in the source (`a["next"] = a` through a `var`) is the same cycle in the copy;
    /// - the copy is entered into `map` BEFORE any nested record field is filled, so a field that
    ///   points back at its own record (or at an ancestor) finds it;
    /// - each nested re-projected record field of the copy is not visited here: its source value, the
    ///   address of its slot in the copy and the step of its own pair are pushed on the map's worklist
    ///   for the worker to run.
    fn nrrp_step_fn(&mut self, from: &indexmap::IndexMap<String, Type>, to: &indexmap::IndexMap<String, Type>) -> inkwell::values::FunctionValue<'ctx> {
        let key = Self::nrrp_key(from, to);
        let fname = format!("__lin_nrrps_{key}");
        if let Some(f) = self.module.get_function(&fname) {
            return f;
        }
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let void_ty = self.context.void_type();
        let f = self.module.add_function(&fname, void_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), ptr_ty.into()], false), None);
        let saved_bb = self.builder.get_insert_block();
        let saved_loc = if self.debug_info.is_some() { self.current_dbg_loc.get() } else { None };
        self.unset_dbg_loc();
        let get_fn = self.get_or_declare_fn("lin_ptrmap_get", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        let ins_fn = self.get_or_declare_fn("lin_ptrmap_insert", void_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), ptr_ty.into()], false));
        let push_fn = self.get_or_declare_fn("lin_ptrmap_work_push", void_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), ptr_ty.into(), ptr_ty.into()], false));

        let entry = self.context.append_basic_block(f, "entry");
        let nn_bb = self.context.append_basic_block(f, "nrs_nn");
        let hit_bb = self.context.append_basic_block(f, "nrs_hit");
        let miss_bb = self.context.append_basic_block(f, "nrs_miss");
        let null_bb = self.context.append_basic_block(f, "nrs_null");
        self.builder.position_at_end(entry);
        let cur_p = f.get_nth_param(0).unwrap().into_pointer_value();
        let slot = f.get_nth_param(1).unwrap().into_pointer_value();
        let map = f.get_nth_param(2).unwrap().into_pointer_value();
        let pi = self.builder.ptr_to_int(cur_p, i64_ty, "nrs_p2i");
        let is_null = self.builder.int_compare(inkwell::IntPredicate::EQ, pi, i64_ty.const_zero(), "nrs_isnull");
        self.builder.conditional_branch(is_null, null_bb, nn_bb);

        self.builder.position_at_end(null_bb);
        self.builder.store(slot, ptr_ty.const_null());
        self.builder.build_return(None).unwrap();

        self.builder.position_at_end(nn_bb);
        let found = self.builder.call(get_fn, &[map.into(), cur_p.into()], "nrs_found").try_as_basic_value().unwrap_basic().into_pointer_value();
        let fi = self.builder.ptr_to_int(found, i64_ty, "nrs_fi");
        let is_hit = self.builder.int_compare(inkwell::IntPredicate::NE, fi, i64_ty.const_zero(), "nrs_ishit");
        self.builder.conditional_branch(is_hit, hit_bb, miss_bb);

        self.builder.position_at_end(hit_bb);
        self.emit_rc_retain_inline(found);
        self.builder.store(slot, found);
        self.builder.build_return(None).unwrap();

        self.builder.position_at_end(miss_bb);
        // Copy this record with every nested re-projected record field left null (`NrrpCtx` defers
        // them), so the copy can enter the map before anything reachable from it is visited.
        let saved_ctx = self.nrrp_ctx.replace(NrrpCtx { obj: cur_p.into(), map, deferred: Vec::new() });
        let new = self.project_record_offsets(cur_p.into(), from, to).into_pointer_value();
        let deferred = std::mem::replace(&mut self.nrrp_ctx, saved_ctx).map(|c| c.deferred).unwrap_or_default();
        self.builder.call(ins_fn, &[map.into(), cur_p.into(), new.into()], "");
        self.builder.store(slot, new);
        for (k, src_fty, dst_fty) in deferred {
            let Some((pf, pt)) = self.nullable_record_layouts(&src_fty, &dst_fty) else { continue };
            let raw = self.sealed_field_get(cur_p.into(), &k, from, &src_fty);
            let step = if Self::nrrp_key(&pf, &pt) == key { f } else { self.nrrp_step_fn(&pf, &pt) };
            let fp = self.nrrp_field_ptr(new, to, &k);
            self.builder.call(push_fn, &[map.into(), raw.into(), fp.into(), step.as_global_value().as_pointer_value().into()], "");
        }
        self.builder.build_return(None).unwrap();
        if let Some(bb) = saved_bb {
            self.builder.position_at_end(bb);
        }
        if let Some(loc) = saved_loc {
            self.set_dbg_loc(loc);
        }
        f
    }

    /// Address of field `k`'s slot in a packed struct of layout `fields`.
    fn nrrp_field_ptr(&mut self, obj: inkwell::values::PointerValue<'ctx>, fields: &indexmap::IndexMap<String, Type>, k: &str) -> inkwell::values::PointerValue<'ctx> {
        let (offset, _) = Self::sealed_field_layout(fields, k);
        let i64_ty = self.context.i64_type();
        unsafe { self.builder.gep(self.context.i8_type(), obj, &[i64_ty.const_int(offset, false)], "nrw_fld_p") }
    }

    /// Inside a re-projection worker body: route a nested nullable-record field of another layout.
    /// A field of the record being copied (`obj`) is DEFERRED (stored null now and filled by the
    /// worker once the copy is in the map, returning `None` with the null to store); a field of a
    /// record nested inside it is re-projected through the worker of its pair with the same map.
    pub(crate) fn nrrp_ctx_field(&mut self, obj: BasicValueEnum<'ctx>, k: &str, src_fty: &Type, fty: &Type, raw: impl FnOnce(&mut Self) -> BasicValueEnum<'ctx>) -> Option<(BasicValueEnum<'ctx>, bool)> {
        let ctx = self.nrrp_ctx.as_ref()?;
        if Self::field_slot(fty).is_tagged() {
            return None;
        }
        let map = ctx.map;
        if ctx.obj == obj {
            self.nrrp_ctx.as_mut().unwrap().deferred.push((k.to_string(), src_fty.clone(), fty.clone()));
            let null = self.context.ptr_type(inkwell::AddressSpace::default()).const_null();
            return Some((null.into(), false));
        }
        let (pf, pt) = self.nullable_record_layouts(src_fty, fty)?;
        if !(Self::fields_mention_named(&pf) || Self::fields_mention_named(&pt)) {
            return None;
        }
        let v = raw(self);
        let w = self.nrrp_worker_fn(&pf, &pt);
        let r = self.builder.call(w, &[v.into(), map.into()], "nrw_nested").try_as_basic_value().unwrap_basic();
        Some((r, true))
    }

    fn conv_nullable_record_source(&mut self, val: BasicValueEnum<'ctx>, from_ty: &Type, to_ty: &Type, src_repr: &lin_ir::repr::Repr, llvm_fn: inkwell::values::FunctionValue<'ctx>) -> BasicValueEnum<'ctx> {
        // to_ty = another NullableRecord form (`Named("T")|Null` -> `T|Null`, the unrolled
        // recursive field read): the same raw nullable pointer carries over unchanged.
        if Self::nullable_sealed_record_type(to_ty).is_some() || Self::is_named_nullable_union(to_ty) {
            // Both layouts resolved and DIFFERENT (`{v,s} | Null` -> `{s} | Null`, or the same fields
            // in another order, `{y,x} | Null` -> `{x,y} | Null`): the raw pointer cannot be
            // reinterpreted, so it is re-projected (#490). This is the conversion table's
            // `NullableRecordReproject`, which the table already calls a fresh value.
            return self.reproject_nullable_record(val, from_ty, to_ty, llvm_fn).unwrap_or(val);
        }
        // to_ty = sealed T → identity (non-null guaranteed by the match branch)
        if Self::sealed_fields(to_ty).is_some() {
            return val; // same raw pointer, just re-typed
        }
        // to_ty = Null → null ptr
        if matches!(to_ty, Type::Null) {
            return self.context.ptr_type(inkwell::AddressSpace::default()).const_null().into();
        }
        // to_ty = `AnyVal` / multi-variant union: box with null-guard
        if val.is_pointer_value() {
            return self.box_nullable_record(val.into_pointer_value(), llvm_fn);
        }
        return val;
    }

    /// Source is an unboxed `*SumNode`.
    fn conv_sumnode_source(&mut self, val: BasicValueEnum<'ctx>, from_ty: &Type, to_ty: &Type, src_repr: &lin_ir::repr::Repr, llvm_fn: inkwell::values::FunctionValue<'ctx>) -> BasicValueEnum<'ctx> {
        let sum_ty = src_repr.sumnode_sum_ty().expect("guarded").clone();
        // sum → SAME sum type (e.g. an identity widening, or a union-to-union no-op): carry the
        // SumNode pointer verbatim. The repr pass keeps both sides Packed(SumNode), so codegen
        // must not convert. (Identity by Type equality — Type ignores `sealed`.)
        if to_ty == &sum_ty {
            return val;
        }
        // sum → a concrete sealed VARIANT record (the match-arm narrowing Coerce, from_ty=sum,
        // to_ty=Circle). Project the node's scalar payload into a fresh packed sealed struct.
        if let Some(target_fields) = Self::sealed_scalar_fields(to_ty) {
            let tf = target_fields.clone();
            return self.sumnode_project_to_sealed(val, &sum_ty, &tf);
        }
        // sum → a DIFFERENT sum layout (#163: an `Ex` node narrowed to a sub-union `Op = Neg |
        // Add`, whose resolved variants hold `Ex`-typed child slots): the destination is a
        // `*SumNode` of its own layout, so materialize, then project into it (a fresh +1 node).
        if Self::is_sum_type(to_ty) && !Type::same_sum_tags(&sum_ty, to_ty) {
            return self.sumnode_copy_or_null(val, to_ty);
        }
        // sum → AnyVal / union / generic / unsealed object: materialize to a boxed LinMap, then
        // box as TAG_MAP if the target is a union/AnyVal wildcard.
        // A record target types its recursive child fields as sums, which read back by tag, so only this
        // node's own fields are copied and the child stays a packed node.
        if matches!(to_ty, Type::Object { .. }) && !Self::is_union_type(to_ty) {
            return self.sumnode_materialize_shallow(val, &sum_ty);
        }
        // sum → a generic type parameter `T` (the boxed ABI of a generic body): hand over the node itself,
        // so the value the body stores and returns is the caller's node, not a copy.
        if matches!(to_ty, Type::TypeVar(id) if *id != u32::MAX && *id >= 9000) && val.is_pointer_value() {
            let boxed = self.compile_ir_box_keep_sumnode(val);
            let retain_fn = self.get_or_declare_fn("lin_tagged_retain", self.context.void_type().fn_type(&[self.context.ptr_type(AddressSpace::default()).into()], false));
            self.builder.call(retain_fn, &[boxed.into()], "");
            return boxed;
        }
        if Self::is_union_type(to_ty) || matches!(to_ty, Type::TypeVar(_)) {
            return self.box_sumnode_retained(val);
        }
        let obj = self.sumnode_materialize_to_object(val, &sum_ty, llvm_fn);
        return obj;
    }

    /// Destination is a sum type: a BOXED / AnyVal / unsealed-object / concrete-variant-record source
    /// must build a fresh `SumNode` (the construction edge for `val c: Shape = { "kind": "circle", ... }`).
    fn conv_sum_target(&mut self, val: BasicValueEnum<'ctx>, from_ty: &Type, to_ty: &Type, src_repr: &lin_ir::repr::Repr, llvm_fn: inkwell::values::FunctionValue<'ctx>) -> BasicValueEnum<'ctx> {
        // A source that is a concrete sealed VARIANT record (a packed struct) materializes to a
        // boxed object first so `sumnode_project_from_boxed` can read its fields uniformly.
        if Self::sealed_scalar_fields(from_ty).is_some() {
            if let Some(sf) = Self::sealed_scalar_fields(from_ty) {
                let sf = sf.clone();
                let obj = self.sealed_materialize_to_map_opt(val, &sf, KeepSum::IntoSum(to_ty));
                let boxed = self.box_value(obj, &Type::object(sf));
                let node = self.sumnode_project_from_boxed(boxed, &Type::TypeVar(u32::MAX), to_ty, llvm_fn);
                // Release the transient boxed materialization (its inner object + shell).
                if boxed.is_pointer_value() {
                    self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
                }
                return node;
            }
        }
        if lin_ir::map_copy::merges_sums(from_ty, to_ty) {
            return self.sumnode_from_boxed(val, from_ty, to_ty, true);
        }
        // KEEP-PACKED-THROUGH-RECORD-FIELDS read-back is centralized in `sumnode_project_from_boxed`:
        // for a BOXED union/AnyVal source it tag-dispatches (TAG_SUMNODE → unwrap the kept-packed
        // `*SumNode` zero-copy; TAG_MAP → project a fresh node), and for a raw `LinMap*` (a
        // match-narrowed, already-unboxed scrutinee — `src_ty` not a union) it projects directly.
        // So this single call is correct for BOTH the cursor read (`parsed["node"]` boxed, the
        // interp keep-packed fast path) AND the match-arm narrowing alike — with no static asymmetry.
        return self.sumnode_project_from_boxed(val, from_ty, to_ty, llvm_fn);
    }

    /// A value stored into a slot (a module global, a `var` cell) whose type is a raw nullable record (`T | Null`,
    /// `Named("T") | Null`) while the value itself is held BOXED (an element read out of a boxed `T[] | Null`,
    /// `lin_array_get_tagged`): the slot is read back as the raw nullable pointer, so the box is projected into a fresh +1
    /// record (or null) and the box, which the store consumes, is released (#613). Any other value is stored as it is.
    pub(crate) fn slot_value_for_raw_nullable_record(&mut self, v: BasicValueEnum<'ctx>, value_repr: &lin_ir::repr::Repr, ty: &Type) -> BasicValueEnum<'ctx> {
        let raw_nr = Self::nullable_sealed_record_type(ty).is_some() || Self::is_named_nullable_union(ty);
        if !raw_nr || !matches!(value_repr, lin_ir::repr::Repr::Boxed(_)) || !v.is_pointer_value() {
            return v;
        }
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let Some(rec) = self.project_into_nullable_record(v, &Type::TypeVar(u32::MAX), ty, llvm_fn) else { return v };
        self.builder.call(self.rt.tagged_release, &[v.into()], "");
        rec
    }

    /// Project a non-sealed source (a raw unsealed `LinMap*`, or a boxed `TaggedVal*` AnyVal/union
    /// value) into a raw nullable sealed pointer for a NullableRecord destination (`{...} | Null` or
    /// the self-recursive `Named("T") | Null` alias, #181): `Null` -> null pointer, otherwise a fresh
    /// +1 sealed struct. `None` when `to_ty` is not such a destination.
    pub(crate) fn project_into_nullable_record(
        &mut self,
        val: BasicValueEnum<'ctx>,
        from_ty: &Type,
        to_ty: &Type,
        llvm_fn: inkwell::values::FunctionValue<'ctx>,
    ) -> Option<BasicValueEnum<'ctx>> {
    if let Some((_rec_name, tf)) = self.named_nullable_record(to_ty) {
            let inline_form = Self::nullable_sealed_record_type(to_ty).is_some();
            let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
            // A raw unsealed-object source (`LinMap*`, never null, not a `TaggedVal`): a direct
            // by-name projection into a fresh sealed struct (no tag/null dispatch is meaningful).
            if !Self::is_union_type(from_ty) && !matches!(from_ty, Type::TypeVar(_)) {
                return Some(self.sealed_project_from_hint(val, from_ty, &tf, None));
            }
            let i8_ty = self.context.i8_type();
            let tag = self.builder.call(self.rt.get_tag, &[val.into()], "nr_proj_tag")
                .try_as_basic_value().unwrap_basic().into_int_value();
            let is_null = self.builder.int_compare(
                inkwell::IntPredicate::EQ, tag,
                i8_ty.const_int(TAG_NULL as u64, false),
                "nr_proj_isnull");
            let null_bb = self.context.append_basic_block(llvm_fn, "nr_proj_null");
            let nn_bb = self.context.append_basic_block(llvm_fn, "nr_proj_nn");
            let merge_bb = self.context.append_basic_block(llvm_fn, "nr_proj_merge");
            self.builder.conditional_branch(is_null, null_bb, nn_bb);
            self.builder.position_at_end(null_bb);
            let null_pred = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(merge_bb);
            self.builder.position_at_end(nn_bb);
            let hint = if inline_form { Some(&tf) } else { None };
            let proj = self.sealed_project_from_hint(val, from_ty, &tf, hint);
            let nn_pred = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(merge_bb);
            self.builder.position_at_end(merge_bb);
            let phi = self.builder.phi(ptr_ty, "nr_proj_phi");
            phi.add_incoming(&[(&ptr_ty.const_null(), null_pred), (&proj, nn_pred)]);
            return Some(phi.as_basic_value());
        }
        // `Named("T") | Null` whose record is NOT a sealable one (a boxed record): the slot holds a
        // `TaggedVal*`. Hand back an independent clone so the result is a fresh +1 exactly like the
        // projection above (the lowering registers every boxed -> Named|Null coerce as owned).
        if Self::is_named_nullable_union(to_ty)
            && (matches!(from_ty, Type::TypeVar(_)) || Self::is_union_type(from_ty))
            && val.is_pointer_value()
        {
            let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
            let clone_fn = self.get_or_declare_fn("lin_tagged_clone", ptr_ty.fn_type(&[ptr_ty.into()], false));
            return Some(self.builder.call(clone_fn, &[val.into()], "nr_boxclone").try_as_basic_value().unwrap_basic());
        }
        None
    }

    /// Numeric conversion between two machine scalars (`lin_ir::ConvKind::NumCast` / `IntResize`, and
    /// the same-width identity pairs the table calls `None`). Driven by the conversion table: the
    /// `Coerce` handler dispatches here directly for those kinds instead of walking the cascade.
    pub(crate) fn compile_numeric_convert(&mut self, val: BasicValueEnum<'ctx>, from_ty: &Type, to_ty: &Type) -> BasicValueEnum<'ctx> {
        if val.is_int_value() && to_ty.is_float() {
            let iv = val.into_int_value();
            let ft = if matches!(to_ty, Type::Float32) { self.context.f32_type().into() } else { self.context.f64_type() };
            return if from_ty.is_unsigned() {
                self.builder.unsigned_int_to_float(iv, ft, "ir_u2f").into()
            } else {
                self.builder.signed_int_to_float(iv, ft, "ir_i2f").into()
            };
        }
        if val.is_float_value() && to_ty.is_integer() {
            let fv = val.into_float_value();
            let it = self.llvm_type(to_ty).into_int_type();
            return self.builder.float_to_signed_int(fv, it, "ir_f2i").into();
        }
        if val.is_float_value() && to_ty.is_float() {
            // Float ↔ float width change: fpext (Float32→Float64) or fptrunc
            // (Float64→Float32). Without this arm the value stayed at its source
            // width and the downstream call/store saw the wrong float type.
            let fv = val.into_float_value();
            let ft = self.llvm_type(to_ty).into_float_type();
            let from_bits = fv.get_type().get_bit_width();
            let to_bits = ft.get_bit_width();
            return if to_bits > from_bits {
                self.builder.float_ext(fv, ft, "ir_fpext").into()
            } else if to_bits < from_bits {
                self.builder.float_trunc(fv, ft, "ir_fptrunc").into()
            } else {
                val
            };
        }
        if val.is_int_value() && to_ty.is_integer() {
            let iv = val.into_int_value();
            let it = self.llvm_type(to_ty).into_int_type();
            let from_bits = iv.get_type().get_bit_width();
            let to_bits = it.get_bit_width();
            return if to_bits > from_bits {
                // Widen by the SOURCE type's signedness: a signed Int32 -1 (0xFFFFFFFF)
                // must sign-extend to Int64 -1, not zero-extend to 4294967295. Using
                // zero-extend unconditionally corrupted `val x: Int64 = 0 - 1`.
                if from_ty.is_signed() {
                    self.builder.int_s_extend_or_bit_cast(iv, it, "ir_sext").into()
                } else {
                    self.builder.int_z_extend_or_bit_cast(iv, it, "ir_zext").into()
                }
            } else {
                self.builder.int_truncate_or_bit_cast(iv, it, "ir_trunc").into()
            };
        }
        val
    }

    /// Whether `compile_ir_coerce` from the list type `from` to `to` hands back a new reference (a converted list,
    /// or the same one retained) rather than the borrowed source.
    pub(crate) fn list_coercion_is_fresh(from: &Type, to: &Type) -> bool {
        if from == to {
            return false;
        }
        if let (Type::Array(f), Type::Array(t)) = (from, to) {
            if Self::is_flat_scalar(f) && Self::is_flat_scalar(t) {
                return f != t;
            }
        }
        if let (Type::FixedArray(_), Type::Array(_)) = (from, to) {
            return true;
        }
        if lin_ir::conv_plan(from, to) == Some(lin_ir::ConvKind::NestedArrayReproject) {
            return true;
        }
        match (Self::sealed_array_elem(from), Self::sealed_array_elem(to)) {
            (Some(f), Some(t)) => !Type::same_layout(f, t),
            (None, Some(_)) => true,
            (Some(_), None) => !matches!(to, Type::Array(e) if matches!(e.as_ref(), Type::TypeVar(_))),
            (None, None) => false,
        }
    }

    pub(crate) fn compile_ir_coerce(&mut self, val: BasicValueEnum<'ctx>, from_ty: &Type, to_ty: &Type) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        // A packed sealed record flowing into a self-recursive `Named("T") | Null` slot / param (the
        // raw nullable pointer of a record `T`): the pointer is only the same value when the source
        // has EXACTLY `T`'s layout. A narrower or reordered record (`{ v, next: Null }` into
        // `L = { v, next: L | Null }`) has different field offsets, so it is re-projected into a
        // fresh `T` struct (#481).
        if val.is_pointer_value() && (Self::is_named_nullable_union(to_ty) || Self::nullable_sealed_record_type(to_ty).is_some()) {
            let target = if Self::is_named_nullable_union(to_ty) {
                self.named_nullable_record(to_ty).map(|(_, tf)| tf)
            } else {
                Self::nullable_sealed_record_type(to_ty).cloned()
            };
            if let (Some(sf), Some(tf)) = (Self::sealed_scalar_fields(from_ty), target) {
                if !Type::same_layout(sf, &tf) {
                    return self.sealed_project_from(val, from_ty, &tf);
                }
            }
            // A raw nullable record of another layout (`RR | Null` into `R | Null` / `Named("R") | Null`,
            // a narrower or reordered record; #495): null-guarded re-projection into a fresh `R`.
            if Self::is_named_nullable_union(from_ty) || Self::nullable_sealed_record_type(from_ty).is_some() {
                let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                if let Some(v) = self.reproject_nullable_record(val, from_ty, to_ty, llvm_fn) {
                    return v;
                }
            }
        }
        // A raw unsealed object / AnyVal value stored into a NullableRecord slot (a nested object literal
        // in a recursive record field, #181) must be PROJECTED into the slot's sealed pointer form.
        if val.is_pointer_value()
            && (matches!(from_ty, Type::Object { sealed: false, .. }) || matches!(from_ty, Type::TypeVar(_)))
            && Self::is_named_nullable_union(to_ty)
            && self.named_nullable_record(to_ty).is_some()
        {
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            if let Some(v) = self.project_into_nullable_record(val, from_ty, to_ty, llvm_fn) {
                return v;
            }
        }
        // NOTE (keep-packed-through-record-fields): a kept-packed `TAG_SUMNODE` value that escapes a
        // record field into the type-erased dynamic domain (toString/eq/json) is materialized in the
        // RUNTIME boundary walkers (`lin_tagged_to_string`/`push_json_value`/`lin_tagged_eq`, via the
        // per-type materializer in the SumNode's descriptor). No codegen-side guard is emitted here —
        // a sum-typed `from_ty` value reaching `compile_ir_coerce` may be a RAW `*SumNode` (not a box),
        // so a `get_tag` probe would misread it; the repr-aware `compile_ir_coerce_with_repr` already
        // handles a Packed(SumNode) source's sum→AnyVal materialize before delegating here.
        // A number entering a union that lacks its type is held as the member it widens to.
        if let Type::Union(members) = to_ty {
            if let Some(member) = lin_check::compat::number_member(from_ty, members) {
                let widened = self.compile_numeric_convert(val, from_ty, member);
                return self.compile_ir_coerce(widened, member, to_ty);
            }
        }
        // Numeric widening.
        if from_ty.is_numeric() && to_ty.is_numeric() {
            return self.compile_numeric_convert(val, from_ty, to_ty);
        }
        // NOTE (unboxed-sumtype Stage 1): the sum-type Coerce boundaries (sum→variant projection,
        // sum→AnyVal materialize, AnyVal→sum reconstruction) are implemented as codegen helpers
        // (`sumnode_project_to_sealed` / `sumnode_materialize_to_object` / `sumnode_project_from_boxed`)
        // but are NOT yet wired in here, because they must dispatch on the operand's REPR (proof the
        // value is physically a SumNode), not its TYPE — a tagged union's `Type` is `is_sum_type` true
        // even while its runtime repr is still boxed (the seed is inert pending the ABI; see
        // `repr::type_seed`). Gating on type here would route an existing boxed union through the
        // SumNode reader → UAF. Re-enable together with the repr seed + call ABI.
        // ── Sealed scalar-record boundaries (sealed-records Stage 1) ──────────────────────
        // Order matters: handle sealed→X and X→sealed BEFORE the generic union arms, because a
        // sealed Object is not `is_union_type` but DOES need a representation conversion.
        let from_sealed = Self::sealed_scalar_fields(from_ty).is_some();
        let to_sealed = Self::sealed_scalar_fields(to_ty).is_some();
        // One record type, spelled differently: the same record, not a copy of it.
        if let (Some(from), Some(to)) = (Self::sealed_scalar_fields(from_ty), Self::sealed_scalar_fields(to_ty)) {
            if val.is_pointer_value() && Type::same_layout(from, to) && lin_ir::anon_safety::declared_alike(from_ty, to_ty) && self.deep_same_layout(from, to) {
                return val;
            }
        }
        if to_sealed {
            // PROJECTION: a wider/AnyVal/unsealed/other-sealed source → a fresh sealed struct.
            // Non-mutating; the source keeps its own ownership (released by its own scope).
            if let Some(target_fields) = Self::sealed_scalar_fields(to_ty) {
                // Clone so the borrow checker is happy (target_fields borrows self via to_ty).
                let tf = target_fields.clone();
                // If source hits the TAG_RECORD arm, type safety guarantees it has the SAME
                // sealed layout as to_ty — pass as hint to use const-offset GEP instead of
                // descriptor walk. (The TAG_MAP arm is unaffected by the hint.)
                return self.sealed_project_from_hint(val, from_ty, &tf, Some(&tf));
            }
        }
        if from_sealed {
            // MATERIALIZATION: a sealed struct → dynamic/unsealed representation.
            if let Some(src_fields) = Self::sealed_scalar_fields(from_ty) {
                let sf = src_fields.clone();
                // Stage 6a: DIRECT O(1) wrap as TAG_RECORD for the sealed→`AnyVal` Coerce.
                // Only applied when the target is EXACTLY the JSON/AnyVal type (TypeVar(u32::MAX)
                // or TypeVar in general), NOT for multi-variant Union types (which are synthetic
                // merge unions for if-branches and expect TAG_MAP from lin_unbox_ptr).
                //
                // The restriction is necessary because: multi-variant unions created by if-merge
                // phi nodes are immediately unboxed via `lin_unbox_ptr` + `Coerce(union → Object)`,
                // and `lin_unbox_ptr` for TAG_RECORD returns the sealed struct ptr (not LinMap*)
                // → crashes. Only genuine `AnyVal` slots are fully TAG_RECORD-aware via tag dispatch.
                //
                // `lin_box_record` retains the sealed struct (bumps its RC at offset 0) and
                // returns a fresh +1 TaggedVal*(TAG_RECORD) wrapping the sealed ptr.
                // Runtime consumers (lin_tagged_eq/to_string/push_json_value/transfer/field-access)
                // all have TAG_RECORD arms that dispatch correctly via the named_desc at header offset 16.
                // This is the ONE flow the BRIEF targets: `val j: AnyVal = p` → O(1) wrap, no copy.
                // Pre-6a was: sealed_materialize_to_map + box_value → TAG_MAP (O(n) copy).
                if matches!(to_ty, Type::TypeVar(_) | Type::Named(_)) && !Self::is_sum_type(to_ty) && val.is_pointer_value() {
                    return self.builder.call(self.rt.box_record, &[val.into()], "boxrec")
                        .try_as_basic_value().unwrap_basic();
                }
                // sealed → SUM TYPE: project to a fresh *SumNode. Must come BEFORE the generic
                // `is_union_type` arm below, which would materialize to LinMap+TAG_MAP — the wrong
                // representation for a SUMNODE_FIELD slot. Applies when the concrete source is a
                // sealed Object variant AND the target is a Stage-1 eligible sum union.
                if Self::is_sum_type(to_ty) && val.is_pointer_value() {
                    let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                    let map_val = self.sealed_materialize_to_map(val, &sf);
                    let node = self.sumnode_project_from_boxed(map_val, &Type::object(Default::default()), to_ty, llvm_fn);
                    if map_val.is_pointer_value() {
                        self.builder.call(self.rt.map_release, &[map_val.into_pointer_value().into()], "");
                    }
                    return node;
                }
                // KEEP-PACKED into a mixed union value (the BRIEF's `Connection | Transfer` =
                // tuple | record store): when EVERY object-shaped variant is a SEALED record and no
                // variant is read back as a raw `LinMap*`, wrap the sealed ptr O(1) as TAG_RECORD
                // instead of the O(n) `sealed_materialize_to_map` (which deep-copied the whole Trip
                // graph — ~3 map_alloc + 12 box + 12 map_set per `setTrip` iteration, ~623M times).
                // All read-backs of such a union are already TAG_RECORD-aware (dual-tag `is`,
                // tag-dispatched union field-access, `force_to_map` materialize-on-read). The
                // restriction (no UNSEALED-object / Map variant) excludes exactly the
                // `Coerce(union → unsealed-Object/Map)` path that would `lin_unbox_ptr` the box as a
                // LinMap and misread the sealed struct ptr. `lin_box_record` retains the struct (+1)
                // and the box's release routes to `lin_sealed_release_self` — RC stays balanced
                // exactly as the TAG_MAP path's `box_value` did.
                if Self::is_union_type(to_ty) {
                    if to_ty.union_keeps_record_packed(from_ty) && val.is_pointer_value() {
                        return self.builder.call(self.rt.box_record, &[val.into()], "boxrec_union")
                            .try_as_basic_value().unwrap_basic();
                    }
                    // sealed → multi-variant union (if-merge, named union type) with an unsealed /
                    // Map variant: materialize to LinMap for TAG_MAP. TAG_RECORD would be unboxed by
                    // lin_unbox_ptr on the phi result, returning a sealed ptr instead of LinMap* →
                    // crash.
                    let obj = self.sealed_materialize_to_map(val, &sf);
                    return self.box_value(obj, &Type::object(sf));
                }
                // sealed → unsealed object (non-union target): materialize to LinMap. A field the target
                // types as a sum (or `S | Null`) keeps its node packed instead of being materialized.
                let obj = match to_ty {
                    Type::Object { fields: target, .. } => self.sealed_materialize_to_map_opt(val, &sf, KeepSum::IntoRecord(target)),
                    _ => self.sealed_materialize_to_map(val, &sf),
                };
                return obj;
            }
        }
        // ── FLAT scalar ARRAY width/kind change (e.g. UInt8[] → Int32[]) ──────────────────
        // Two flat scalar arrays with DIFFERENT element types are physically different buffers:
        // each is stored at its element's native stride and tagged with that element kind. Binding
        // a `UInt8[]` value to an `Int32[]` slot reinterpreting the same pointer would read 4 source
        // bytes as one i32 on every indexed access. MATERIALIZE a fresh dest-strided buffer, widening
        // each element (sext/zext/sitofp/fpext via the numeric arm above). Same precedent as the
        // mixed-numeric array literal `[0, 3.14]` coercion (lower's `scalar_numeric_repr_differs`),
        // extended to whole arrays. Handle BEFORE the sealed-array / generic arms.
        // `AnyVal` -> flat scalar array (`val xs: Int32[] = anyVal`, #154): the box may hold a
        // TAGGED (0xFF) array (e.g. a literal bound to AnyVal, or parsed JSON `[1, 2]`) or a flat
        // array of another kind. `lin_array_as_flat` returns a +1-owned flat array of the target
        // kind (same buffer retained when the kind already matches, else a converted copy).
        if let Type::Array(to_e) = to_ty {
            if from_ty.is_any_val() && Self::is_flat_scalar(to_e) && val.is_pointer_value() {
                let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
                let raw = self.builder.call(self.rt.unbox_ptr, &[val.into()], "asflat_unbox")
                    .try_as_basic_value().unwrap_basic();
                let f = self.get_or_declare_fn(
                    "lin_array_as_flat",
                    ptr_ty.fn_type(&[ptr_ty.into(), self.context.i8_type().into()], false));
                let tag = self.context.i8_type().const_int(self.flat_elem_tag(to_e) as u64, false);
                return self.builder.call(f, &[raw.into(), tag.into()], "asflat")
                    .try_as_basic_value().unwrap_basic();
            }
        }
        if let (Type::Array(from_e), Type::Array(to_e)) = (from_ty, to_ty) {
            if Self::is_flat_scalar(from_e)
                && Self::is_flat_scalar(to_e)
                && from_e != to_e
                && val.is_pointer_value()
            {
                return self.flat_array_widen(val, from_e, to_e);
            }
        }
        if let (Type::FixedArray(elems), Type::Array(to_e)) = (from_ty, to_ty) {
            if val.is_pointer_value() {
                return if Self::is_flat_scalar(to_e) {
                    self.tuple_to_flat_array(val, elems, to_e)
                } else {
                    self.tuple_to_list(val, elems, to_ty, to_e)
                };
            }
        }
        // ── Sealed-record ARRAY boundaries (sealed-records Stage 3) ───────────────────────
        // A `MyType[]` is a contiguous unboxed buffer (elem_tag 0xFE); an AnyVal/Object[] is a tagged
        // array of boxed LinMaps. Crossing between them is a per-element PROJECTION /
        // MATERIALIZATION, not a pointer reinterpret. Handle BEFORE the generic union arms.
        let to_sealed_arr = Self::sealed_array_elem(to_ty).is_some();
        let from_sealed_arr = Self::sealed_array_elem(from_ty).is_some();
        if to_sealed_arr && !from_sealed_arr {
            // Wider/AnyVal/Object[] or union source → fresh sealed-record array (each element projected,
            // or a keep-packed O(1) retain when the union's inner is already 0xFD/0xFE).
            if Self::is_union_type(from_ty) {
                // Union/TypeVar source (match narrowing, call-arg unbox): the caller owns the union BOX
                // and will release it at scope exit — that release covers the inner array's ownership.
                // A pure BORROW in the kp path (no extra retain) is correct here in isolation because
                // the single release of the outer box is the sole decrement. The result temp's
                // class in `rc_insert` (an owned conversion result) gets the release that matches the
                // retain the caller added when it owned the narrowed value. `sealed_array_project_owned` handles both `Trip[]|Null → Trip[]` (O(1)) and
                // `AnyVal → Item[]` (O(n)), ALWAYS returning a FRESH +1-OWNED packed array (retain the
                // kept-packed buffer in the kp branch, fresh +1 in rebuild). This is required for an
                // OWNING consumer — a FUNCTION RETURN of `: T[]` whose body is a union box (e.g.
                // `f(): T[] => xs.flatMap(...).reduce(seed, …)`, where `reduce` over an empty array
                // returns the boxed seed): the caller owns the result, so a borrowed projection would
                // leave the returned array aliasing a value that scope-exit then double-released →
                // freed-before-return → corrupt array header (the bug#2 journey corruption). For a
                // BORROWING consumer (a match-arm slot narrowing), the extra +1 is paired with that
                // site's own scope-exit Release, and the `rc_elide` pass cancels the redundant
                // retain/release — verified leak-free (RSS-flat over millions of narrowings). The
                // owning side (func.rs `sealed_array_projection_from_union`) fully releases the source
                // box to balance this retain.
                return self.sealed_array_project_owned(val, from_ty, to_ty, true);
            }
            // Non-union source (e.g. `Array<AnyVal> → R[]` from a val binding's Coerce). The source array
            // is independently registered_owned in the IR scope, so the lowerer emits TWO scope-exit
            // releases: one for the source (`ir_arr_alloc`) and one for the Coerce result (`dst`). In
            // the kp path the Coerce result aliases the source (same pointer) — if the kp branch
            // returned verbatim (no retain), both releases decrement the same rc, freeing the array
            // before the caller's reference is dropped → UAF. Use `sealed_array_project_owned`, which
            // RETAINS in kp path, balancing the two scope-exit releases against the two decrements.
            // (Its rebuild path is unconditionally +1, so only the kp path's retain matters here.)
            // A recursive record's `Array(Named)` field is the same value as the packed target:
            // convert a tagged buffer in place so writes through the target stay visible (#710).
            if lin_ir::repr::named_record_array_into_packed(from_ty, to_ty) {
                return self.sealed_array_project_aliased(val, from_ty, to_ty, true);
            }
            return self.sealed_array_project_owned(val, from_ty, to_ty, true);
        }
        // Two packed record arrays of different element layouts (a view of a wider record array): the
        // buffer cannot be reinterpreted, so each element is projected into a fresh +1 packed array
        // through the tagged view. The tagged intermediate is released here.
        if to_sealed_arr && from_sealed_arr && !Self::is_union_type(from_ty) && val.is_pointer_value() {
            if let (Some(ff), Some(tf)) = (Self::sealed_array_elem(from_ty), Self::sealed_array_elem(to_ty)) {
                if !Type::same_layout(ff, tf) {
                    let tagged = self.sealed_array_to_tagged(val, from_ty);
                    let rebuilt = self.sealed_array_rebuild_from_boxed(tagged, to_ty, true);
                    self.builder.call(self.rt.array_release, &[tagged.into()], "");
                    return rebuilt;
                }
            }
        }
        if from_sealed_arr && !to_sealed_arr {
            if Self::is_union_type(to_ty) {
                // KEEP-PACKED into a union/AnyVal slot (e.g. a `[T[], ...]` FixedArray tuple element):
                // box the sealed-array pointer DIRECTLY (0xFD/0xFE preserved) instead of an O(n)
                // eager materialize to a tagged `Object[]`. The materialize produced a 0xFF
                // dynamic-tagged array, which (a) the typed fused field-get `arr[i].field` can't read
                // → segfault, and (b) deep-copied every element into a boxed `LinMap` and re-copied on
                // each access → the RAPTOR PREP memory blowup. Generic consumers materialize sealed
                // elements ON READ via `lin_array_get_tagged` (it dispatches 0xFE/0xFD), and a coerce
                // BACK to the sealed array type (`union → T[]`) is an O(1) keep-packed retain via
                // `sealed_array_project_owned`. The lowerer's container-insert `Retain` on the source
                // array supplies the slot's owned +1 (`lin_box_array` borrows), so RC stays balanced.
                return self.box_value(val, from_ty);
            }
            // `AnyVal[]` / generic `T[]` target: the SAME array, passed through (keep-packed). Every
            // runtime array primitive dispatches on `elem_tag`, and a throwaway tagged copy silently
            // dropped a callee's `push` / `set`. Mirrors `param_elem_needs_materialize`.
            if matches!(to_ty, Type::Array(e) if matches!(e.as_ref(), Type::TypeVar(_))) {
                return val;
            }
            // An array of OPEN records (`{ "b": Int32 }[]`, an anon-layout specialisation's packed
            // `[o]` returned to an open-typed caller, #507): every element becomes a map, so a nested
            // write (`a[0]["b"] = 7`) reaches the element itself.
            if matches!(to_ty, Type::Array(e) if matches!(e.as_ref(), Type::Object { sealed: false, .. }) && Self::sealed_fields(e).is_none()) {
                return self.sealed_array_to_map_array(val, from_ty);
            }
            // Non-union target (a plain `Object[]` AnyVal array): materialize to the tagged view.
            return self.sealed_array_to_tagged(val, from_ty);
        }
        // ── NESTED sealed-record array (Problem A / Stage 3b) ────────────────────────────────
        // A combinator returning a NESTED sealed structure — `partition: T[][]`, `groupBy: {String:
        // T[]}` (its map values), `chunk: T[][]` — routes through the type-erased boxed fallback,
        // so the boxed `AnyVal` result must be re-projected into the sealed `to_ty`. The one-level
        // sealed-array arms above only fire when `to_ty` IS the sealed array; for an OUTER array
        // whose ELEMENTS contain a sealed array (or sealed record), recurse element-wise: rebuild a
        // tagged outer array, coercing each element from its boxed view into the inner sealed
        // representation. Without this the boxed inner `AnyVal[]` is read as a packed `Pt[]` →
        // misaligned deref / double-free (the `partition`/`groupBy` crash).
        // Gate strictly on a REPRESENTATION CHANGE: only when the source's inner element is a BOXED
        // view (an AnyVal/union/TypeVar — the type-erased boxed-fallback result) while `inner_to` is a
        // concrete sealed-containing structure. A verbatim same-representation array (e.g. building a
        // `Neighbor[]` literal, both sides boxed `Object[]`) must NOT be rebuilt — that would re-project
        // every element through the AnyVal view and corrupt counts (observed: dijkstra `buildAdj`).
        if let (Type::Array(inner_to), Type::Array(inner_from)) = (to_ty, from_ty) {
            // Fire only when `inner_to` contains a sealed (packed) structure AND `inner_from` is NOT
            // that SAME packed representation — i.e. a genuine boxed→packed re-projection. A verbatim
            // same-representation array (a `Neighbor[]` literal: `inner_from == inner_to`) is a pointer
            // pass-through and must NOT be rebuilt (would corrupt counts — dijkstra `buildAdj`). The
            // boxed-fallback result is `Array(Array(TypeVar))`-shaped, whose inner differs from `Pt[]`.
            // Table-driven: the gate is `conv::nested_array` (the same condition, now named).
            if lin_ir::conv_plan(from_ty, to_ty) == Some(lin_ir::ConvKind::NestedArrayReproject)
                && val.is_pointer_value()
            {
                return self.array_coerce_elementwise(val, from_ty, inner_to);
            }
            debug_assert!(
                !(Self::ty_contains_sealed(inner_to)
                    && inner_from.as_ref() != inner_to.as_ref()
                    && !inner_from.layout_eq(inner_to)
                    && !Type::nested_sum_array_passthrough(inner_from, inner_to)
                    && val.is_pointer_value())
                    || lin_ir::conv_plan(from_ty, to_ty) == Some(lin_ir::ConvKind::NestedArrayReproject),
                "conversion table disagrees with the legacy nested-array gate: {from_ty:?} -> {to_ty:?}"
            );
        }
        // AnyVal/Object → typed map `{ String: T }` (ADR-026). A value reaching a map-typed context
        // through the AnyVal supertype — an empty object literal `{}`, an `AnyVal` field read, an `AnyVal`
        // parameter — may be a TAG_MAP (LinMap*) or TAG_RECORD (packed sealed struct). The map
        // accessors require a real `LinMap`. MATERIALIZE via `lin_to_map` which handles both.
        // Skip when the source is already a map (`from_ty` is `Type::Map`): that is a verbatim
        // pointer pass-through. The source may arrive boxed (union/AnyVal TaggedVal*) — unbox to the
        // raw pointer first. The fresh map is +1 owned (`rc_insert` defines the Coerce result owned).
        // `M | Null` -> `M` (a null-narrowing of a map the type already says is a map): a `TAG_MAP` box is a
        // payload unbox plus a retain, so the result is +1 on every path, like `lin_to_map`'s.
        {
            if val.is_pointer_value() && lin_ir::conv_map_narrowing_is_bare_unbox(from_ty, to_ty) {
                // The box may hold a SEALED RECORD (`TAG_RECORD`: an `AnyVal` that was a packed
                // struct reaching a `{ K: V } | Null` slot), which is not a `LinMap`: only a
                // `TAG_MAP` box is a payload unbox (retained below); anything else is materialised
                // by `lin_to_map`, which is already +1.
                let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                let i8_ty = self.context.i8_type();
                let tag = self.builder.load(i8_ty, val.into_pointer_value(), "map_narrow_tag").into_int_value();
                let is_map = self.builder.int_compare(
                    IntPredicate::EQ, tag, i8_ty.const_int(TAG_MAP as u64, false), "map_narrow_is_map");
                let map_bb = self.context.append_basic_block(llvm_fn, "map_narrow_map");
                let other_bb = self.context.append_basic_block(llvm_fn, "map_narrow_other");
                let merge_bb = self.context.append_basic_block(llvm_fn, "map_narrow_merge");
                self.builder.conditional_branch(is_map, map_bb, other_bb);
                self.builder.position_at_end(map_bb);
                let unboxed = self.builder.call(self.rt.unbox_ptr, &[val.into()], "map_narrow_unbox")
                    .try_as_basic_value().unwrap_basic();
                self.emit_rc_retain_inline(unboxed.into_pointer_value());
                self.builder.unconditional_branch(merge_bb);
                let map_end = self.builder.get_insert_block().unwrap();
                self.builder.position_at_end(other_bb);
                let to_map = self.get_or_declare_fn(self.union_to_map_fn(), ptr_ty.fn_type(&[ptr_ty.into()], false));
                let materialised = self.builder.call(to_map, &[val.into()], "map_narrow_to_map")
                    .try_as_basic_value().unwrap_basic();
                self.builder.unconditional_branch(merge_bb);
                let other_end = self.builder.get_insert_block().unwrap();
                self.builder.position_at_end(merge_bb);
                let phi = self.builder.phi(ptr_ty, "map_narrow_phi");
                phi.add_incoming(&[(&unboxed, map_end), (&materialised, other_end)]);
                return phi.as_basic_value();
            }
        }
        if matches!(to_ty, Type::Map { .. }) && !matches!(from_ty, Type::Map { .. }) && val.is_pointer_value() {
            // The runtime value may be EITHER a real `LinMap` (a `{ String: T }` value flowing
            // through the AnyVal supertype — e.g. a nested map read as `T|Null`) or a TAG_RECORD
            // (a sealed struct). The two have incompatible layouts and the raw pointer carries no tag,
            // so dispatch on the BOXED value's tag at runtime via `lin_to_map`: TAG_MAP → retain +
            // return as-is (preserve identity, no copy); TAG_RECORD → materialize a fresh `LinMap`.
            // A union source is already a boxed `TaggedVal*`; box a concrete object source first
            // so `lin_to_map` always has a tag to read.
            let boxed = if Self::is_union_type(from_ty) {
                val
            } else {
                self.box_value(val, from_ty)
            };
            let name = if Self::is_union_type(from_ty) { self.union_to_map_fn() } else { "lin_to_map" };
            let f = self.get_or_declare_fn(name, ptr_ty.fn_type(&[ptr_ty.into()], false));
            let m = self.builder.call(f, &[boxed.into()], "to_map").try_as_basic_value().unwrap_basic();
            // If we boxed a concrete source just to read its tag, free that transient box shell
            // (its inner was not consumed by lin_to_map — the map took its own retains).
            if !Self::is_union_type(from_ty) && boxed.is_pointer_value() {
                let free_box = self.get_or_declare_fn("lin_tagged_free_box_if_distinct",
                    self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                self.builder.call(free_box, &[boxed.into(), m.into()], "");
            }
            return m;
        }
        // D3b: Unsealed Object widening into a NARROWER unsealed Object slot. Both are physically
        // LinMap*; the source has extra or different fields the slot does not. Project-copy into
        // a fresh LinMap with exactly to_ty's fields, severing sharing.
        if let (Type::Object { sealed: false, fields: to_fields, .. }, Type::Object { sealed: false, .. }) = (to_ty, from_ty) {
            let tf = to_fields.clone();
            return self.boxed_object_project(val, &tf);
        }
        // SUM TYPE → SAME SUM TYPE: when both sides are sum-type-eligible (physically *SumNode) and
        // share the same discriminant, the value is already the right representation — carry it
        // verbatim. This fires when two expansions of the same recursive type (e.g. the `Expr` param
        // type vs the `Cursor.node` field type) are structurally different enough that `from != to`
        // returns true in `sealed_repr_differs`, but both are still physically *SumNode pointers.
        // Materializing + re-boxing in this case would corrupt the tree.
        if Self::is_sum_type(to_ty) && Self::is_sum_type(from_ty) {
            return val;
        }
        // OBJECT → SUM TYPE: when the target is a sum-type union (a *SumNode slot — e.g. the `node`
        // field of a sealed `Cursor` or the `left`/`right` fields of a sealed `BinOp`), the source
        // object must be projected into a fresh *SumNode rather than boxed into a generic TaggedVal.
        // `box_value` would produce TAG_MAP/TAG_RECORD (wrong representation for a SUMNODE_FIELD
        // slot) and the sumnode materializer would read garbage.  Only applies when `from_ty` is a
        // concrete Object (not a union/TypeVar — those might already carry a *SumNode or a TaggedVal;
        // the NOTE above explains why we cannot gate on type for a union source).
        if Self::is_sum_type(to_ty)
            && matches!(from_ty, Type::Object { .. })
            && val.is_pointer_value()
        {
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            // For a sealed source, materialize to a fresh LinMap* so the per-sum-type projector
            // (which calls lin_map_get to read the discriminant) receives the correct layout.
            let (map_val, release_map) = if let Some(sf) = Self::sealed_scalar_fields(from_ty) {
                let sf = sf.clone();
                (self.sealed_materialize_to_map(val, &sf), true)
            } else {
                (val, false)
            };
            // Non-union source path in sumnode_project_from_boxed: passes map_val straight to the
            // per-type projector without tag-probing (correct, since map_val is a raw LinMap*).
            let node = self.sumnode_project_from_boxed(map_val, &Type::object(Default::default()), to_ty, llvm_fn);
            // Release the intermediate LinMap that sealed_materialize_to_map freshly allocated.
            if release_map && map_val.is_pointer_value() {
                self.builder.call(self.rt.map_release, &[map_val.into_pointer_value().into()], "");
            }
            return node;
        }
        // Box to union. Use heap boxing (lin_box_*) rather than a stack alloca, because
        // a coerced value may escape its defining function (returned, stored in an array,
        // captured) — a stack TaggedVal would dangle.
        if Self::is_union_type(to_ty) {
            return self.box_value(val, from_ty);
        }
        // Unbox from union.
        if Self::is_union_type(from_ty) && val.is_pointer_value() {
            return self.unbox_tagged_val_to_type(val, to_ty);
        }
        let _ = (from_ty, to_ty);
        if val.get_type() == self.llvm_type(to_ty) { val } else { ptr_ty.const_null().into() }
    }

}
/// State of the cycle-safe deep re-projection worker whose body is being emitted (#501). `obj` is
/// the source struct being copied; its nested re-projected record fields are collected in
/// `deferred` (field, source type, target type) instead of being projected, so the worker can enter
/// the copy into `map` first. `map` is the worker's source->copy map argument.
pub(crate) struct NrrpCtx<'ctx> {
    pub(crate) obj: BasicValueEnum<'ctx>,
    pub(crate) map: inkwell::values::PointerValue<'ctx>,
    pub(crate) deferred: Vec<(String, Type, Type)>,
}
