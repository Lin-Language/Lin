//! Codegen for the `{ i8 tag, i64 payload }` pair held by `Repr::FlatBox` (`lin_ir::flat_box`).
//!
//! The pair owns a +1 on `payload` exactly when `tag` is not the scalar's tag; a union of heap types has no
//! scalar. A borrowed read of
//! it (a pattern test, an unbox) goes through a stack `TaggedVal` view; only a conversion to a
//! boxed temp allocates.

use inkwell::values::{BasicValueEnum, IntValue, PointerValue, StructValue};

use lin_check::types::Type;
use lin_common::tags::*;

use super::builder_ext::BuilderExt;
use super::rc::IMMORTAL_RC;
use super::Codegen;

impl<'ctx> Codegen<'ctx> {
    /// The scalar of a pair-eligible `Scalar | Object` type.
    pub(crate) fn flat_box_scalar_type(ty: &Type) -> Option<Type> {
        lin_ir::flat_box::flat_box_scalar(ty).cloned()
    }

    /// Whether a function returning `ty` returns the pair.
    pub(crate) fn returns_pair(ty: &Type) -> bool {
        lin_ir::flat_box::returns_pair(ty)
    }

    /// The LLVM type of a parameter slot of static type `ty`: the pair for a `Scalar | Object`.
    pub(crate) fn slot_type(&self, ty: &Type) -> inkwell::types::BasicTypeEnum<'ctx> {
        if Self::flat_box_scalar_type(ty).is_some() {
            self.fb_struct_type().into()
        } else {
            self.llvm_type(ty)
        }
    }

    pub(crate) fn fb_struct_type(&self) -> inkwell::types::StructType<'ctx> {
        self.context.struct_type(&[self.context.i8_type().into(), self.context.i64_type().into()], false)
    }

    /// The box tag a scalar of type `s` carries when boxed.
    pub(crate) fn fb_scalar_tag(s: &Type) -> u8 {
        match s {
            Type::Int32 => TAG_INT32,
            Type::Float64 => TAG_FLOAT64,
            _ => TAG_INT64,
        }
    }

    pub(crate) fn fb_make(&self, tag: IntValue<'ctx>, payload: IntValue<'ctx>) -> StructValue<'ctx> {
        let st = self.fb_struct_type();
        let s0 = self.builder.insert_value(st.const_zero(), tag, 0, "fb_set_tag").into_struct_value();
        self.builder.insert_value(s0, payload, 1, "fb_set_payload").into_struct_value()
    }

    pub(crate) fn fb_tag(&self, pair: StructValue<'ctx>) -> IntValue<'ctx> {
        self.builder.extract_value(pair, 0, "fb_tag").into_int_value()
    }

    pub(crate) fn fb_payload(&self, pair: StructValue<'ctx>) -> IntValue<'ctx> {
        self.builder.extract_value(pair, 1, "fb_payload").into_int_value()
    }

    /// The pair holding the scalar `v` of type `s`.
    pub(crate) fn fb_from_scalar(&mut self, v: BasicValueEnum<'ctx>, s: &Type) -> StructValue<'ctx> {
        let flat = self.flat_union_scalar_value(v, s);
        let bits = self.builder.extract_value(flat, 1, "fb_bits").into_int_value();
        let tag = self.context.i8_type().const_int(Self::fb_scalar_tag(s) as u64, false);
        self.fb_make(tag, bits)
    }

    /// The pair holding the packed sealed record `rec`, with its own +1 on it. The record's owner
    /// keeps its reference; no box is allocated.
    pub(crate) fn fb_from_record(&mut self, rec: PointerValue<'ctx>) -> StructValue<'ctx> {
        self.emit_rc_retain_inline(rec);
        let payload = self.builder.ptr_to_int(rec, self.context.i64_type(), "fb_rec_payload");
        self.fb_make(self.context.i8_type().const_int(TAG_RECORD as u64, false), payload)
    }

    /// The pair holding `value`, a `from_ty` that is not a sealed record, with its own +1 on it.
    pub(crate) fn fb_from_heap(&mut self, from_ty: &Type, value: BasicValueEnum<'ctx>) -> StructValue<'ctx> {
        let i64_ty = self.context.i64_type();
        let tag = match from_ty {
            Type::Null => return self.fb_struct_type().const_zero(),
            Type::Str | Type::StrLit(_) => TAG_STR,
            Type::Array(_) => TAG_ARRAY,
            _ => TAG_MAP,
        };
        let ptr = value.into_pointer_value();
        self.emit_rc_retain_inline(ptr);
        let payload = self.builder.ptr_to_int(ptr, i64_ty, "fb_heap_payload");
        self.fb_make(self.context.i8_type().const_int(tag as u64, false), payload)
    }

    /// The pair owning a map of the fields of the sealed record `record`, a `from_ty`.
    pub(crate) fn fb_from_record_as_map(&mut self, from_ty: &Type, record: PointerValue<'ctx>) -> StructValue<'ctx> {
        let fields = Self::sealed_fields(from_ty).expect("a sealed record").clone();
        let map = self.sealed_materialize_to_map(record.into(), &fields).into_pointer_value();
        let payload = self.builder.ptr_to_int(map, self.context.i64_type(), "fb_map_payload");
        self.fb_make(self.context.i8_type().const_int(TAG_MAP as u64, false), payload)
    }

    /// The scalar of type `s` held by `pair` (the caller has established the scalar tag).
    pub(crate) fn fb_scalar_value(&mut self, pair: StructValue<'ctx>, s: &Type) -> BasicValueEnum<'ctx> {
        self.flat_union_extract_scalar(pair, s)
    }

    pub(crate) fn fb_is_scalar(&self, pair: StructValue<'ctx>, s: &Type) -> IntValue<'ctx> {
        let tag = self.fb_tag(pair);
        self.builder.int_compare(
            inkwell::IntPredicate::EQ,
            tag,
            self.context.i8_type().const_int(Self::fb_scalar_tag(s) as u64, false),
            "fb_is_scalar",
        )
    }

    /// A stack `TaggedVal` view of `pair`: borrowed, never freed.
    pub(crate) fn fb_view(&mut self, pair: StructValue<'ctx>) -> PointerValue<'ctx> {
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let tagged_ty = self.context.struct_type(&[i8_ty.into(), i8_ty.array_type(7).into(), i64_ty.into()], false);
        let slot = self.entry_block_alloca(tagged_ty, "fb_view");
        let tag_p = self.builder.struct_gep(tagged_ty, slot, 0, "fb_view_tag");
        self.builder.store(tag_p, self.fb_tag(pair));
        let pad_p = self.builder.struct_gep(tagged_ty, slot, 1, "fb_view_pad");
        self.builder.store(pad_p, i8_ty.array_type(7).const_zero());
        let payload_p = self.builder.struct_gep(tagged_ty, slot, 2, "fb_view_payload");
        self.builder.store(payload_p, self.fb_payload(pair));
        slot
    }

    /// A fresh owned `TaggedVal*` holding `pair`'s tag and payload; the pair's +1 moves into the box.
    pub(crate) fn fb_to_box(&mut self, pair: StructValue<'ctx>) -> PointerValue<'ctx> {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let f = self.get_or_declare_fn(
            "lin_box_tagged",
            ptr_ty.fn_type(&[self.context.i8_type().into(), self.context.i64_type().into()], false),
        );
        self.builder
            .call(f, &[self.fb_tag(pair).into(), self.fb_payload(pair).into()], "fb_box")
            .try_as_basic_value()
            .unwrap_basic()
            .into_pointer_value()
    }

    /// The pair held by the owned box `p`; the box's +1 on its payload moves into the pair and the
    /// shell is freed.
    pub(crate) fn fb_from_box_consume(&mut self, p: PointerValue<'ctx>, s: Option<&Type>) -> StructValue<'ctx> {
        let pair = self.fb_from_box_view(p, s);
        self.builder.call(self.get_or_declare_fn(
            "lin_tagged_free_box",
            self.context.void_type().fn_type(&[self.context.ptr_type(inkwell::AddressSpace::default()).into()], false),
        ), &[p.into()], "");
        pair
    }

    /// The pair read out of the box `p` without taking a reference: a borrowed view.
    pub(crate) fn fb_from_box_view(&mut self, p: PointerValue<'ctx>, s: Option<&Type>) -> StructValue<'ctx> {
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let safe = self.tagged_or_null_box(p);
        let tag = self.builder.load(i8_ty, safe, "fb_ld_tag").into_int_value();
        let payload_p = unsafe { self.builder.gep(i8_ty, safe, &[i64_ty.const_int(8, false)], "fb_ld_payload_p") };
        let payload = self.builder.load(i64_ty, payload_p, "fb_ld_payload").into_int_value();
        match s {
            Some(s) => self.fb_normalise(tag, payload, s),
            None => self.fb_make(tag, payload),
        }
    }

    /// The pair for a box whose scalar may carry a different numeric tag than the pair's scalar `s`
    /// (an `Int64` widened into `Float64 | Error` is boxed with the integer tag). Integer tags are
    /// converted by value; object tags pass through.
    fn fb_normalise(&mut self, tag: IntValue<'ctx>, payload: IntValue<'ctx>, s: &Type) -> StructValue<'ctx> {
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let c = |v: u8| i8_ty.const_int(v as u64, false);
        let is_i32 = self.builder.int_compare(inkwell::IntPredicate::EQ, tag, c(TAG_INT32), "fb_n_i32");
        let is_i64 = self.builder.int_compare(inkwell::IntPredicate::EQ, tag, c(TAG_INT64), "fb_n_i64");
        // A `UInt64` keeps its own tag; its payload is read unsigned.
        let is_u64 = self.builder.int_compare(inkwell::IntPredicate::EQ, tag, c(TAG_UINT64), "fb_n_u64");
        let is_signed = self.builder.or(is_i32, is_i64, "fb_n_signed");
        let is_int = self.builder.or(is_signed, is_u64, "fb_n_int");
        match s {
            Type::Float64 => {
                let f64_ty = self.context.f64_type();
                let from_signed = self.builder.signed_int_to_float(payload, f64_ty, "fb_n_sitofp");
                let from_unsigned = self.builder.unsigned_int_to_float(payload, f64_ty, "fb_n_uitofp");
                let as_f = self.builder.select(is_u64, from_unsigned, from_signed, "fb_n_itof").into_float_value();
                let from_int = self.builder.bit_cast(as_f, i64_ty, "fb_n_ibits").into_int_value();
                let is_f32 = self.builder.int_compare(inkwell::IntPredicate::EQ, tag, c(TAG_FLOAT32), "fb_n_f32");
                let lo = self.builder.int_truncate_or_bit_cast(payload, self.context.i32_type(), "fb_n_lo");
                let f32v = self.builder.bit_cast(lo, self.context.f32_type(), "fb_n_f32v").into_float_value();
                let widened = self.builder.float_ext(f32v, f64_ty, "fb_n_fext");
                let from_f32 = self.builder.bit_cast(widened, i64_ty, "fb_n_fbits").into_int_value();
                let p1 = self.builder.select(is_f32, from_f32, payload, "fb_n_p1").into_int_value();
                let p2 = self.builder.select(is_int, from_int, p1, "fb_n_p2").into_int_value();
                let t1 = self.builder.select(is_f32, c(TAG_FLOAT64), tag, "fb_n_t1").into_int_value();
                let t2 = self.builder.select(is_int, c(TAG_FLOAT64), t1, "fb_n_t2").into_int_value();
                self.fb_make(t2, p2)
            }
            _ => {
                let t = self.builder.select(is_int, c(Self::fb_scalar_tag(s)), tag, "fb_n_t").into_int_value();
                self.fb_make(t, payload)
            }
        }
    }

    /// The pair owning its own +1, cloned from the box `p`.
    pub(crate) fn fb_from_box_clone(&mut self, p: PointerValue<'ctx>, s: Option<&Type>) -> StructValue<'ctx> {
        let pair = self.fb_from_box_view(p, s);
        self.fb_retain(pair, s);
        pair
    }

    /// An independently owned copy of `pair`: a retain of the payload unless the tag is that of the scalar `s`.
    /// A packed record's count is bumped inline.
    pub(crate) fn fb_retain(&mut self, pair: StructValue<'ctx>, s: Option<&Type>) {
        self.fb_if_heap(pair, s, |this, pair| {
            this.fb_if_record(
                pair,
                |this, rec| this.emit_rc_retain_inline(rec),
                |this, pair| {
                    let view = this.fb_view(pair);
                    let f = this.get_or_declare_fn(
                        "lin_tagged_retain",
                        this.context.void_type().fn_type(&[this.context.ptr_type(inkwell::AddressSpace::default()).into()], false),
                    );
                    this.builder.call(f, &[view.into()], "");
                },
            );
        });
    }

    /// Drop `pair`'s +1: a payload release unless the tag is the scalar's. A packed record that
    /// other owners still hold is decremented inline; the last reference, an immortal count, a
    /// shared count and every other object go to the runtime.
    pub(crate) fn fb_release(&mut self, pair: StructValue<'ctx>, s: Option<&Type>) {
        self.fb_if_heap(pair, s, |this, pair| {
            let i32_ty = this.context.i32_type();
            let ptr_ty = this.context.ptr_type(inkwell::AddressSpace::default());
            let llvm_fn = this.builder.get_insert_block().unwrap().get_parent().unwrap();
            let rec_bb = this.context.append_basic_block(llvm_fn, "fb_rel_rec");
            let dec_bb = this.context.append_basic_block(llvm_fn, "fb_rel_dec");
            let call_bb = this.context.append_basic_block(llvm_fn, "fb_rel_call");
            let done_bb = this.context.append_basic_block(llvm_fn, "fb_rel_done");
            let tag = this.fb_tag(pair);
            let is_rec = this.builder.int_compare(
                inkwell::IntPredicate::EQ,
                tag,
                this.context.i8_type().const_int(TAG_RECORD as u64, false),
                "fb_is_rec",
            );
            this.builder.conditional_branch(is_rec, rec_bb, call_bb);

            this.builder.position_at_end(rec_bb);
            let payload = this.fb_payload(pair);
            let rec = this.builder.build_int_to_ptr(payload, ptr_ty, "fb_rec_ptr").unwrap();
            let rc = this.builder.load(i32_ty, rec, "fb_rel_rc").into_int_value();
            // Plain counts 2..IMMORTAL_RC: `rc - 2 < IMMORTAL_RC - 2`, one unsigned compare.
            let off = this.builder.int_sub(rc, i32_ty.const_int(2, false), "fb_rel_off");
            let held = this.builder.int_compare(
                inkwell::IntPredicate::ULT,
                off,
                i32_ty.const_int(IMMORTAL_RC as u64 - 2, false),
                "fb_rel_held",
            );
            if this.seal_globals {
                this.builder.conditional_branch(held, dec_bb, call_bb);
            } else {
                // No shared counts in a program that never spawns a thread: a count at or above
                // IMMORTAL_RC is immortal, and its release is inert.
                let rest_bb = this.context.append_basic_block(llvm_fn, "fb_rel_rest");
                this.builder.conditional_branch(held, dec_bb, rest_bb);
                this.builder.position_at_end(rest_bb);
                let imm = this.builder.int_compare(inkwell::IntPredicate::UGE, rc, i32_ty.const_int(IMMORTAL_RC as u64, false), "fb_rel_imm");
                this.builder.conditional_branch(imm, done_bb, call_bb);
            }

            this.builder.position_at_end(dec_bb);
            let dec = this.builder.int_sub(rc, i32_ty.const_int(1, false), "fb_rel_new");
            this.builder.store(rec, dec);
            this.builder.unconditional_branch(done_bb);

            this.builder.position_at_end(call_bb);
            let view = this.fb_view(pair);
            let f = this.get_or_declare_fn("lin_tagged_release_payload", this.context.void_type().fn_type(&[ptr_ty.into()], false));
            this.builder.call(f, &[view.into()], "");
            this.builder.unconditional_branch(done_bb);

            this.builder.position_at_end(done_bb);
        });
    }

    /// Run `record` on the payload pointer when `pair` holds a packed record, `other` otherwise.
    fn fb_if_record(
        &mut self,
        pair: StructValue<'ctx>,
        record: impl FnOnce(&mut Self, PointerValue<'ctx>),
        other: impl FnOnce(&mut Self, StructValue<'ctx>),
    ) {
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let tag = self.fb_tag(pair);
        let is_rec = self.builder.int_compare(
            inkwell::IntPredicate::EQ,
            tag,
            self.context.i8_type().const_int(TAG_RECORD as u64, false),
            "fb_is_rec",
        );
        let rec_bb = self.context.append_basic_block(llvm_fn, "fb_rec");
        let other_bb = self.context.append_basic_block(llvm_fn, "fb_other");
        let join_bb = self.context.append_basic_block(llvm_fn, "fb_rec_join");
        self.builder.conditional_branch(is_rec, rec_bb, other_bb);
        self.builder.position_at_end(rec_bb);
        let payload = self.fb_payload(pair);
        let rec = self.builder.build_int_to_ptr(payload, self.context.ptr_type(inkwell::AddressSpace::default()), "fb_rec_ptr").unwrap();
        record(self, rec);
        self.builder.unconditional_branch(join_bb);
        self.builder.position_at_end(other_bb);
        other(self, pair);
        self.builder.unconditional_branch(join_bb);
        self.builder.position_at_end(join_bb);
    }

    fn fb_if_heap(
        &mut self,
        pair: StructValue<'ctx>,
        s: Option<&Type>,
        body: impl FnOnce(&mut Self, StructValue<'ctx>),
    ) {
        let Some(s) = s else { return body(self, pair) };
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let is_scalar = self.fb_is_scalar(pair, s);
        let heap_bb = self.context.append_basic_block(llvm_fn, "fb_heap");
        let cont_bb = self.context.append_basic_block(llvm_fn, "fb_cont");
        self.builder.conditional_branch(is_scalar, cont_bb, heap_bb);
        self.builder.position_at_end(heap_bb);
        body(self, pair);
        self.builder.unconditional_branch(cont_bb);
        self.builder.position_at_end(cont_bb);
    }
}
