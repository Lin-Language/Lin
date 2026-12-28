//! By-value records and sums (`Repr::Copy`, `lin_ir::copy`, PERFORMANCE.md § Copy records).
//!
//! A `Repr::Copy` temp is a pointer to storage in the function's entry block shaped like the packed
//! object (header, then payload), so a field read or tag test is the packed one. The storage is
//! private to the temp and holds an immortal header; every transfer between two such temps copies
//! the payload slot by slot (`copy_slots`), which SROA turns into SSA scalars.

use inkwell::values::{BasicValueEnum, FunctionValue, PointerValue};
use inkwell::AddressSpace;
use lin_check::types::Type;
use lin_ir::repr::Layout;

use super::builder_ext::BuilderExt;
use super::Codegen;

impl<'ctx> Codegen<'ctx> {
    /// Byte size of the packed object of `layout`, and the offset its copied payload starts at (a sum
    /// node's tag word is part of the payload).
    pub(crate) fn copy_extent(layout: &Layout) -> (u64, u64) {
        match layout {
            Layout::PackedStruct { fields } => (Self::sealed_struct_size(fields), Self::SEALED_HEADER),
            Layout::SumNode { sum_ty } => (Self::sumnode_total_size(&Type::sum_canon(sum_ty)), Self::SUMNODE_TAG_OFFSET),
            other => unreachable!("not a by-value layout: {other:?}"),
        }
    }

    /// Entry-block storage for one by-value temp of `layout`, with its header written once on entry.
    pub(crate) fn copy_storage(&mut self, layout: &Layout, llvm_fn: FunctionValue<'ctx>) -> PointerValue<'ctx> {
        let (total, _) = Self::copy_extent(layout);
        let i64_ty = self.context.i64_type();
        let i32_ty = self.context.i32_type();
        let i8_ty = self.context.i8_type();
        let (desc, named_desc) = match layout {
            Layout::PackedStruct { fields } => (self.context.ptr_type(AddressSpace::default()).const_null(), Some(self.sealed_named_descriptor(fields))),
            Layout::SumNode { sum_ty } => (self.sumnode_descriptor(&Type::sum_canon(sum_ty)), None),
            other => unreachable!("not a by-value layout: {other:?}"),
        };
        let saved = self.builder.get_insert_block();
        let saved_loc = self.current_dbg_loc.get();
        self.unset_dbg_loc();
        let entry = llvm_fn.get_first_basic_block().expect("function has an entry block");
        match entry.get_first_instruction() {
            Some(first) => self.builder.position_before(&first),
            None => self.builder.position_at_end(entry),
        }
        debug_assert_eq!(total % 8, 0);
        let obj = self.builder.alloca(i64_ty.array_type((total / 8) as u32), "copy_val");
        self.builder.store(obj, i32_ty.const_int(Self::SEALED_IMMORTAL_RC as u64, false));
        let size_p = unsafe { self.builder.gep(i8_ty, obj, &[i64_ty.const_int(4, false)], "copy_size_p") };
        self.builder.store(size_p, i32_ty.const_int(total, false));
        let desc_p = unsafe { self.builder.gep(i8_ty, obj, &[i64_ty.const_int(8, false)], "copy_desc_p") };
        self.builder.store(desc_p, desc);
        if let Some(named_desc) = named_desc {
            let named_p = unsafe { self.builder.gep(i8_ty, obj, &[i64_ty.const_int(16, false)], "copy_ndesc_p") };
            self.builder.store(named_p, named_desc);
        }
        if let Some(bb) = saved {
            self.builder.position_at_end(bb);
        }
        if let Some(loc) = saved_loc {
            self.set_dbg_loc(loc);
        }
        obj
    }

    /// What a copy of `layout` transfers, as (offset, type) slots: each field of a record at its own
    /// type, so a copy of an `Int32` or `Float32` field is that load and store and not a word to be
    /// narrowed afterwards; a sum node's tag word and payload as payload, since its variants overlap.
    fn copy_slots(&self, layout: &Layout) -> Vec<(u64, inkwell::types::BasicTypeEnum<'ctx>)> {
        match layout {
            Layout::PackedStruct { fields } => fields.iter().map(|(name, ty)| (Self::sealed_field_layout(fields, name).0, self.llvm_type(ty))).collect(),
            _ => {
                let (total, start) = Self::copy_extent(layout);
                (start..total).step_by(8).map(|off| (off, self.context.i64_type().into())).collect()
            }
        }
    }

    /// The payload of the object of `layout` at `src` (a heap object or by-value storage).
    pub(crate) fn copy_load(&mut self, layout: &Layout, src: PointerValue<'ctx>) -> Vec<BasicValueEnum<'ctx>> {
        let i64_ty = self.context.i64_type();
        let i8_ty = self.context.i8_type();
        self.copy_slots(layout)
            .into_iter()
            .map(|(off, ty)| {
                let p = unsafe { self.builder.gep(i8_ty, src, &[i64_ty.const_int(off, false)], "copy_src_p") };
                self.builder.load(ty, p, "copy_slot")
            })
            .collect()
    }

    pub(crate) fn copy_store(&mut self, layout: &Layout, dst: PointerValue<'ctx>, values: &[BasicValueEnum<'ctx>]) {
        let i64_ty = self.context.i64_type();
        let i8_ty = self.context.i8_type();
        for ((off, _), v) in self.copy_slots(layout).into_iter().zip(values) {
            let p = unsafe { self.builder.gep(i8_ty, dst, &[i64_ty.const_int(off, false)], "copy_dst_p") };
            self.builder.store(p, *v);
        }
        if let Layout::SumNode { .. } = layout {
            if std::env::var("LIN_MODEL_SHARED").as_deref() == Ok("header") {
                let i32_ty = self.context.i32_type();
                let (total, _) = Self::copy_extent(layout);
                let tag = self.builder.build_int_truncate(values[0].into_int_value(), i32_ty, "model_tag").unwrap();
                let id = self.builder.int_add(tag, i32_ty.const_int(1, false), "model_id");
                let hi = self.builder.build_left_shift(id, i32_ty.const_int(16, false), "model_hi").unwrap();
                let word = self.builder.build_or(hi, i32_ty.const_int(total, false), "model_word").unwrap();
                let p = unsafe { self.builder.gep(i8_ty, dst, &[i64_ty.const_int(4, false)], "model_word_p") };
                self.builder.store(p, word);
            }
        }
    }

    /// Build the variant `disc` of an all-scalar sum into fresh by-value storage.
    pub(crate) fn sumnode_construct_copy(
        &mut self,
        layout: &Layout,
        disc: &str,
        field_vals: &[(String, BasicValueEnum<'ctx>, Type)],
        llvm_fn: FunctionValue<'ctx>,
    ) -> PointerValue<'ctx> {
        let Layout::SumNode { sum_ty } = layout else { unreachable!("not a sum layout") };
        let sum_ty = Type::sum_canon(sum_ty);
        let node = self.copy_storage(layout, llvm_fn);
        let tag = Self::sumnode_variant_tag(&sum_ty, disc).expect("sumnode_construct_copy: unknown variant");
        let payload_fields = Self::sumnode_variant_by_disc(&sum_ty, disc).expect("sumnode_construct_copy: unknown variant payload");
        let disc_key = Self::sum_type_discriminant(&sum_ty).expect("sumnode_construct_copy: not a sum type");
        let i64_ty = self.context.i64_type();
        let i8_ty = self.context.i8_type();
        let (total, start) = Self::copy_extent(layout);
        // The whole payload is copied on every transfer: a narrower variant leaves no word undefined.
        for off in (start..total).step_by(8) {
            let p = unsafe { self.builder.gep(i8_ty, node, &[i64_ty.const_int(off, false)], "copy_zero_p") };
            self.builder.store(p, i64_ty.const_zero());
        }
        let tag_p = unsafe { self.builder.gep(i8_ty, node, &[i64_ty.const_int(Self::SUMNODE_TAG_OFFSET, false)], "copy_tag_p") };
        self.builder.store(tag_p, self.context.i32_type().const_int(tag as u64, false));
        if std::env::var("LIN_MODEL_SHARED").as_deref() == Ok("header") {
            let word = total | ((tag as u64 + 1) << 16);
            let p = unsafe { self.builder.gep(i8_ty, node, &[i64_ty.const_int(4, false)], "model_word_p") };
            self.builder.store(p, self.context.i32_type().const_int(word, false));
        }
        for (name, val, val_ty) in field_vals {
            if name == &disc_key {
                continue;
            }
            let Some(fld_ty) = payload_fields.get(name) else { continue };
            let offset = Self::sumnode_field_offset(&payload_fields, name);
            let p = unsafe { self.builder.gep(i8_ty, node, &[i64_ty.const_int(offset, false)], "copy_set_p") };
            let stored = if val_ty == fld_ty { *val } else { self.compile_ir_coerce(*val, val_ty, fld_ty) };
            self.builder.store(p, stored);
        }
        node
    }

    /// How many times each temp of `func` is used (instruction operands and terminators).
    pub(crate) fn temp_use_counts(func: &lin_ir::ir::LinFunction) -> std::collections::HashMap<lin_ir::ir::Temp, usize> {
        let mut counts = std::collections::HashMap::new();
        for b in &func.blocks {
            let uses = b.instructions.iter().flat_map(|i| lin_ir::liveness::instr_use_def(i).0).chain(lin_ir::liveness::terminator_uses(&b.terminator));
            for u in uses {
                *counts.entry(u).or_insert(0) += 1;
            }
        }
        counts
    }

    /// Copy every pending by-value phi's staged value into the phi's own storage (once the block's
    /// LLVM phi nodes are all emitted).
    pub(crate) fn copy_phis_arrive(
        &mut self,
        func: &lin_ir::ir::LinFunction,
        pending: &mut Vec<lin_ir::ir::Temp>,
        stage: &std::collections::HashMap<lin_ir::ir::Temp, PointerValue<'ctx>>,
        temp_map: &std::collections::HashMap<lin_ir::ir::Temp, BasicValueEnum<'ctx>>,
    ) {
        let loaded: Vec<_> = pending
            .iter()
            .map(|t| {
                let layout = func.repr_of(*t).copy_layout().cloned().unwrap();
                let payload = self.copy_load(&layout, stage[t]);
                (*t, layout, payload)
            })
            .collect();
        for (t, layout, payload) in loaded {
            self.copy_store(&layout, temp_map[&t].into_pointer_value(), &payload);
        }
        pending.clear();
    }
}
