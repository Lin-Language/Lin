use inkwell::values::BasicValue;
use super::super::builder_ext::BuilderExt;
use inkwell::types::BasicType;
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum, FunctionValue, PointerValue};
use inkwell::IntPredicate;
use lin_check::types::Type;
use lin_common::tags::{TAG_BOOL, TAG_FLOAT64};
use super::super::Codegen;

impl<'ctx> Codegen<'ctx> {
    /// Allocate a SCRATCH stack slot in the function's ENTRY block (the standard LLVM idiom; see
    /// `sealed_construct_stack` for the same pattern). Use this for short-lived scratch the value is
    /// COPIED OUT of immediately at its use site (e.g. an `arr_cell` whose bytes `lin_array_push`
    /// copies into the array before the next statement) — emitting the `alloca` at the (loop-body)
    /// use site instead makes the stack GROW one slot per iteration, a stack overflow at high N (the
    /// inline-heap-array-literal-in-a-fused-loop overflow: `xs.flatMap(s => [s, s, s])` spliced into a
    /// 100k iteration loop). An entry-block alloca is allocated ONCE per call and the slot is reused
    /// every iteration — sound here precisely because the cell is dead the instant `lin_array_push`
    /// returns, so the next iteration's overwrite races nothing.
    pub(crate) fn entry_alloca<T: BasicType<'ctx>>(&self, ty: T, name: &str) -> inkwell::values::PointerValue<'ctx> {
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let saved = self.builder.get_insert_block();
        let entry = llvm_fn.get_first_basic_block().expect("function has an entry block");
        match entry.get_first_instruction() {
            Some(first) => self.builder.position_before(&first),
            None => self.builder.position_at_end(entry),
        }
        let cell = self.builder.alloca(ty, name);
        if let Some(bb) = saved {
            self.builder.position_at_end(bb);
        }
        cell
    }

    /// Read element `idx` of a union-typed list into an entry-block `TaggedVal`, which then holds its
    /// own reference to the payload.
    pub(crate) fn array_get_into_stack(&mut self, arr: BasicValueEnum<'ctx>, idx: inkwell::values::IntValue<'ctx>) -> inkwell::values::PointerValue<'ctx> {
        self.read_into_stack("lin_array_get_value", arr, idx)
    }

    /// The tag of element `idx` of a union-typed list, in an entry-block `TaggedVal` with no payload.
    /// A tagged list's slot is read in place; any other list, and an index out of bounds, goes
    /// through the runtime read.
    pub(crate) fn array_get_tag_only(&mut self, arr: BasicValueEnum<'ctx>, idx: inkwell::values::IntValue<'ctx>) -> inkwell::values::PointerValue<'ctx> {
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let out = self.entry_alloca(i64_ty.array_type(2), "tag_tv");
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let look_bb = self.context.append_basic_block(llvm_fn, "tag_look");
        let slot_bb = self.context.append_basic_block(llvm_fn, "tag_slot");
        let call_bb = self.context.append_basic_block(llvm_fn, "tag_call");
        let done_bb = self.context.append_basic_block(llvm_fn, "tag_done");
        let arr_ptr = arr.into_pointer_value();
        let form_p = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(4, false)], "tag_form_p") };
        let form = self.builder.load(i8_ty, form_p, "tag_form").into_int_value();
        let tagged = self.builder.int_compare(IntPredicate::EQ, form, i8_ty.const_int(0xFF, false), "tag_tagged");
        self.builder.conditional_branch(tagged, look_bb, call_bb);
        self.builder.position_at_end(look_bb);
        let len_p = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(8, false)], "tag_len_p") };
        let len = self.builder.load(i64_ty, len_p, "tag_len").into_int_value();
        let inside = self.builder.int_compare(IntPredicate::ULT, idx, len, "tag_inside");
        self.builder.conditional_branch(inside, slot_bb, call_bb);
        self.builder.position_at_end(slot_bb);
        let data_pp = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(24, false)], "tag_data_pp") };
        let data = self.builder.load(ptr_ty, data_pp, "tag_data").into_pointer_value();
        let off = self.builder.int_mul(idx, i64_ty.const_int(16, false), "tag_off");
        let slot = unsafe { self.builder.in_bounds_gep(i8_ty, data, &[off], "tag_slot_p") };
        let in_slot = self.builder.load(i8_ty, slot, "tag_in_slot").into_int_value();
        let from_slot = self.builder.build_int_z_extend(in_slot, i64_ty, "tag_wide").unwrap();
        self.builder.unconditional_branch(done_bb);
        self.builder.position_at_end(call_bb);
        let words_ty = self.context.struct_type(&[i64_ty.into(), i64_ty.into()], false);
        let read = self.get_or_declare_fn("lin_array_borrow_value", words_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
        let words = self.builder.call(read, &[arr.into(), idx.into()], "tag_words").try_as_basic_value().unwrap_basic().into_struct_value();
        let word = self.builder.extract_value(words, 0, "tag_word").into_int_value();
        let payload = self.builder.extract_value(words, 1, "tag_payload");
        // A value built by the read has a reference of its own.
        let drop_fn = self.get_or_declare_fn("lin_tagged_drop_borrowed", self.context.void_type().fn_type(&[i64_ty.into(), i64_ty.into()], false));
        self.builder.call(drop_fn, &[word.into(), payload.into()], "");
        let from_call = self.builder.and(word, i64_ty.const_int(0xFF, false), "tag_only");
        let call_end = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(done_bb);
        self.builder.position_at_end(done_bb);
        let tag = self.builder.phi(i64_ty, "tag_phi");
        tag.add_incoming(&[(&from_slot, slot_bb), (&from_call, call_end)]);
        self.builder.store(out, tag.as_basic_value());
        let payload_p = unsafe { self.builder.gep(i64_ty, out, &[i64_ty.const_int(1, false)], "tag_payload_p") };
        self.builder.store(payload_p, i64_ty.const_zero());
        out
    }

    /// Call `reader(container, idx)`, which returns a `TaggedVal` in registers, into an entry-block slot.
    pub(crate) fn read_into_stack(&mut self, reader: &str, container: BasicValueEnum<'ctx>, idx: inkwell::values::IntValue<'ctx>) -> inkwell::values::PointerValue<'ctx> {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let slot = self.entry_alloca(i64_ty.array_type(2), "elem_tv");
        let words_ty = self.context.struct_type(&[i64_ty.into(), i64_ty.into()], false);
        let reader = match reader {
            "lin_array_get_value" if self.borrow_read => "lin_array_borrow_value",
            "lin_array_at_value" if self.borrow_read => "lin_array_at_borrow",
            "lin_map_raw_value_words" if self.borrow_read => "lin_map_raw_value_borrow",
            "lin_union_get_int_value" if self.borrow_read => "lin_union_get_int_borrow",
            _ => reader,
        };
        let get_value = self.get_or_declare_fn(reader,
            words_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
        let read = |cg: &mut Self| {
            let words = cg.builder.call(get_value, &[container.into(), idx.into()], "elem_words").try_as_basic_value().unwrap_basic().into_struct_value();
            [0, 1].map(|i| cg.builder.extract_value(words, i, "elem_word").into_int_value())
        };
        let words = match reader {
            "lin_array_borrow_value" => self.borrow_tagged_inline(container.into_pointer_value(), idx, false, read),
            "lin_array_at_borrow" => self.borrow_tagged_inline(container.into_pointer_value(), idx, true, read),
            _ => read(self),
        };
        for (at, word) in words.into_iter().enumerate() {
            let to = unsafe { self.builder.gep(i64_ty, slot, &[i64_ty.const_int(at as u64, false)], "elem_word_p") };
            self.builder.store(to, word);
        }
        slot
    }

    /// The words of a borrowed read of element `idx`, taken from the slot where the list is tagged and
    /// the position is in it; `call` reads every other case. `from_end` counts a negative position
    /// from the end.
    fn borrow_tagged_inline(
        &mut self,
        arr: inkwell::values::PointerValue<'ctx>,
        idx: inkwell::values::IntValue<'ctx>,
        from_end: bool,
        call: impl FnOnce(&mut Self) -> [inkwell::values::IntValue<'ctx>; 2],
    ) -> [inkwell::values::IntValue<'ctx>; 2] {
        let (i8_ty, i64_ty) = (self.context.i8_type(), self.context.i64_type());
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let [list_b, slot_b, call_b, done_b] =
            ["borrow_list", "borrow_slot", "borrow_call", "borrow_done"].map(|n| self.context.append_basic_block(llvm_fn, n));
        let is_null = self.builder.build_is_null(arr, "borrow_null").unwrap();
        self.builder.conditional_branch(is_null, call_b, list_b);

        self.builder.position_at_end(list_b);
        let field = |cg: &mut Self, at: u64| unsafe { cg.builder.gep(i8_ty, arr, &[i64_ty.const_int(at, false)], "borrow_field_p") };
        let tag_p = field(self, 4);
        let tag = self.builder.load(i8_ty, tag_p, "borrow_elem_tag").into_int_value();
        // From the end the length is needed first; otherwise each path loads it for itself, as
        // one load shared by both costs a tagged read two more instructions.
        let length = |cg: &mut Self| {
            let len_p = field(cg, 8);
            cg.builder.load(i64_ty, len_p, "borrow_len").into_int_value()
        };
        let pos = if from_end {
            let len = length(self);
            let negative = self.builder.int_compare(IntPredicate::SLT, idx, i64_ty.const_zero(), "borrow_neg");
            let wrapped = self.builder.int_add(idx, len, "borrow_wrap");
            self.builder.select(negative, wrapped, idx, "borrow_at").into_int_value()
        } else {
            idx
        };
        let tagged = self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(0xFF, false), "borrow_tagged");
        let tagged_b = self.context.append_basic_block(llvm_fn, "borrow_tagged_list");
        // A list of one-byte flags: the words are the tag and the byte.
        let other_b = self.context.append_basic_block(llvm_fn, "borrow_other");
        let flags_b = self.context.append_basic_block(llvm_fn, "borrow_flags_list");
        let byte_b = self.context.append_basic_block(llvm_fn, "borrow_byte");
        let form = self.builder.conditional_branch(tagged, tagged_b, other_b);
        self.set_branch_weights(form, 2000, 1);

        self.builder.position_at_end(tagged_b);
        let len = length(self);
        let inside = self.builder.int_compare(IntPredicate::ULT, pos, len, "borrow_inside");
        self.builder.conditional_branch(inside, slot_b, call_b);

        self.builder.position_at_end(other_b);
        // The tag again, as part of its word: one value used twice is loaded into a register, which
        // costs a tagged read an instruction.
        let i32_ty = self.context.i32_type();
        let word = self.builder.load(i32_ty, tag_p, "borrow_tag_word").into_int_value();
        let tag = self.builder.int_truncate(word, i8_ty, "borrow_other_tag");
        let bool_tag = i8_ty.const_int(u64::from(TAG_BOOL), false);
        let flags = self.builder.int_compare(IntPredicate::EQ, tag, bool_tag, "borrow_flags");
        self.builder.conditional_branch(flags, flags_b, call_b);

        self.builder.position_at_end(flags_b);
        let len = length(self);
        let inside = self.builder.int_compare(IntPredicate::ULT, pos, len, "borrow_byte_inside");
        self.builder.conditional_branch(inside, byte_b, call_b);

        self.builder.position_at_end(byte_b);
        let data_p = field(self, 24);
        let data = self.builder.load(ptr_ty, data_p, "borrow_bytes").into_pointer_value();
        let at = unsafe { self.builder.in_bounds_gep(i8_ty, data, &[pos], "borrow_byte_p") };
        let byte = self.builder.load(i8_ty, at, "borrow_byte_v").into_int_value();
        let byte_tag = i64_ty.const_int(u64::from(TAG_BOOL), false);
        let byte_payload = self.builder.int_z_extend(byte, i64_ty, "borrow_byte_w");
        self.builder.unconditional_branch(done_b);

        self.builder.position_at_end(slot_b);
        let data_p = field(self, 24);
        let data = self.builder.load(ptr_ty, data_p, "borrow_data").into_pointer_value();
        let at = self.builder.int_mul(pos, i64_ty.const_int(2, false), "borrow_word_at");
        let tag_word_p = unsafe { self.builder.in_bounds_gep(i64_ty, data, &[at], "borrow_tag_p") };
        let elem_tag = self.builder.load(i8_ty, tag_word_p, "borrow_tag").into_int_value();
        let tag_word = self.builder.int_z_extend(elem_tag, i64_ty, "borrow_tag_w");
        let payload_p = unsafe { self.builder.in_bounds_gep(i64_ty, tag_word_p, &[i64_ty.const_int(1, false)], "borrow_payload_p") };
        let payload = self.builder.load(i64_ty, payload_p, "borrow_payload").into_int_value();
        self.builder.unconditional_branch(done_b);

        self.builder.position_at_end(call_b);
        let called = call(self);
        let call_end = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(done_b);

        self.builder.position_at_end(done_b);
        [(tag_word, called[0], byte_tag), (payload, called[1], byte_payload)].map(|(here, there, flag)| {
            let phi = self.builder.phi(i64_ty, "borrow_word");
            phi.add_incoming(&[(&here, slot_b), (&there, call_end), (&flag, byte_b)]);
            phi.as_basic_value().into_int_value()
        })
    }

    /// Release the payload of a stack-held element. The words are passed by value, so the slot's
    /// address does not escape and LLVM can keep it in registers.
    pub(crate) fn drop_stack_elem(&mut self, slot: inkwell::values::PointerValue<'ctx>) {
        let i64_ty = self.context.i64_type();
        // A join of boxed values holds a null pointer for `Null`.
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let held_bb = self.context.append_basic_block(llvm_fn, "elem_held");
        let done_bb = self.context.append_basic_block(llvm_fn, "elem_done");
        let word = self.builder.ptr_to_int(slot, i64_ty, "elem_p2i");
        let is_null = self.builder.int_compare(inkwell::IntPredicate::EQ, word, i64_ty.const_zero(), "elem_null");
        self.builder.conditional_branch(is_null, done_bb, held_bb);
        self.builder.position_at_end(held_bb);
        let tag = self.builder.load(i64_ty, slot, "elem_tag_w");
        let payload_p = unsafe { self.builder.gep(i64_ty, slot, &[i64_ty.const_int(1, false)], "elem_payload_p") };
        let payload = self.builder.load(i64_ty, payload_p, "elem_payload_w");
        let drop_fn = self.get_or_declare_fn("lin_tagged_drop_value",
            self.context.void_type().fn_type(&[i64_ty.into(), i64_ty.into()], false));
        let tag_byte = self.builder.int_truncate(tag.into_int_value(), self.context.i8_type(), "elem_tag_b");
        let scalar_max = self.context.i8_type().const_int(TAG_FLOAT64 as u64, false);
        let heap = self.builder.int_compare(inkwell::IntPredicate::UGT, tag_byte, scalar_max, "elem_heap");
        let drop_bb = self.context.append_basic_block(llvm_fn, "elem_drop");
        self.builder.conditional_branch(heap, drop_bb, done_bb);
        self.builder.position_at_end(drop_bb);
        self.builder.call(drop_fn, &[tag.into(), payload.into()], "");
        self.builder.unconditional_branch(done_bb);
        self.builder.position_at_end(done_bb);
    }

    /// [`Self::drop_stack_elem`] for a borrowed read, which owns its value only if the read built it.
    pub(crate) fn drop_borrowed_elem(&mut self, slot: inkwell::values::PointerValue<'ctx>) {
        let i64_ty = self.context.i64_type();
        let tag = self.builder.load(i64_ty, slot, "elem_tag_w").into_int_value();
        let mark = self.builder.and(tag, i64_ty.const_int(lin_common::tags::OWNED_WORD, false), "elem_mark");
        let owned = self.builder.int_compare(inkwell::IntPredicate::NE, mark, i64_ty.const_zero(), "elem_owned");
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let drop_bb = self.context.append_basic_block(llvm_fn, "elem_drop");
        let done_bb = self.context.append_basic_block(llvm_fn, "elem_done");
        self.builder.conditional_branch(owned, drop_bb, done_bb);
        self.builder.position_at_end(drop_bb);
        let payload_p = unsafe { self.builder.gep(i64_ty, slot, &[i64_ty.const_int(1, false)], "elem_payload_p") };
        let payload = self.builder.load(i64_ty, payload_p, "elem_payload_w");
        let drop_fn = self.get_or_declare_fn("lin_tagged_drop_value",
            self.context.void_type().fn_type(&[i64_ty.into(), i64_ty.into()], false));
        self.builder.call(drop_fn, &[tag.into(), payload.into()], "");
        self.builder.unconditional_branch(done_bb);
        self.builder.position_at_end(done_bb);
    }

    pub(crate) fn tagged_drop_borrowed_fn(&self) -> inkwell::values::FunctionValue<'ctx> {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        self.get_or_declare_fn("lin_tagged_drop_borrowed_payload", self.context.void_type().fn_type(&[ptr_ty.into()], false))
    }

    pub(crate) fn tagged_drop_payload_fn(&self) -> inkwell::values::FunctionValue<'ctx> {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        self.get_or_declare_fn("lin_tagged_drop_payload", self.context.void_type().fn_type(&[ptr_ty.into()], false))
    }

    /// Inline `len` read of a raw, non-null `LinArray*` (header byte 8), tagged as a header
    /// field so LLVM can hoist it past element stores and unify it with bounds-check loads.
    pub(crate) fn array_len_inline(&mut self, arr: BasicValueEnum<'ctx>) -> inkwell::values::IntValue<'ctx> {
        let i64_ty = self.context.i64_type();
        let len_ptr = unsafe {
            self.builder.gep(self.context.i8_type(), arr.into_pointer_value(), &[i64_ty.const_int(8, false)], "alen_p")
        };
        let len_raw = self.builder.load(i64_ty, len_ptr, "alen");
        self.tbaa_tag_hdr(len_raw);
        len_raw.into_int_value()
    }

    /// Push a scalar into a flat unboxed array.
    ///
    /// INLINED (like `flat_array_get`): `lin_flat_array_push_<sfx>` lives in the separately
    /// compiled `lin-runtime` staticlib, so LLVM cannot inline it across that boundary (no LTO).
    /// Every element of an eager combinator chain over a flat scalar array (e.g. the pipeline
    /// benchmark `range(0,20M).map(...).filter(...).reduce(...)`) paid a full call + prologue. The
    /// common case is the FAST path (`len < cap`): bump-append the element. The COLD grow path
    /// (`len == cap`) still defers to the runtime push so the realloc/layout logic is never
    /// duplicated and the behaviour stays byte-identical.
    ///
    /// LinArray layout (repr(C), in sync with `flat_array_get`/lin-runtime): refcount u32 @ byte 0,
    /// elem_tag u8 @ byte 4, len u64 @ byte 8, cap u64 @ byte 16, data ptr @ byte 24.
    pub(crate) fn flat_array_push(&mut self, arr: BasicValueEnum<'ctx>, val: BasicValueEnum<'ctx>, elem_ty: &Type) {
        if matches!(elem_ty, Type::Bool) {
            return self.bool_array_push(arr, val.into_int_value());
        }
        let suffix = Self::flat_suffix(elem_ty);
        let push_name = format!("lin_flat_array_push_{}", suffix);
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let llvm_elem_ty = self.llvm_type(elem_ty);
        let push_fn = self.get_or_declare_fn(&push_name,
            self.context.void_type().fn_type(&[ptr_ty.into(), llvm_elem_ty.into()], false));
        let arr_ptr = arr.into_pointer_value();

        // len = *(u64*)(arr + 8); cap = *(u64*)(arr + 16)
        // TBAA: header-field loads.
        let len_ptr = unsafe {
            self.builder.gep(self.context.i8_type(), arr_ptr, &[i64_ty.const_int(8, false)], "fpush_len_p")
        };
        let len_raw = self.builder.load(i64_ty, len_ptr, "fpush_len");
        self.tbaa_tag_hdr(len_raw);
        let len = len_raw.into_int_value();
        let cap_ptr = unsafe {
            self.builder.gep(self.context.i8_type(), arr_ptr, &[i64_ty.const_int(16, false)], "fpush_cap_p")
        };
        let cap_raw = self.builder.load(i64_ty, cap_ptr, "fpush_cap");
        self.tbaa_tag_hdr(cap_raw);
        let cap = cap_raw.into_int_value();
        let full = self.builder.int_compare(IntPredicate::EQ, len, cap, "fpush_full");

        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let grow_b = self.context.append_basic_block(llvm_fn, "fpush_grow");
        let fast_b = self.context.append_basic_block(llvm_fn, "fpush_fast");
        let cont_b = self.context.append_basic_block(llvm_fn, "fpush_cont");
        self.builder.conditional_branch(full, grow_b, fast_b);

        // Cold grow path: the runtime push reallocates, stores, and bumps len — byte-identical.
        self.builder.position_at_end(grow_b);
        self.call_cold(push_fn, &[arr_ptr.into(), val.into()]);
        self.builder.unconditional_branch(cont_b);

        // Fast path: data = *(ptr*)(arr + 24); data[len] = val; len = len + 1
        // TBAA: data-ptr load is header; element store and new-len store get their own tags.
        self.builder.position_at_end(fast_b);
        let data_ptr_ptr = unsafe {
            self.builder.gep(self.context.i8_type(), arr_ptr, &[i64_ty.const_int(24, false)], "fpush_data_pp")
        };
        let data_raw = self.builder.load(ptr_ty, data_ptr_ptr, "fpush_data");
        self.tbaa_tag_hdr(data_raw);
        let data_ptr = data_raw.into_pointer_value();
        let elem_ptr = unsafe {
            self.builder.in_bounds_gep(llvm_elem_ty, data_ptr, &[len], "fpush_elem_p")
        };
        let elem_store = self.builder.store(elem_ptr, val);
        self.tbaa_tag_elem_instr(elem_store, elem_ty);
        let new_len = self.builder.int_add(len, i64_ty.const_int(1, false), "fpush_newlen");
        let len_store = self.builder.store(len_ptr, new_len);
        self.tbaa_tag_hdr_instr(len_store);
        self.builder.unconditional_branch(cont_b);

        self.builder.position_at_end(cont_b);
    }

    /// Store `data[index] = val` in a flat array: no capacity check, no length update.
    pub(crate) fn flat_array_write(&mut self, arr: BasicValueEnum<'ctx>, index: inkwell::values::IntValue<'ctx>, val: BasicValueEnum<'ctx>, elem_ty: &Type) {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let llvm_elem_ty = self.llvm_type(elem_ty);
        let data_ptr_ptr = unsafe {
            self.builder.gep(self.context.i8_type(), arr.into_pointer_value(), &[i64_ty.const_int(24, false)], "fwrite_data_pp")
        };
        let data_raw = self.builder.load(ptr_ty, data_ptr_ptr, "fwrite_data");
        self.tbaa_tag_hdr(data_raw);
        let elem_ptr = unsafe {
            self.builder.in_bounds_gep(llvm_elem_ty, data_raw.into_pointer_value(), &[index], "fwrite_elem_p")
        };
        let elem_store = self.builder.store(elem_ptr, val);
        self.tbaa_tag_elem_instr(elem_store, elem_ty);
    }

    pub(crate) fn flat_array_is_packed(&mut self, arr: BasicValueEnum<'ctx>, elem_ty: &Type) -> inkwell::values::IntValue<'ctx> {
        let i8_ty = self.context.i8_type();
        let tag_p = unsafe {
            self.builder.gep(i8_ty, arr.into_pointer_value(), &[self.context.i64_type().const_int(4, false)], "elem_tag_p")
        };
        let tag = self.builder.load(i8_ty, tag_p, "elem_tag").into_int_value();
        let want = i8_ty.const_int(self.flat_elem_tag(elem_ty) as u64, false);
        self.builder.int_compare(inkwell::IntPredicate::EQ, tag, want, "is_packed")
    }

    /// Whether the list's elements are packed records: pointer-backed (0xFD) or inline (0xFE).
    pub(crate) fn array_is_records(&mut self, arr: BasicValueEnum<'ctx>) -> inkwell::values::IntValue<'ctx> {
        let i8_ty = self.context.i8_type();
        let tag_p = unsafe {
            self.builder.gep(i8_ty, arr.into_pointer_value(), &[self.context.i64_type().const_int(4, false)], "rec_tag_p")
        };
        let tag = self.builder.load(i8_ty, tag_p, "rec_tag").into_int_value();
        let pointers = self.builder.int_compare(inkwell::IntPredicate::EQ, tag, i8_ty.const_int(0xFD, false), "rec_ptrs");
        let inline = self.builder.int_compare(inkwell::IntPredicate::EQ, tag, i8_ty.const_int(0xFE, false), "rec_inline");
        self.builder.or(pointers, inline, "is_records")
    }

    pub(crate) fn array_holds_record_pointers(&mut self, arr: BasicValueEnum<'ctx>) -> inkwell::values::IntValue<'ctx> {
        let i8_ty = self.context.i8_type();
        let tag_p = unsafe {
            self.builder.gep(i8_ty, arr.into_pointer_value(), &[self.context.i64_type().const_int(4, false)], "rec_tag_p")
        };
        let tag = self.builder.load(i8_ty, tag_p, "rec_tag").into_int_value();
        self.builder.int_compare(inkwell::IntPredicate::EQ, tag, i8_ty.const_int(0xFD, false), "rec_ptrs")
    }

    /// Record `idx` of a pointer-backed list, borrowed: no reference is taken.
    pub(crate) fn record_pointer_elem(&mut self, arr: BasicValueEnum<'ctx>, idx: inkwell::values::IntValue<'ctx>, proven_inbounds: bool) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let i8_ty = self.context.i8_type();
        let arr_ptr = arr.into_pointer_value();
        let idx = if idx.get_type().get_bit_width() == 64 { idx } else { self.builder.int_s_extend(idx, i64_ty, "rec_idx64") };
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let data_pp = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(24, false)], "rec_data_pp") };
        let data = self.builder.load(ptr_ty, data_pp, "rec_data");
        self.tbaa_tag_hdr(data);
        if !proven_inbounds {
            let len_p = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(8, false)], "rec_len_p") };
            let len = self.builder.load(i64_ty, len_p, "rec_len");
            self.tbaa_tag_hdr(len);
            let outside = self.builder.int_compare(IntPredicate::UGE, idx, len.into_int_value(), "rec_oob");
            let ok_b = self.context.append_basic_block(llvm_fn, "rec_ok");
            let oob_b = self.context.append_basic_block(llvm_fn, "rec_oob");
            self.builder.conditional_branch(outside, oob_b, ok_b);
            self.builder.position_at_end(oob_b);
            let fault = self.get_or_declare_fn("lin_sealed_ptr_array_get_ptr", ptr_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
            self.builder.call(fault, &[arr_ptr.into(), idx.into()], "rec_oobcall");
            self.builder.unreachable();
            self.builder.position_at_end(ok_b);
        }
        let slot = unsafe { self.builder.gep(ptr_ty, data.into_pointer_value(), &[idx], "rec_slot") };
        self.builder.load(ptr_ty, slot, "rec_elem")
    }

    pub(crate) fn flat_array_set_len(&mut self, arr: BasicValueEnum<'ctx>, len: inkwell::values::IntValue<'ctx>) {
        let i64_ty = self.context.i64_type();
        let len_ptr = unsafe {
            self.builder.gep(self.context.i8_type(), arr.into_pointer_value(), &[i64_ty.const_int(8, false)], "fsetlen_p")
        };
        let len_store = self.builder.store(len_ptr, len);
        self.tbaa_tag_hdr_instr(len_store);
    }

    /// Inline `lin_sealed_ptr_array_push_owned` for a pointer-backed (0xFD) record array: when the
    /// element is non-null, the array is not immortal (an immortal array seals the stored shell,
    /// which only the runtime does) and `len < cap`, store the pointer and bump `len`. Every other
    /// case, including growth, calls the runtime push unchanged.
    ///
    /// LinArray layout (repr(C)): refcount u32 @ 0, len u64 @ 8, cap u64 @ 16, data ptr @ 24.
    pub(crate) fn sealed_ptr_array_push_owned_inline(&mut self, arr: BasicValueEnum<'ctx>, elem: BasicValueEnum<'ctx>) {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let i32_ty = self.context.i32_type();
        let i8_ty = self.context.i8_type();
        let push_fn = self.get_or_declare_fn(
            "lin_sealed_ptr_array_push_owned",
            self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false),
        );
        let arr_ptr = arr.into_pointer_value();
        let elem_ptr = elem.into_pointer_value();

        let rc_raw = self.builder.load(i32_ty, arr_ptr, "spush_rc");
        self.tbaa_tag_hdr(rc_raw);
        let immortal = self.builder.int_compare(IntPredicate::SLT, rc_raw.into_int_value(), i32_ty.const_zero(), "spush_immortal");
        let len_ptr = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(8, false)], "spush_len_p") };
        let len_raw = self.builder.load(i64_ty, len_ptr, "spush_len");
        self.tbaa_tag_hdr(len_raw);
        let len = len_raw.into_int_value();
        let cap_ptr = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(16, false)], "spush_cap_p") };
        let cap_raw = self.builder.load(i64_ty, cap_ptr, "spush_cap");
        self.tbaa_tag_hdr(cap_raw);
        let full = self.builder.int_compare(IntPredicate::EQ, len, cap_raw.into_int_value(), "spush_full");
        let null = self.builder.int_compare(IntPredicate::EQ, self.builder.ptr_to_int(elem_ptr, i64_ty, "spush_elem_i"), i64_ty.const_zero(), "spush_null");
        let slow = self.builder.or(self.builder.or(immortal, full, "spush_slow0"), null, "spush_slow");

        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let slow_b = self.context.append_basic_block(llvm_fn, "spush_slow");
        let fast_b = self.context.append_basic_block(llvm_fn, "spush_fast");
        let cont_b = self.context.append_basic_block(llvm_fn, "spush_cont");
        self.builder.conditional_branch(slow, slow_b, fast_b);

        self.builder.position_at_end(slow_b);
        self.call_cold(push_fn, &[arr_ptr.into(), elem_ptr.into()]);
        self.builder.unconditional_branch(cont_b);

        self.builder.position_at_end(fast_b);
        let data_pp = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(24, false)], "spush_data_pp") };
        let data_raw = self.builder.load(ptr_ty, data_pp, "spush_data");
        self.tbaa_tag_hdr(data_raw);
        let slot = unsafe { self.builder.in_bounds_gep(ptr_ty, data_raw.into_pointer_value(), &[len], "spush_slot") };
        self.builder.store(slot, elem_ptr);
        let new_len = self.builder.int_add(len, i64_ty.const_int(1, false), "spush_newlen");
        let len_store = self.builder.store(len_ptr, new_len);
        self.tbaa_tag_hdr_instr(len_store);
        self.builder.unconditional_branch(cont_b);

        self.builder.position_at_end(cont_b);
    }

    /// Inline `lin_array_push_sumnode_owned` for a tagged (0xFF) array of a static sum type: when the
    /// array is a plain (non-immortal) tagged array with room, store `{TAG_SUMNODE, node}` and bump
    /// `len`, moving the caller's reference into the slot. The tag is written as a full 8-byte word so
    /// the padding is defined. Everything else (growth, other element tags, immortal arrays) calls the
    /// runtime push, which has the same ownership contract.
    pub(crate) fn sum_array_push_owned_inline(&mut self, arr: BasicValueEnum<'ctx>, node: inkwell::values::PointerValue<'ctx>) {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let i32_ty = self.context.i32_type();
        let i8_ty = self.context.i8_type();
        let push_fn = self.get_or_declare_fn(
            "lin_array_push_sumnode_owned",
            self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false),
        );
        let arr_ptr = arr.into_pointer_value();

        let rc_raw = self.builder.load(i32_ty, arr_ptr, "sapush_rc");
        self.tbaa_tag_hdr(rc_raw);
        let immortal = self.builder.int_compare(IntPredicate::SLT, rc_raw.into_int_value(), i32_ty.const_zero(), "sapush_immortal");
        let tag_ptr = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(4, false)], "sapush_tag_p") };
        let tag_raw = self.builder.load(i8_ty, tag_ptr, "sapush_tag");
        self.tbaa_tag_hdr(tag_raw);
        let not_tagged = self.builder.int_compare(IntPredicate::NE, tag_raw.into_int_value(), i8_ty.const_int(0xFF, false), "sapush_nottagged");
        let len_ptr = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(8, false)], "sapush_len_p") };
        let len_raw = self.builder.load(i64_ty, len_ptr, "sapush_len");
        self.tbaa_tag_hdr(len_raw);
        let len = len_raw.into_int_value();
        let cap_ptr = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(16, false)], "sapush_cap_p") };
        let cap_raw = self.builder.load(i64_ty, cap_ptr, "sapush_cap");
        self.tbaa_tag_hdr(cap_raw);
        let full = self.builder.int_compare(IntPredicate::EQ, len, cap_raw.into_int_value(), "sapush_full");
        let slow = self.builder.or(self.builder.or(immortal, not_tagged, "sapush_slow0"), full, "sapush_slow");

        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let slow_b = self.context.append_basic_block(llvm_fn, "sapush_slow");
        let fast_b = self.context.append_basic_block(llvm_fn, "sapush_fast");
        let cont_b = self.context.append_basic_block(llvm_fn, "sapush_cont");
        self.builder.conditional_branch(slow, slow_b, fast_b);

        self.builder.position_at_end(slow_b);
        self.builder.call(push_fn, &[arr_ptr.into(), node.into()], "");
        self.builder.unconditional_branch(cont_b);

        self.builder.position_at_end(fast_b);
        let data_pp = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(24, false)], "sapush_data_pp") };
        let data_raw = self.builder.load(ptr_ty, data_pp, "sapush_data");
        self.tbaa_tag_hdr(data_raw);
        let slot = unsafe { self.builder.in_bounds_gep(i8_ty, data_raw.into_pointer_value(), &[self.builder.int_mul(len, i64_ty.const_int(16, false), "sapush_off")], "sapush_slot") };
        self.builder.store(slot, i64_ty.const_int(lin_common::tags::TAG_SUMNODE as u64, false));
        let payload_p = unsafe { self.builder.gep(i8_ty, slot, &[i64_ty.const_int(8, false)], "sapush_payload_p") };
        self.builder.store(payload_p, node);
        let new_len = self.builder.int_add(len, i64_ty.const_int(1, false), "sapush_newlen");
        let len_store = self.builder.store(len_ptr, new_len);
        self.tbaa_tag_hdr_instr(len_store);
        self.builder.unconditional_branch(cont_b);

        self.builder.position_at_end(cont_b);
    }

    /// The slot of element `idx` (an `i64`) in a tagged (0xFF) array: `lin_array_get` inlined, which
    /// is still called to fault on an index out of bounds. The result is borrowed from the array.
    pub(crate) fn tagged_array_slot(&mut self, arr: BasicValueEnum<'ctx>, idx: inkwell::values::IntValue<'ctx>) -> BasicValueEnum<'ctx> {
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let arr_ptr = arr.into_pointer_value();
        let len_p = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(8, false)], "slot_len_p") };
        let len = self.builder.load(i64_ty, len_p, "slot_len");
        self.tbaa_tag_hdr(len);
        // One unsigned compare also rejects a negative index.
        let oob = self.builder.int_compare(IntPredicate::UGE, idx, len.into_int_value(), "slot_oob");
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let ok_b = self.context.append_basic_block(llvm_fn, "slot_ok");
        let oob_b = self.context.append_basic_block(llvm_fn, "slot_oob");
        self.builder.conditional_branch(oob, oob_b, ok_b);
        self.builder.position_at_end(oob_b);
        self.builder.call(self.rt.array_get, &[arr.into(), idx.into()], "slot_fault");
        self.builder.unreachable();
        self.builder.position_at_end(ok_b);
        let data_pp = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(24, false)], "slot_data_pp") };
        let data = self.builder.load(ptr_ty, data_pp, "slot_data");
        self.tbaa_tag_hdr(data);
        // A list with a slot to read has a buffer, so the slot is never the null that stands for a
        // `Null` box; knowing it, LLVM can move the read of the slot out of a loop.
        if let Some(load) = data.as_instruction_value() {
            let _ = load.set_metadata(self.context.metadata_node(&[]), self.context.get_kind_id("nonnull"));
        }
        let off = self.builder.int_mul(idx, i64_ty.const_int(16, false), "slot_off");
        unsafe { self.builder.in_bounds_gep(i8_ty, data.into_pointer_value(), &[off], "slot") }.into()
    }

    /// `arr[idx]` of a `Boolean[]` or of a tuple's `Boolean` position. The list holds one byte a flag
    /// where typed code made it and tagged slots where it started as parsed or `AnyVal` data, so the
    /// element tag is tested.
    pub(crate) fn bool_array_get(&mut self, arr: BasicValueEnum<'ctx>, idx: inkwell::values::IntValue<'ctx>, proven_inbounds: bool) -> BasicValueEnum<'ctx> {
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let arr_ptr = arr.into_pointer_value();
        let idx = if idx.get_type().get_bit_width() == 64 { idx } else { self.builder.int_s_extend(idx, i64_ty, "bget_idx") };
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let field = |cg: &mut Self, at: u64| unsafe { cg.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(at, false)], "bget_p") };
        // The header is read ahead of the bounds check, so that LICM can hoist it out of a loop.
        let data_p = field(self, 24);
        let data = self.builder.load(ptr_ty, data_p, "bget_data");
        self.tbaa_tag_hdr(data);
        let data = data.into_pointer_value();
        let tag_p = field(self, 4);
        let tag = self.builder.load(i8_ty, tag_p, "bget_tag");
        self.tbaa_tag_hdr(tag);
        if !proven_inbounds {
            let len_p = field(self, 8);
            let len = self.builder.load(i64_ty, len_p, "bget_len");
            self.tbaa_tag_hdr(len);
            // One unsigned compare also rejects a negative index.
            let at = self.unsigned_index(idx);
            let bound = self.index_bound(idx, len.into_int_value());
            let oob = self.builder.int_compare(IntPredicate::UGE, at, bound, "bget_oob");
            let ok_b = self.context.append_basic_block(llvm_fn, "bget_ok");
            let oob_b = self.context.append_basic_block(llvm_fn, "bget_fault");
            self.builder.conditional_branch(oob, oob_b, ok_b);
            self.builder.position_at_end(oob_b);
            self.builder.call(self.rt.array_get, &[arr.into(), idx.into()], "bget_fault_call");
            self.builder.unreachable();
            self.builder.position_at_end(ok_b);
        }
        // Two loads and a branch on the form, not a computed address: the form is the same all
        // through a loop, so the branch can be taken out of it and the byte path vectorised.
        let tagged = self.builder.int_compare(IntPredicate::EQ, tag.into_int_value(), i8_ty.const_int(0xFF, false), "bget_tagged");
        let byte_b = self.context.append_basic_block(llvm_fn, "bget_byte");
        let slot_b = self.context.append_basic_block(llvm_fn, "bget_slot");
        let done_b = self.context.append_basic_block(llvm_fn, "bget_done");
        let br = self.builder.conditional_branch(tagged, slot_b, byte_b);
        self.set_branch_weights(br, 1, 2000);

        self.builder.position_at_end(byte_b);
        let at = unsafe { self.builder.in_bounds_gep(i8_ty, data, &[idx], "bget_byte_p") };
        let byte = self.builder.load(i8_ty, at, "bget_flag");
        self.tbaa_tag_elem(byte, &Type::Bool);
        self.builder.unconditional_branch(done_b);

        self.builder.position_at_end(slot_b);
        let off = self.builder.int_mul(idx, i64_ty.const_int(16, false), "bget_off");
        let off = self.builder.int_add(off, i64_ty.const_int(8, false), "bget_payload_off");
        let at = unsafe { self.builder.in_bounds_gep(i8_ty, data, &[off], "bget_slot_p") };
        let payload = self.builder.load(i8_ty, at, "bget_payload");
        self.tbaa_tag_slot(payload);
        self.builder.unconditional_branch(done_b);

        self.builder.position_at_end(done_b);
        let phi = self.builder.phi(i8_ty, "bget_value");
        phi.add_incoming(&[(&byte, byte_b), (&payload, slot_b)]);
        let value = phi.as_basic_value().into_int_value();
        self.builder.int_compare(IntPredicate::NE, value, i8_ty.const_zero(), "bget").into()
    }

    /// `push(arr, flag)` on a `Boolean[]` of either form.
    pub(crate) fn bool_array_push(&mut self, arr: BasicValueEnum<'ctx>, value: inkwell::values::IntValue<'ctx>) {
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let arr_ptr = arr.into_pointer_value();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let [byte_b, store_b, grow_b, tagged_b, done_b] =
            ["bpush_byte", "bpush_store", "bpush_grow", "bpush_tagged", "bpush_done"].map(|n| self.context.append_basic_block(llvm_fn, n));
        let field = |cg: &mut Self, at: u64| unsafe { cg.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(at, false)], "bpush_p") };
        let byte = self.builder.int_z_extend(value, i8_ty, "bpush_flag");

        // The element tag and the three flag bytes after it, as one word: bytes and nothing else set.
        let word_p = field(self, 4);
        let word = self.builder.load(i32_ty, word_p, "bpush_word").into_int_value();
        let bytes = self.builder.int_compare(IntPredicate::EQ, word, i32_ty.const_int(u64::from(TAG_BOOL), false), "bpush_bytes");
        self.builder.conditional_branch(bytes, byte_b, tagged_b);

        self.builder.position_at_end(byte_b);
        let rc = self.builder.load(i32_ty, arr_ptr, "bpush_rc").into_int_value();
        let counted = self.builder.int_compare(IntPredicate::SGE, rc, i32_ty.const_zero(), "bpush_counted");
        let len_p = field(self, 8);
        let len = self.builder.load(i64_ty, len_p, "bpush_len");
        self.tbaa_tag_hdr(len);
        let len = len.into_int_value();
        let cap_p = field(self, 16);
        let cap = self.builder.load(i64_ty, cap_p, "bpush_cap");
        self.tbaa_tag_hdr(cap);
        let room = self.builder.int_compare(IntPredicate::ULT, len, cap.into_int_value(), "bpush_room");
        let fast = self.builder.and(counted, room, "bpush_fast");
        self.builder.conditional_branch(fast, store_b, grow_b);

        self.builder.position_at_end(store_b);
        let data_p = field(self, 24);
        let data = self.builder.load(ptr_ty, data_p, "bpush_data");
        self.tbaa_tag_hdr(data);
        let at = unsafe { self.builder.in_bounds_gep(i8_ty, data.into_pointer_value(), &[len], "bpush_at") };
        let store = self.builder.store(at, byte);
        self.tbaa_tag_elem_instr(store, &Type::Bool);
        let more = self.builder.int_add(len, i64_ty.const_int(1, false), "bpush_more");
        let store = self.builder.store(len_p, more);
        self.tbaa_tag_hdr_instr(store);
        self.builder.unconditional_branch(done_b);

        self.builder.position_at_end(grow_b);
        let push = self.get_or_declare_fn("lin_flat_array_push_bool",
            self.context.void_type().fn_type(&[ptr_ty.into(), i8_ty.into()], false));
        self.call_cold(push, &[arr_ptr.into(), byte.into()]);
        self.builder.unconditional_branch(done_b);

        self.builder.position_at_end(tagged_b);
        let tag = i8_ty.const_int(u64::from(TAG_BOOL), false);
        let payload = self.builder.int_z_extend(value, i64_ty, "bpush_payload");
        self.push_scalar_slot(arr_ptr, tag, payload, |cg| {
            let cell = cg.entry_alloca(cg.context.i64_type(), "arr_cell");
            cg.builder.store(cell, payload);
            cg.call_cold(cg.rt.array_push, &[arr.into(), cell.into(), tag.into()]);
        });
        self.builder.unconditional_branch(done_b);
        self.builder.position_at_end(done_b);
    }

    /// `unbox_tagged_val_to_type` for a slot from `tagged_array_slot`. Where the value is the payload
    /// pointer itself it is loaded here, tagged as a slot read, so that writes to flat elements
    /// don't stop LLVM holding it across a loop.
    ///
    /// The tag is sound because no flat-element store lands in a slot buffer: they are emitted only
    /// for a list whose static type makes its storage flat, and by the generic push after testing
    /// `elem_tag` at run time. Writes to slots carry no tag, so they alias these reads.
    pub(crate) fn unbox_slot_to_type(&mut self, slot: BasicValueEnum<'ctx>, ty: &Type) -> BasicValueEnum<'ctx> {
        if !matches!(ty, Type::Array(_) | Type::FixedArray(_) | Type::Map { .. } | Type::Str | Type::StrLit(_)) {
            return self.unbox_tagged_val_to_type(slot, ty);
        }
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let payload_at = self.context.i64_type().const_int(8, false);
        let payload_p = unsafe {
            self.builder.in_bounds_gep(self.context.i8_type(), slot.into_pointer_value(), &[payload_at], "slot_payload_p")
        };
        let payload = self.builder.load(ptr_ty, payload_p, "slot_payload");
        self.tbaa_tag_slot(payload);
        payload
    }

    /// Load a scalar element from a flat unboxed array.
    ///
    /// This is INLINED rather than a `call lin_flat_array_get_<suffix>`: the runtime accessor
    /// lives in the separately-compiled `lin-runtime` staticlib, so LLVM can't inline it (no LTO
    /// across that boundary), and every read paid a full call + prologue + bounds-check. In a tight
    /// scalar loop (e.g. Dijkstra's linear-scan min over `pqDist[j]`, ~21M reads) that call
    /// dominated. Emitting the load inline lets LLVM keep the array pointer in a register, hoist
    /// the length, and fold the bounds check — matching what Rust/Go compile `a[i]` to.
    ///
    /// Positive-only (spec §7.1): a negative index is an out-of-bounds fault, as in
    /// `lin_flat_array_get_<sfx>` (lin-runtime/src/array.rs). The cold OOB path calls
    /// `lin_flat_array_oob_at`, so the fault message is identical. LinArray layout (repr(C)):
    /// len @ byte 8 (u64), data ptr @ byte 24.
    ///
    /// `proven_inbounds`: when true the bounds-elide pass has proved `0 <= idx < len`
    /// for this specific site.  The OOB dispatch block is omitted entirely — only the
    /// unchecked GEP + load is emitted (identical to what the fast-path would have
    /// executed anyway).  SAFETY: must only be set when the IR-level analysis has
    /// proved both `idx >= 0` AND `idx < len`; a wrong `true` is silent OOB memory
    /// corruption.  The pass never sets it unless certain; callers that don't have IR
    /// proof must pass `false`.
    pub(crate) fn flat_array_get(&mut self, arr: BasicValueEnum<'ctx>, idx: inkwell::values::IntValue<'ctx>, elem_ty: &Type, proven_inbounds: bool) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let llvm_elem_ty = self.llvm_type(elem_ty);
        let arr_ptr = arr.into_pointer_value();
        // Index arrives as i64 (sign-extended at the call site).
        let idx = if idx.get_type().get_bit_width() == 64 {
            idx
        } else {
            self.builder.int_s_extend(idx, i64_ty, "flat_idx64")
        };

        // Unchecked fast path: IR analysis proved 0 <= idx < len.
        // Skip the length load, the negative-wrap select, and the OOB branch entirely.
        // The data pointer is at byte 24 of the LinArray header.
        if proven_inbounds {
            let data_ptr_ptr = unsafe {
                self.builder.gep(self.context.i8_type(), arr_ptr, &[i64_ty.const_int(24, false)], "flat_data_pp")
            };
            let data_raw = self.builder.load(ptr_ty, data_ptr_ptr, "flat_data");
            self.tbaa_tag_hdr(data_raw); // TBAA: header field — doesn't alias element stores → LICM-hoistable
            self.mark_header_load(data_raw);
            let data_ptr = data_raw.into_pointer_value();
            let uidx = self.unsigned_index(idx);
            let elem_ptr = unsafe {
                self.builder.in_bounds_gep(llvm_elem_ty, data_ptr, &[uidx], "flat_elem_p")
            };
            let elem = self.builder.load(llvm_elem_ty, elem_ptr, "flat_get");
            self.tbaa_tag_elem(elem, elem_ty);
            return elem;
        }

        // The data pointer is loaded ahead of the bounds check, in the block every iteration of a loop
        // runs, so LICM can hoist it (a load behind the check is not guaranteed to execute and stays in
        // the loop, and the vectoriser then sees a new base address every time); the cold call taking the
        // data pointer keeps it there. The header is always a live array, so the early load cannot fault.
        // Only a store that may alias a header field (a push, a call) keeps it in the loop.
        let data_ptr_ptr = unsafe {
            self.builder.gep(self.context.i8_type(), arr_ptr, &[i64_ty.const_int(24, false)], "flat_data_pp")
        };
        let data_raw = self.builder.load(ptr_ty, data_ptr_ptr, "flat_data");
        self.tbaa_tag_hdr(data_raw);
        self.mark_header_load(data_raw);
        let data_ptr = data_raw.into_pointer_value();

        // len = *(u64*)(arr + 8)
        // TBAA: mark as header-field load so LLVM's LICM can hoist it past element stores.
        let len_ptr = unsafe {
            self.builder.gep(self.context.i8_type(), arr_ptr, &[i64_ty.const_int(8, false)], "flat_len_p")
        };
        let len_raw = self.builder.load(i64_ty, len_ptr, "flat_len");
        self.tbaa_tag_hdr(len_raw);
        self.mark_header_load(len_raw);
        let len = len_raw.into_int_value();

        // Positive-only (spec §7.1): one unsigned compare catches both `idx >= len` and a negative `idx`
        // (a huge u64), and is the canonical `0 <= idx < len` shape LLVM's IRCE recognises. An `Int32`
        // index is compared zero-extended against the length clamped to 2^31.
        let actual = self.unsigned_index(idx);
        let bound = self.index_bound(idx, len);
        let oob = self.builder.int_compare(IntPredicate::UGE, actual, bound, "flat_oob");

        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let ok_b = self.context.append_basic_block(llvm_fn, "flat_get_ok");
        let oob_b = self.context.append_basic_block(llvm_fn, "flat_get_oob");
        self.builder.conditional_branch(oob, oob_b, ok_b);

        // Cold OOB path: `lin_flat_array_oob_at` is unconditionally a fault and never returns.
        self.builder.position_at_end(oob_b);
        let void_ty = self.context.void_type();
        let oob_fn = self.get_or_declare_fn("lin_flat_array_oob_at",
            void_ty.fn_type(&[ptr_ty.into(), i64_ty.into(), ptr_ty.into(), ptr_ty.into()], false));
        self.add_fn_attrs(oob_fn, &["noreturn"]);
        let loc = self.fault_loc_arg();
        self.builder.call(oob_fn, &[arr_ptr.into(), idx.into(), loc.into(), data_ptr.into()], "flat_oob_call");
        self.builder.unreachable();

        // Fast path: data = *(ptr*)(arr + 24); return data[actual]
        // TBAA: both the data-ptr load (header field) and the element load get their own tags.
        self.builder.position_at_end(ok_b);
        let elem_ptr = unsafe {
            self.builder.in_bounds_gep(llvm_elem_ty, data_ptr, &[actual], "flat_elem_p")
        };
        let elem = self.builder.load(llvm_elem_ty, elem_ptr, "flat_get");
        self.tbaa_tag_elem(elem, elem_ty);
        elem
    }

    /// Keep a load which nothing uses yet where it is.
    fn assume_noundef(&mut self, value: BasicValueEnum<'ctx>) {
        let assume = inkwell::intrinsics::Intrinsic::find("llvm.assume")
            .and_then(|i| i.get_declaration(&self.module, &[]))
            .expect("llvm.assume");
        let noundef = inkwell::values::OperandBundle::create("noundef", &[value.into()]);
        let holds = self.context.bool_type().const_int(1, false);
        self.builder.build_direct_call_with_operand_bundles(assume, &[holds.into()], &[noundef], "").unwrap();
    }

    /// Read the header of an array a later instruction of this block indexes, ahead of the bounds checks
    /// between here and there. Its own loads are behind them, so LICM cannot hoist those out of a loop, and
    /// a loop over `dst[i] = src[i]` is not vectorised. The early read makes them redundant.
    pub(crate) fn read_array_header_early(&mut self, arr: inkwell::values::PointerValue<'ctx>) {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i64_ty = self.context.i64_type();
        for offset in [24, 8] {
            let field = unsafe {
                self.builder.gep(self.context.i8_type(), arr, &[i64_ty.const_int(offset, false)], "early_hdr_p")
            };
            let value = if offset == 24 {
                self.builder.load(ptr_ty, field, "early_data")
            } else {
                self.builder.load(i64_ty, field, "early_len")
            };
            self.tbaa_tag_hdr(value);
            self.mark_header_load(value);
            self.assume_noundef(value);
        }
    }

    /// The index to use on the in-bounds path of a positive-only access. An index that was sign-extended
    /// from `Int32` is rebuilt as a zero-extension of the same 32 bits: a negative value then becomes a
    /// huge unsigned number and fails the unsigned bounds compare like any other out-of-range index,
    /// and the zext is free on x86-64 (a 32-bit move already clears the upper half). The caller keeps the
    /// original signed `idx` for the cold fault path so the message still reports the negative value.
    pub(crate) fn unsigned_index(&mut self, idx: inkwell::values::IntValue<'ctx>) -> inkwell::values::IntValue<'ctx> {
        use inkwell::values::InstructionOpcode;
        if let Some(inst) = idx.as_instruction() {
            if inst.get_opcode() == InstructionOpcode::SExt {
                if let Some(inkwell::values::BasicValueEnum::IntValue(src)) =
                    inst.get_operand(0).and_then(|o| o.value())
                {
                    if src.get_type().get_bit_width() == 32 {
                        return self.builder.int_z_extend(src, idx.get_type(), "idx_zx");
                    }
                }
            }
        }
        idx
    }

    /// The length to compare an `unsigned_index` against. A zero-extended negative `Int32` is at least
    /// 2^31, which a longer array would accept as an in-bounds element, so the bound is clamped to 2^31
    /// for such an index (an `Int32` index cannot reach past it anyway). The clamp depends only on the
    /// array length, so it is loop-invariant and hoists with the length load; the compare stays one
    /// unsigned compare.
    pub(crate) fn index_bound(&mut self, idx: inkwell::values::IntValue<'ctx>, len: inkwell::values::IntValue<'ctx>) -> inkwell::values::IntValue<'ctx> {
        use inkwell::values::InstructionOpcode;
        let from_i32 = idx.as_instruction().is_some_and(|inst| {
            inst.get_opcode() == InstructionOpcode::SExt
                && matches!(inst.get_operand(0).and_then(|o| o.value()),
                    Some(inkwell::values::BasicValueEnum::IntValue(src)) if src.get_type().get_bit_width() == 32)
        });
        if !from_i32 {
            return len;
        }
        let cap = len.get_type().const_int(1 << 31, false);
        let small = self.builder.int_compare(IntPredicate::ULT, len, cap, "idx_bound_small");
        self.builder.select(small, len, cap, "idx_bound").into_int_value()
    }

    /// Push a dynamically-typed value (TypeVar or Union) into a tagged LinArray*.
    /// Ensures the value is a TaggedVal* before calling lin_array_push_tagged,
    /// boxing scalars (e.g. i32 from a TypeVar that resolved concretely) as needed.
    pub(crate) fn push_tagged_val(&mut self, arr: BasicValueEnum<'ctx>, val: BasicValueEnum<'ctx>, val_ty: &Type) {
        let val_ptr = if val.is_pointer_value() {
            val.into_pointer_value()
        } else {
            self.box_value(val, val_ty).into_pointer_value()
        };
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let rt_push_tagged = self.get_or_declare_fn("lin_array_push_tagged",
            self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        self.builder.call(rt_push_tagged, &[arr.into(), val_ptr.into()], "");
    }

    /// Push a RAW sealed-record pointer-or-null (a `NullableRecord` / `PackedStruct` temp whose static
    /// type is `T | Null`) into a tagged LinArray* slot as `(TAG_RECORD, ptr)` / `(TAG_NULL, 0)`.
    /// The slot takes over the caller's +1 on the struct (the IR `Retain` emitted before MakeArray);
    /// no box shell is allocated. Reading it as a boxed `TaggedVal*` instead (the generic union path)
    /// treats the struct header as a tag byte and stores garbage (PERFORMANCE.md § Nullable records).
    pub(crate) fn push_raw_nullable_record(&mut self, arr: BasicValueEnum<'ctx>, ptr: inkwell::values::PointerValue<'ctx>) {
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let pi = self.builder.ptr_to_int(ptr, i64_ty, "nr_push_p2i");
        let is_null = self.builder.int_compare(IntPredicate::EQ, pi, i64_ty.const_zero(), "nr_push_isnull");
        let tag = self.builder.select(
            is_null,
            i8_ty.const_int(lin_common::tags::TAG_NULL as u64, false),
            i8_ty.const_int(lin_common::tags::TAG_RECORD as u64, false),
            "nr_push_tag").into_int_value();
        let cell = self.entry_alloca(ptr_ty, "arr_cell");
        self.builder.store(cell, ptr);
        self.builder.call(self.rt.array_push, &[arr.into(), cell.into(), tag.into()], "arr_push");
    }

    /// Push a value into a tagged LinArray* always using tagged format (never flat).
    /// Use this when the array was allocated with rt_array_alloc (tagged format).
    pub(crate) fn tagged_array_push_value(&mut self, arr: BasicValueEnum<'ctx>, val: BasicValueEnum<'ctx>, val_ty: &Type) {
        let i8_ty = self.context.i8_type();
        // A SEALED-repr record element (`{tag:Int32, bytes:Int32[]}` etc.) flowing into a TAGGED
        // array is a packed struct pointer, NOT a boxed LinMap. Storing it raw would type-confuse
        // read-back. Materialize it to a fresh LinMap first, then store that pointer under TAG_MAP —
        // the representation the tagged slot (and toString / index-get) expects.
        // Generic `push$Object` / `set` into `Field[]`.
        if let Type::Object { .. } = val_ty {
            if let Some(fields) = Self::sealed_fields(val_ty).cloned() {
                let obj = self.sealed_materialize_to_map(val, &fields);
                let tag = i8_ty.const_int(Self::type_tag(val_ty) as u64, false);
                let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
                let cell = self.entry_alloca(ptr_ty, "arr_cell");
                self.builder.store(cell, obj);
                self.builder.call(self.rt.array_push, &[arr.into(), cell.into(), tag.into()], "arr_push");
                return;
            }
        }
        match val_ty {
            // Boxed opaque handles (Promise/Shared/Stream) are `TaggedVal*` with their own tag, so
            // they push into a tagged array exactly like a union/TypeVar value: copy the 16-byte
            // TaggedVal so the element carries `(tag, payload)`. `lin_race` and friends read the
            // element's payload as the inner handle pointer — a flat raw-pointer push (the `_` arm,
            // tag 0) would store the box pointer in the payload slot AND mis-tag it, so the runtime
            // would deref the box header as the inner handle.
            Type::TypeVar(_) | Type::Union(_) | Type::Promise(_) | Type::Shared(_) | Type::Stream(_) | Type::Opaque(..) =>
                self.push_tagged_val(arr, val, val_ty),
            Type::Named(_) => self.push_tagged_val(arr, val, val_ty),
            Type::Bool if arr.is_pointer_value() => self.bool_array_push(arr, val.into_int_value()),
            _ => {
                let tag_val = Self::type_tag(val_ty);
                let tag = i8_ty.const_int(tag_val as u64, false);
                // lin_array_push copies a full 8 bytes from the cell into the payload, so the
                // cell must hold 8 defined bytes. Pointers are stored as the raw 8-byte pointer;
                // every scalar (int/bool/float) is encoded into its 8-byte TaggedVal payload via
                // tagged_payload_i64 — the SAME encoder box_value uses — and stored as an i64
                // cell. This is critical for Float32: it is stored as its f32 bits zero-extended to 8 bytes
                // under TAG_FLOAT32 (a native 4-byte f32 cell would leave 4 undefined bytes in the
                // payload the runtime copies).
                let cell = match val_ty {
                    Type::Str | Type::StrLit(_) | Type::Array(_) | Type::Object { .. } | Type::Iterator(_) | Type::Function { .. } => {
                        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
                        let cell = self.entry_alloca(ptr_ty, "arr_cell");
                        self.builder.store(cell, val);
                        cell
                    }
                    _ => {
                        let i64_ty = self.context.i64_type();
                        let payload = self.tagged_payload_i64(&val, val_ty);
                        let cell = self.entry_alloca(i64_ty, "arr_cell");
                        self.builder.store(cell, payload);
                        cell
                    }
                };
                self.builder.call(self.rt.array_push, &[arr.into(), cell.into(), tag.into()], "arr_push");
            }
        }
    }

    /// Push a value that owns nothing on the heap (`tag`, `payload`) onto a list of tagged slots. Stored
    /// inline where the list is one of its own, writable, with no declared element shape and room to
    /// spare; anything else goes to `slow`.
    pub(crate) fn push_scalar_slot(
        &mut self,
        arr: PointerValue<'ctx>,
        tag: inkwell::values::IntValue<'ctx>,
        payload: inkwell::values::IntValue<'ctx>,
        slow: impl FnOnce(&mut Self),
    ) {
        // `LinArray` header offsets, held to the runtime's layout by its own assertions.
        const TAG_AND_FLAGS: u64 = 4;
        const LEN: u64 = 8;
        const CAP: u64 = 16;
        const DATA: u64 = 24;
        const SHAPE: u64 = 48;
        const SLOT_SIZE: u64 = 16;
        const SLOT_PAYLOAD: u64 = 8;
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let (i8_ty, i32_ty, i64_ty) = (self.context.i8_type(), self.context.i32_type(), self.context.i64_type());
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let header_bb = self.context.append_basic_block(llvm_fn, "spush_header");
        let room_bb = self.context.append_basic_block(llvm_fn, "spush_room");
        let store_bb = self.context.append_basic_block(llvm_fn, "spush_store");
        let slow_bb = self.context.append_basic_block(llvm_fn, "spush_slow");
        let done_bb = self.context.append_basic_block(llvm_fn, "spush_done");
        let field = |cg: &mut Self, at: u64| unsafe { cg.builder.gep(i8_ty, arr, &[i64_ty.const_int(at, false)], "spush_p") };

        let no_arr = self.builder.build_is_null(arr, "spush_nullarr").unwrap();
        self.builder.conditional_branch(no_arr, slow_bb, header_bb);

        self.builder.position_at_end(header_bb);
        let count = self.builder.load(i32_ty, arr, "spush_rc").into_int_value();
        let counted = self.builder.int_compare(IntPredicate::SGE, count, i32_ty.const_zero(), "spush_counted");
        // The element tag and the three flag bytes after it, as one word.
        let word_p = field(self, TAG_AND_FLAGS);
        let word = self.builder.load(i32_ty, word_p, "spush_word").into_int_value();
        let plain = self.builder.int_compare(IntPredicate::EQ, word, i32_ty.const_int(0xFF, false), "spush_plain");
        let usable = self.builder.and(counted, plain, "spush_usable");
        self.builder.conditional_branch(usable, room_bb, slow_bb);

        self.builder.position_at_end(room_bb);
        let len_p = field(self, LEN);
        let len = self.builder.load(i64_ty, len_p, "spush_len").into_int_value();
        let cap_p = field(self, CAP);
        let cap = self.builder.load(i64_ty, cap_p, "spush_cap").into_int_value();
        let room = self.builder.int_compare(IntPredicate::ULT, len, cap, "spush_has_room");
        let shape_p = field(self, SHAPE);
        let shape = self.builder.load(ptr_ty, shape_p, "spush_shape").into_pointer_value();
        let shapeless = self.builder.build_is_null(shape, "spush_shapeless").unwrap();
        let fast = self.builder.and(room, shapeless, "spush_fast");
        self.builder.conditional_branch(fast, store_bb, slow_bb);

        self.builder.position_at_end(store_bb);
        let data_p = field(self, DATA);
        let data = self.builder.load(ptr_ty, data_p, "spush_data").into_pointer_value();
        let at = self.builder.int_mul(len, i64_ty.const_int(SLOT_SIZE, false), "spush_at");
        let slot = unsafe { self.builder.gep(i8_ty, data, &[at], "spush_slot") };
        let wide_tag = self.builder.int_z_extend(tag, i64_ty, "spush_tag");
        self.builder.store(slot, wide_tag);
        let payload_p = unsafe { self.builder.gep(i8_ty, slot, &[i64_ty.const_int(SLOT_PAYLOAD, false)], "spush_payload_p") };
        self.builder.store(payload_p, payload);
        let more = self.builder.int_add(len, i64_ty.const_int(1, false), "spush_more");
        self.builder.store(len_p, more);
        self.builder.unconditional_branch(done_bb);

        self.builder.position_at_end(slow_bb);
        slow(self);
        self.builder.unconditional_branch(done_bb);
        self.builder.position_at_end(done_bb);
    }

    /// Push the boxed value `tagged` onto a list whose element type owns nothing on the heap: inline
    /// where the box holds such a value, and by `lin_push_dyn` for anything else.
    pub(crate) fn push_boxed_scalar(&mut self, arr: PointerValue<'ctx>, tagged: PointerValue<'ctx>, push_dyn: FunctionValue<'ctx>) {
        use lin_common::tags::*;
        let (i8_ty, i32_ty, i64_ty) = (self.context.i8_type(), self.context.i32_type(), self.context.i64_type());
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let tag_bb = self.context.append_basic_block(llvm_fn, "bpush_tag");
        let scalar_bb = self.context.append_basic_block(llvm_fn, "bpush_scalar");
        let other_bb = self.context.append_basic_block(llvm_fn, "bpush_other");
        let done_bb = self.context.append_basic_block(llvm_fn, "bpush_done");
        let null = self.builder.build_is_null(tagged, "bpush_null").unwrap();
        self.builder.conditional_branch(null, other_bb, tag_bb);

        self.builder.position_at_end(tag_bb);
        let tag = self.builder.load(i8_ty, tagged, "bpush_t").into_int_value();
        let scalars = [TAG_NULL, TAG_BOOL, TAG_INT32, TAG_INT64, TAG_FLOAT32, TAG_FLOAT64, TAG_UINT8, TAG_INT8, TAG_UINT16, TAG_INT16, TAG_UINT64, TAG_UINT32]
            .iter()
            .fold(0u64, |set, t| set | 1 << t);
        let wide = self.builder.int_z_extend(tag, i32_ty, "bpush_wide");
        let low = self.builder.int_compare(IntPredicate::ULT, wide, i32_ty.const_int(32, false), "bpush_low");
        let bit = self.builder.build_right_shift(i32_ty.const_int(scalars, false), wide, false, "bpush_bit").unwrap();
        let bit = self.builder.build_int_truncate(bit, self.context.bool_type(), "bpush_is").unwrap();
        let scalar = self.builder.and(low, bit, "bpush_scalar_tag");
        self.builder.conditional_branch(scalar, scalar_bb, other_bb);

        self.builder.position_at_end(scalar_bb);
        let payload_p = unsafe { self.builder.gep(i8_ty, tagged, &[i64_ty.const_int(8, false)], "bpush_payload_p") };
        let payload = self.builder.load(i64_ty, payload_p, "bpush_payload").into_int_value();
        self.push_scalar_slot(arr, tag, payload, |cg| {
            cg.call_cold(push_dyn, &[arr.into(), tagged.into()]);
        });
        self.builder.unconditional_branch(done_bb);

        self.builder.position_at_end(other_bb);
        self.builder.call(push_dyn, &[arr.into(), tagged.into()], "");
        self.builder.unconditional_branch(done_bb);
        self.builder.position_at_end(done_bb);
    }

    /// `arr[i] = value` on a list of tagged slots, for a string, a list or a boxed union value. Stored inline
    /// where `lin_array_set` would do no more than that: a plain tagged list with no declared element shape,
    /// neither immortal nor a read-only copy, and an index in bounds. Anything else goes to the runtime, which
    /// faults or converts. As there, the slot takes the value's reference, and the one it held is released
    /// once it no longer holds it.
    pub(crate) fn tagged_array_set(&mut self, arr: BasicValueEnum<'ctx>, idx: inkwell::values::IntValue<'ctx>, value: BasicValueEnum<'ctx>, val_ty: &Type) {
        // `LinArray` header offsets, held to the runtime's layout by its own assertions.
        const ELEM_TAG: u64 = 4;
        const READ_ONLY: u64 = 7;
        const DATA: u64 = 24;
        const SHAPE: u64 = 48;
        const SLOT_SIZE: u64 = 16;
        const SLOT_PAYLOAD: u64 = 8;
        let boxed = Self::is_union_type(val_ty);
        let inline = if boxed { value.is_pointer_value() } else { matches!(val_ty, Type::Str | Type::StrLit(_) | Type::Array(_)) };
        if !inline {
            return self.emit_array_set(arr, idx, value, val_ty);
        }
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let (i8_ty, i32_ty, i64_ty) = (self.context.i8_type(), self.context.i32_type(), self.context.i64_type());
        let arr_ptr = arr.into_pointer_value();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let shape_bb = self.context.append_basic_block(llvm_fn, "tset_shape");
        let store_bb = self.context.append_basic_block(llvm_fn, "tset_store");
        let release_bb = self.context.append_basic_block(llvm_fn, "tset_release");
        let slow_bb = self.context.append_basic_block(llvm_fn, "tset_slow");
        let done_bb = self.context.append_basic_block(llvm_fn, "tset_done");
        let at_byte = |cg: &mut Self, base: inkwell::values::PointerValue<'ctx>, at: u64| unsafe { cg.builder.gep(i8_ty, base, &[i64_ty.const_int(at, false)], "tset_p") };

        let rc = self.builder.load(i32_ty, arr_ptr, "tset_rc").into_int_value();
        let counted = self.builder.int_compare(IntPredicate::SGE, rc, i32_ty.const_zero(), "tset_counted");
        let tag_p = at_byte(self, arr_ptr, ELEM_TAG);
        let tag = self.builder.load(i8_ty, tag_p, "tset_etag");
        self.tbaa_tag_hdr(tag);
        let tagged = self.builder.int_compare(IntPredicate::EQ, tag.into_int_value(), i8_ty.const_int(0xFF, false), "tset_tagged");
        let flag_p = at_byte(self, arr_ptr, READ_ONLY);
        let flag = self.builder.load(i8_ty, flag_p, "tset_ro").into_int_value();
        let writable = self.builder.int_compare(IntPredicate::EQ, flag, i8_ty.const_zero(), "tset_writable");
        let len = self.array_len_inline(arr);
        let inside = self.builder.int_compare(IntPredicate::ULT, idx, len, "tset_inside");
        let a = self.builder.and(counted, tagged, "tset_a");
        let b = self.builder.and(writable, inside, "tset_b");
        let mut ok = self.builder.and(a, b, "tset_ok");
        if boxed {
            // A null box is the value `null`; the runtime writes it.
            let held = self.builder.build_is_not_null(value.into_pointer_value(), "tset_held").unwrap();
            ok = self.builder.and(ok, held, "tset_ok_held");
        }
        self.builder.conditional_branch(ok, shape_bb, slow_bb);

        // The `SHAPE` word is the element shape only in a tagged list.
        self.builder.position_at_end(shape_bb);
        let shape_p = at_byte(self, arr_ptr, SHAPE);
        let shape = self.builder.load(ptr_ty, shape_p, "tset_shape").into_pointer_value();
        let shapeless = self.builder.build_is_null(shape, "tset_shapeless").unwrap();
        if let Some(member_of) = self.stored_member.take() {
            // A list declared with this union takes a record just built as one of its members as it is.
            let declared_bb = self.context.append_basic_block(llvm_fn, "tset_declared");
            self.builder.conditional_branch(shapeless, store_bb, declared_bb);
            self.builder.position_at_end(declared_bb);
            let id_p = at_byte(self, shape, std::mem::offset_of!(lin_common::shape::Shape, id) as u64);
            let id = self.builder.load(i64_ty, id_p, "tset_shape_id").into_int_value();
            let same = self.builder.int_compare(IntPredicate::EQ, id, i64_ty.const_int(member_of, false), "tset_same_type");
            self.builder.conditional_branch(same, store_bb, slow_bb);
        } else {
            self.builder.conditional_branch(shapeless, store_bb, slow_bb);
        }

        self.builder.position_at_end(store_bb);
        let (new_tag, new_payload) = if boxed {
            let cell = value.into_pointer_value();
            let new_tag = self.builder.load(i64_ty, cell, "tset_new_tag").into_int_value();
            let payload_p = at_byte(self, cell, SLOT_PAYLOAD);
            (new_tag, self.builder.load(i64_ty, payload_p, "tset_new_payload").into_int_value())
        } else {
            (i64_ty.const_int(Self::type_tag(val_ty) as u64, false), self.tagged_payload_i64(&value, val_ty))
        };
        let data_p = at_byte(self, arr_ptr, DATA);
        let data = self.builder.load(ptr_ty, data_p, "tset_data").into_pointer_value();
        let at = self.builder.int_mul(idx, i64_ty.const_int(SLOT_SIZE, false), "tset_at");
        let slot = unsafe { self.builder.gep(i8_ty, data, &[at], "tset_elem") };
        let payload_p = at_byte(self, slot, SLOT_PAYLOAD);
        let old_tag = self.builder.load(i64_ty, slot, "tset_old_tag").into_int_value();
        let old_payload = self.builder.load(i64_ty, payload_p, "tset_old_payload").into_int_value();
        self.builder.store(slot, new_tag);
        self.builder.store(payload_p, new_payload);
        // Every tag that owns a payload is `TAG_STR` or above.
        let old_byte = self.builder.int_truncate(old_tag, i8_ty, "tset_old_byte");
        let owns = self.builder.int_compare(IntPredicate::UGE, old_byte, i8_ty.const_int(lin_common::tags::TAG_STR as u64, false), "tset_owns");
        self.builder.conditional_branch(owns, release_bb, done_bb);

        self.builder.position_at_end(release_bb);
        // Replacing a string with a string is released here; anything else, by its tag.
        if matches!(val_ty, Type::Str | Type::StrLit(_)) {
            let string_bb = self.context.append_basic_block(llvm_fn, "tset_old_str");
            let other_bb = self.context.append_basic_block(llvm_fn, "tset_old_other");
            let is_str = self.builder.int_compare(IntPredicate::EQ, old_byte, i8_ty.const_int(lin_common::tags::TAG_STR as u64, false), "tset_old_is_str");
            self.builder.conditional_branch(is_str, string_bb, other_bb);
            self.builder.position_at_end(string_bb);
            let old_str = self.builder.build_int_to_ptr(old_payload, ptr_ty, "tset_old_ptr").unwrap();
            self.emit_string_release_inline(old_str);
            self.builder.unconditional_branch(done_bb);
            self.builder.position_at_end(other_bb);
        }
        let old = self.entry_block_alloca(i64_ty.array_type(2), "tset_old");
        self.builder.store(old, old_tag);
        let old_payload_p = at_byte(self, old, SLOT_PAYLOAD);
        self.builder.store(old_payload_p, old_payload);
        let release = self.get_or_declare_fn("lin_tagged_release_payload", self.context.void_type().fn_type(&[ptr_ty.into()], false));
        self.builder.call(release, &[old.into()], "");
        self.builder.unconditional_branch(done_bb);

        self.builder.position_at_end(slow_bb);
        self.emit_array_set(arr, idx, value, val_ty);
        self.builder.unconditional_branch(done_bb);
        self.builder.position_at_end(done_bb);
    }

    /// Store `value` into an array slot: `lin_array_set(arr_ptr, idx_i64, tagged(value))`.
    /// `arr_ptr` must already be a RAW (unboxed) `LinArray*`.
    ///
    /// `lin_array_set` raw-copies the 16-byte TaggedVal INLINE into the slot WITHOUT
    /// retaining the inner (it CONSUMES the source). So:
    ///   - a CONCRETE value is marshalled through a STACK `TaggedVal` (no heap allocation) —
    ///     the 16 bytes are copied inline and the stack memory is reclaimed automatically;
    ///     heap-boxing here would orphan the box shell (the `FreeBoxShell` reclaim only
    ///     covers union values), leaking 16 bytes per store.
    ///   - a UNION value is already a heap box: pass it straight through to be consumed; a
    ///     fresh source box's orphaned shell is freed by the `FreeBoxShell` the IR emits.
    /// The slot's owning reference is the one `rc_insert` hands over at the store (a consume of the
    /// value's class). Shared by `compile_ir_index_set` and `ArraySetDyn`.
    /// Store a scalar into a flat unboxed array slot, INLINED.
    ///
    /// The symmetric write twin of `flat_array_get`: the generic `emit_array_set` always boxes the
    /// value into a stack `TaggedVal` and calls the cross-staticlib `lin_array_set`, which then
    /// re-decodes the tag and stores the raw scalar. For a flat `Int32[]`/`Float64[]` whose value
    /// type already matches the element type, that round-trip is pure overhead. This emits the
    /// bounds-checked raw store directly. The index is positive-only, as on the read: the check is the
    /// single unsigned `idx < len`. On the cold path any out-of-bounds index (negative or past the end)
    /// is a located runtime fault.
    ///
    /// Only valid when the value's static type equals the flat element type (no widening/narrowing
    /// conversion needed); the caller guarantees this. LinArray layout: len u64 @ byte 8, data ptr
    /// @ byte 24 (in sync with `flat_array_get`/`flat_array_push`).
    pub(crate) fn flat_array_set(&mut self, arr_ptr: BasicValueEnum<'ctx>, idx_i64: inkwell::values::IntValue<'ctx>, value: BasicValueEnum<'ctx>, elem_ty: &Type, proven_inbounds: bool) {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let llvm_elem_ty = self.llvm_type(elem_ty);
        let arr_ptr = arr_ptr.into_pointer_value();
        // A loop's write carries the mark in its bounds check, which a proof of bounds then does not
        // remove; any other tests it by itself, which is shorter.
        let marked = std::mem::take(&mut self.counted_write);
        if !marked && !std::mem::take(&mut self.checked_write) && self.checks_flat_list_writes() {
            self.emit_read_only_list_check(arr_ptr);
        }
        self.verify_never_frozen(arr_ptr, 8);
        self.flat_store(arr_ptr.into(), idx_i64, value, elem_ty, proven_inbounds && !marked, marked);
    }

    /// [`Codegen::flat_array_set`] on a list already known to take writes.
    /// With `marked`, a list which carries a read-only mark has no index in bounds, and the path out of
    /// bounds says which of the two it was. A loop then has one more exit of the same kind as the
    /// bounds check, rather than a test of its own, and can still be vectorised.
    fn flat_store(&mut self, arr_ptr: BasicValueEnum<'ctx>, idx_i64: inkwell::values::IntValue<'ctx>, value: BasicValueEnum<'ctx>, elem_ty: &Type, proven_inbounds: bool, marked: bool) {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let llvm_elem_ty = self.llvm_type(elem_ty);
        let arr_ptr = arr_ptr.into_pointer_value();
        let idx = if idx_i64.get_type().get_bit_width() == 64 {
            idx_i64
        } else {
            self.builder.int_s_extend(idx_i64, i64_ty, "fset_idx64")
        };

        // Unchecked fast path: IR analysis proved 0 <= idx < len.
        // Skip the length load, negative-wrap select, and OOB branch entirely.
        // Mirrors the proven_inbounds path in flat_array_get.
        if proven_inbounds {
            let data_ptr_ptr = unsafe {
                self.builder.gep(self.context.i8_type(), arr_ptr, &[i64_ty.const_int(24, false)], "fset_data_pp")
            };
            let data_raw = self.builder.load(ptr_ty, data_ptr_ptr, "fset_data");
            self.tbaa_tag_hdr(data_raw); // TBAA: header field — doesn't alias element stores → LICM-hoistable
            self.mark_header_load(data_raw);
            let data_ptr = data_raw.into_pointer_value();
            let uidx = self.unsigned_index(idx);
            let elem_ptr = unsafe {
                self.builder.in_bounds_gep(llvm_elem_ty, data_ptr, &[uidx], "fset_elem_p")
            };
            let store_iv = self.builder.store(elem_ptr, value);
            self.tbaa_tag_elem_instr(store_iv, elem_ty);
            return;
        }

        // The data pointer is loaded ahead of the check, as in `flat_array_get`. len = *(u64*)(arr + 8).
        let data_ptr_ptr = unsafe {
            self.builder.gep(self.context.i8_type(), arr_ptr, &[i64_ty.const_int(24, false)], "fset_data_pp")
        };
        let data_raw = self.builder.load(ptr_ty, data_ptr_ptr, "fset_data");
        self.tbaa_tag_hdr(data_raw);
        self.mark_header_load(data_raw);
        let data_ptr = data_raw.into_pointer_value();
        let len_ptr = unsafe {
            self.builder.gep(self.context.i8_type(), arr_ptr, &[i64_ty.const_int(8, false)], "fset_len_p")
        };
        let len_raw = self.builder.load(i64_ty, len_ptr, "fset_len");
        self.tbaa_tag_hdr(len_raw);
        self.mark_header_load(len_raw);
        let len = len_raw.into_int_value();

        let actual = self.unsigned_index(idx);
        let mut bound = self.index_bound(idx, len);
        if marked {
            bound = self.bound_of_writable(arr_ptr, bound);
        }
        let oob = self.builder.int_compare(IntPredicate::UGE, actual, bound, "fset_oob");

        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let ok_b = self.context.append_basic_block(llvm_fn, "fset_ok");
        let oob_b = self.context.append_basic_block(llvm_fn, "fset_oob");
        let cont_b = self.context.append_basic_block(llvm_fn, "fset_cont");
        self.builder.conditional_branch(oob, oob_b, ok_b);

        // Cold path: an out-of-bounds write (past the end, or negative as a huge unsigned index) is a
        // located runtime fault. The call is noreturn and touches no array memory, so LICM can still
        // hoist the length load past element stores.
        self.builder.position_at_end(oob_b);
        if marked {
            self.emit_read_only_list_check(arr_ptr);
        }
        let oob_fn = self.get_or_declare_fn("lin_flat_array_oob_at",
            self.context.void_type().fn_type(&[ptr_ty.into(), i64_ty.into(), ptr_ty.into(), ptr_ty.into()], false));
        self.add_fn_attrs(oob_fn, &["noreturn"]);
        let loc = self.fault_loc_arg();
        self.builder.call(oob_fn, &[arr_ptr.into(), idx.into(), loc.into(), data_ptr.into()], "");
        self.builder.unreachable();

        // Fast path: data = *(ptr*)(arr + 24); data[actual] = value
        // TBAA: data-ptr load is a header-field access; element store is an elem access.
        self.builder.position_at_end(ok_b);
        let elem_ptr = unsafe {
            self.builder.in_bounds_gep(llvm_elem_ty, data_ptr, &[actual], "fset_elem_p")
        };
        let store_iv = self.builder.store(elem_ptr, value);
        self.tbaa_tag_elem_instr(store_iv, elem_ty);
        self.builder.unconditional_branch(cont_b);

        self.builder.position_at_end(cont_b);
    }

    /// `lin_list_swap` inline for a list of record pointers or of tagged slots that is not a
    /// read-only copy; every other list takes the call. The indices are already checked.
    pub(crate) fn emit_list_swap(&mut self, args: &[BasicMetadataValueEnum<'ctx>]) {
        let (i8_ty, i64_ty) = (self.context.i8_type(), self.context.i64_type());
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let arr = args[0].into_pointer_value();
        let field = |cg: &Self, at: u64, name: &str| unsafe {
            cg.builder.gep(i8_ty, arr, &[i64_ty.const_int(at, false)], name)
        };
        let parent = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let writable = self.context.append_basic_block(parent, "swap_writable");
        let other = self.context.append_basic_block(parent, "swap_other");
        let pointers = self.context.append_basic_block(parent, "swap_pointers");
        let slots = self.context.append_basic_block(parent, "swap_slots");
        let call = self.context.append_basic_block(parent, "swap_call");
        let done = self.context.append_basic_block(parent, "swap_done");

        let flags = field(self, 7, "swap_flags_p");
        let flags = self.builder.load(i8_ty, flags, "swap_flags");
        self.tbaa_tag_hdr(flags);
        // A tuple's list takes element writes.
        let refused = self.builder.and(flags.into_int_value(), i8_ty.const_int(u64::from(!4u8), false), "swap_refused");
        let open = self.builder.int_compare(IntPredicate::EQ, refused, i8_ty.const_zero(), "swap_open");
        self.builder.conditional_branch(open, writable, call);

        self.builder.position_at_end(writable);
        let tag_p = field(self, 4, "swap_tag_p");
        let tag = self.builder.load(i8_ty, tag_p, "swap_tag").into_int_value();
        let is_pointers = self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(0xFD, false), "swap_is_pointers");
        self.builder.conditional_branch(is_pointers, pointers, other);

        self.builder.position_at_end(other);
        let is_tagged = self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(0xFF, false), "swap_is_tagged");
        self.builder.conditional_branch(is_tagged, slots, call);

        for (block, words) in [(pointers, 1u64), (slots, 2)] {
            self.builder.position_at_end(block);
            let data_p = field(self, 24, "swap_data_p");
            let data = self.builder.load(ptr_ty, data_p, "swap_data");
            self.tbaa_tag_hdr(data);
            let data = data.into_pointer_value();
            let slot = |cg: &Self, index: BasicMetadataValueEnum<'ctx>, word: u64| {
                let at = cg.builder.int_mul(index.into_int_value(), i64_ty.const_int(words, false), "swap_at");
                let at = cg.builder.int_add(at, i64_ty.const_int(word, false), "swap_word");
                unsafe { cg.builder.gep(i64_ty, data, &[at], "swap_slot") }
            };
            // Unordered atomics are plain moves that LLVM does not merge: neighbouring slots swapped as
            // one 16-byte pair stall on the pair the previous swap of a sort stored.
            let unordered = |value: Option<inkwell::values::InstructionValue<'ctx>>| {
                let access = value.expect("a load or a store");
                access.set_atomic_ordering(inkwell::AtomicOrdering::Unordered).expect("a load or a store");
                access.set_alignment(8).expect("a load or a store");
            };
            for word in 0..words {
                let (a, b) = (slot(self, args[1], word), slot(self, args[2], word));
                let x = self.builder.load(i64_ty, a, "swap_x");
                let y = self.builder.load(i64_ty, b, "swap_y");
                unordered(x.as_instruction_value());
                unordered(y.as_instruction_value());
                for (at, value) in [(a, y), (b, x)] {
                    self.builder.store(at, value);
                    unordered(self.builder.get_insert_block().and_then(|block| block.get_last_instruction()));
                }
            }
            self.builder.unconditional_branch(done);
        }

        self.builder.position_at_end(call);
        let signature = self.context.void_type().fn_type(&[ptr_ty.into(), i64_ty.into(), i64_ty.into()], false);
        let runtime = self.get_or_declare_fn("lin_list_swap", signature);
        self.builder.call(runtime, args, "");
        self.builder.unconditional_branch(done);
        self.builder.position_at_end(done);
    }

    /// Read the read-only mark of a list ahead of the bounds checks before its write, so that LICM
    /// holds it over a loop and the loop is unswitched on it rather than testing it every time round.
    pub(crate) fn read_list_mark_early(&mut self, arr: inkwell::values::PointerValue<'ctx>) {
        let i8_ty = self.context.i8_type();
        let at = self.context.i64_type().const_int(7, false);
        let flag_p = unsafe { self.builder.gep(i8_ty, arr, &[at], "early_lro_p") };
        let flag = self.builder.load(i8_ty, flag_p, "early_lro");
        self.tbaa_tag_hdr(flag);
        self.assume_noundef(flag);
    }

    pub(crate) fn checks_flat_list_writes(&self) -> bool {
        self.copied_records.may_copy_flat_lists() || self.may_write_frozen_list()
    }

    /// Whether the list being written may be a frozen one.
    fn may_write_frozen_list(&self) -> bool {
        self.copied_records.may_freeze_number_lists() && !self.never_frozen
    }

    /// Mark the new list `arr` of `len` elements as a tuple's: it is left full, so that a push passes
    /// the growth path, which refuses. The offsets and the bit are the runtime's (`fix_length`).
    pub(crate) fn fix_list_length(&mut self, arr: BasicValueEnum<'ctx>, len: usize) {
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let arr = arr.into_pointer_value();
        let flag_p = unsafe { self.builder.gep(i8_ty, arr, &[i64_ty.const_int(7, false)], "tup_flag_p") };
        self.builder.store(flag_p, i8_ty.const_int(4, false));
        let cap_p = unsafe { self.builder.gep(i8_ty, arr, &[i64_ty.const_int(16, false)], "tup_cap_p") };
        self.builder.store(cap_p, i64_ty.const_int(len as u64, false));
    }

    /// A list header of length zero and no marks.
    pub(crate) fn empty_list_header(&self) -> inkwell::values::PointerValue<'ctx> {
        const NAME: &str = "__range_empty_list";
        if let Some(header) = self.module.get_global(NAME) {
            return header.as_pointer_value();
        }
        let ty = self.context.i64_type().array_type(4);
        let header = self.module.add_global(ty, None, NAME);
        header.set_initializer(&ty.const_zero());
        header.set_linkage(inkwell::module::Linkage::Internal);
        header.set_constant(true);
        header.set_alignment(8);
        header.as_pointer_value()
    }

    /// [`lin_ir::ir::Instruction::RangeInBounds`]: whether `first + add - sub ..< bound + add - sub`
    /// is within the list, each operand with whether its type is unsigned. In 128 bits, which no sum
    /// of so few values overflows.
    pub(crate) fn emit_range_in_bounds(
        &mut self,
        arr: BasicValueEnum<'ctx>,
        first: (inkwell::values::IntValue<'ctx>, bool),
        bound: (inkwell::values::IntValue<'ctx>, bool),
        add: &[(inkwell::values::IntValue<'ctx>, bool)],
        sub: &[(inkwell::values::IntValue<'ctx>, bool)],
        write: bool,
    ) -> inkwell::values::IntValue<'ctx> {
        let i64_ty = self.context.i64_type();
        let i128_ty = self.context.i128_type();
        // A module `val` not yet initialised is null: it is checked as a list of no elements, which
        // leaves any access to the loop as written.
        let arr = arr.into_pointer_value();
        let null = self.builder.build_is_null(arr, "range_null").unwrap();
        let empty = self.empty_list_header();
        let arr = self.builder.build_select(null, empty, arr, "range_list").unwrap().into_pointer_value();
        let wide = |cg: &mut Self, (v, unsigned): (inkwell::values::IntValue<'ctx>, bool)| {
            if unsigned {
                cg.builder.build_int_z_extend(v, i128_ty, "range_wide").unwrap()
            } else {
                cg.builder.int_s_extend(v, i128_ty, "range_wide")
            }
        };
        let mut lo = wide(self, first);
        let mut hi = wide(self, bound);
        for (terms, negated) in [(add, false), (sub, true)] {
            for &term in terms {
                let term = wide(self, term);
                (lo, hi) = if negated {
                    (self.builder.build_int_sub(lo, term, "range_lo").unwrap(), self.builder.build_int_sub(hi, term, "range_hi").unwrap())
                } else {
                    (self.builder.build_int_add(lo, term, "range_lo").unwrap(), self.builder.build_int_add(hi, term, "range_hi").unwrap())
                };
            }
        }
        let len_ptr = unsafe { self.builder.gep(self.context.i8_type(), arr, &[i64_ty.const_int(8, false)], "range_len_p") };
        let len = self.builder.load(i64_ty, len_ptr, "range_len");
        self.tbaa_tag_hdr(len);
        // An `Int32` index reaches no further than 2^31, whatever the length.
        let len = len.into_int_value();
        let cap = i64_ty.const_int(1 << 31, false);
        let beyond = self.builder.int_compare(IntPredicate::UGT, len, cap, "range_long");
        let len = self.builder.build_select(beyond, cap, len, "range_cap").unwrap().into_int_value();
        let len = self.builder.build_int_z_extend(len, i128_ty, "range_len_wide").unwrap();
        let from_zero = self.builder.int_compare(IntPredicate::SGE, lo, i128_ty.const_zero(), "range_from");
        let to_end = self.builder.int_compare(IntPredicate::SLE, hi, len, "range_to");
        let mut ok = self.builder.build_and(from_zero, to_end, "range_ok").unwrap();
        if write && self.checks_flat_list_writes() {
            let marks = self.list_marks(arr);
            let none = self.builder.int_compare(IntPredicate::EQ, marks, marks.get_type().const_zero(), "range_writable");
            ok = self.builder.build_and(ok, none, "range_ok").unwrap();
        }
        ok
    }

    /// `bound`, or nothing where the list carries a read-only mark. Written as arithmetic: LLVM folds
    /// a choice between the two back into `i < len && writable`, an exit with no trip count.
    fn bound_of_writable(&mut self, arr: inkwell::values::PointerValue<'ctx>, bound: inkwell::values::IntValue<'ctx>) -> inkwell::values::IntValue<'ctx> {
        let i64_ty = self.context.i64_type();
        let marks = self.list_marks(arr);
        let marks = self.builder.int_z_extend(marks, i64_ty, "lro_wide");
        // Above any length, so that one mark leaves none of it.
        let marks = self.builder.left_shift(marks, i64_ty.const_int(48, false), "lro_above");
        let usub = inkwell::intrinsics::Intrinsic::find("llvm.usub.sat")
            .and_then(|i| i.get_declaration(&self.module, &[i64_ty.into()]))
            .expect("llvm.usub.sat");
        self.builder.build_direct_call(usub, &[bound.into(), marks.into()], "fset_bound")
            .unwrap()
            .try_as_basic_value()
            .basic()
            .expect("llvm.usub.sat returns a value")
            .into_int_value()
    }

    /// The read-only mark of a list, zero where it takes writes.
    fn list_marks(&mut self, arr: inkwell::values::PointerValue<'ctx>) -> inkwell::values::IntValue<'ctx> {
        let i8_ty = self.context.i8_type();
        let at = self.context.i64_type().const_int(7, false);
        let flag_p = unsafe { self.builder.gep(i8_ty, arr, &[at], "lro_p") };
        let flag = self.builder.load(i8_ty, flag_p, "lro");
        self.tbaa_tag_hdr(flag);
        self.mark_header_load(flag);
        // A tuple's list takes element writes.
        let writes = i8_ty.const_int(u64::from(!4u8), false);
        self.builder.and(flag.into_int_value(), writes, "lro_w")
    }

    /// Fault where the flat list about to be written is a read-only copy (`view.rs`). Nothing is
    /// emitted in a program that makes no copy of one.
    fn emit_read_only_list_check(&mut self, arr: inkwell::values::PointerValue<'ctx>) {
        let marks = self.list_marks(arr);
        let set = self.builder.int_compare(IntPredicate::NE, marks, marks.get_type().const_zero(), "lro_set");
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let fault_bb = self.context.append_basic_block(llvm_fn, "lro_fault");
        let ok_bb = self.context.append_basic_block(llvm_fn, "lro_ok");
        self.builder.conditional_branch(set, fault_bb, ok_bb);
        self.builder.position_at_end(fault_bb);
        let fault = self.get_or_declare_fn("lin_fault_read_only_list", self.context.void_type().fn_type(&[arr.get_type().into()], false));
        self.builder.call(fault, &[arr.into()], "");
        self.builder.unreachable();
        self.builder.position_at_end(ok_bb);
    }

    /// Fault, located at the current instruction, when `idx` is outside `arr`'s length (a negative
    /// index is a huge unsigned one). A null array is left to the runtime setter. Emitted ahead of the
    /// runtime setters so the fault carries a `path:line:col` and nothing has been boxed yet.
    pub(crate) fn emit_array_write_bounds_check(&mut self, arr: BasicValueEnum<'ctx>, idx: inkwell::values::IntValue<'ctx>) {
        if !arr.is_pointer_value() {
            return;
        }
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let idx = if idx.get_type().get_bit_width() == 64 { idx } else { self.builder.int_s_extend(idx, i64_ty, "wchk_idx64") };
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let chk_b = self.context.append_basic_block(llvm_fn, "wchk_len");
        let oob_b = self.context.append_basic_block(llvm_fn, "wchk_oob");
        let ok_b = self.context.append_basic_block(llvm_fn, "wchk_ok");
        let is_null = self.builder.build_is_null(arr.into_pointer_value(), "wchk_null").unwrap();
        self.builder.conditional_branch(is_null, ok_b, chk_b);
        self.builder.position_at_end(chk_b);
        let len = self.array_len_inline(arr);
        let oob = self.builder.int_compare(IntPredicate::UGE, idx, len, "wchk_cmp");
        self.builder.conditional_branch(oob, oob_b, ok_b);
        self.builder.position_at_end(oob_b);
        let oob_fn = self.get_or_declare_fn("lin_flat_array_oob_at",
            self.context.void_type().fn_type(&[ptr_ty.into(), i64_ty.into(), ptr_ty.into(), ptr_ty.into()], false));
        self.add_fn_attrs(oob_fn, &["noreturn"]);
        let loc = self.fault_loc_arg();
        self.with_unwind_before_consume(|cg| cg.builder.call(oob_fn, &[arr.into(), idx.into(), loc.into(), ptr_ty.const_null().into()], ""));
        self.builder.unreachable();
        self.builder.position_at_end(ok_b);
    }

    /// Remove the last element of a list whose static element type is a number, a `Boolean` or a record. Where the
    /// list holds it as `tag` says, is not empty and may be shortened, all there is to do is shorten it
    /// and, for a record (`record` is its layout), give up the slot's reference; anything else goes to
    /// `remove`, which also raises the faults.
    pub(crate) fn pop_slot(&mut self, arr: BasicValueEnum<'ctx>, tag: u8, record: Option<&indexmap::IndexMap<String, Type>>, remove: inkwell::values::FunctionValue<'ctx>, idx: inkwell::values::IntValue<'ctx>) {
        // `LinArray` header offsets, held to the runtime's layout by its own assertions.
        const ELEM_TAG: u64 = 4;
        const FLAGS: u64 = 7;
        const LEN: u64 = 8;
        const DATA: u64 = 24;
        let (i8_ty, i64_ty) = (self.context.i8_type(), self.context.i64_type());
        let arr_ptr = arr.into_pointer_value();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let header_bb = self.context.append_basic_block(llvm_fn, "pop_header");
        let store_bb = self.context.append_basic_block(llvm_fn, "pop_store");
        let slow_bb = self.context.append_basic_block(llvm_fn, "pop_slow");
        let cont_bb = self.context.append_basic_block(llvm_fn, "pop_cont");

        let no_arr = self.builder.build_is_null(arr_ptr, "pop_nullarr").unwrap();
        self.builder.conditional_branch(no_arr, slow_bb, header_bb);

        self.builder.position_at_end(header_bb);
        let tag_ptr = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(ELEM_TAG, false)], "pop_tag_p") };
        let held = self.builder.load(i8_ty, tag_ptr, "pop_tag").into_int_value();
        let flat = self.builder.int_compare(IntPredicate::EQ, held, i8_ty.const_int(tag as u64, false), "pop_flat");
        let flags_ptr = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(FLAGS, false)], "pop_flags_p") };
        let flags = self.builder.load(i8_ty, flags_ptr, "pop_flags").into_int_value();
        let open = self.builder.int_compare(IntPredicate::EQ, flags, i8_ty.const_zero(), "pop_open");
        let len_ptr = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(LEN, false)], "pop_len_p") };
        let len = self.builder.load(i64_ty, len_ptr, "pop_len").into_int_value();
        let some = self.builder.int_compare(IntPredicate::NE, len, i64_ty.const_zero(), "pop_some");
        let shape = self.builder.and(flat, open, "pop_shape");
        let mut fast = self.builder.and(shape, some, "pop_fast");
        if record.is_some() {
            let i32_ty = self.context.i32_type();
            let count = self.builder.load(i32_ty, arr_ptr, "pop_rc").into_int_value();
            let plain = self.builder.int_compare(IntPredicate::SGE, count, i32_ty.const_zero(), "pop_plain");
            fast = self.builder.and(fast, plain, "pop_fast_record");
        }
        self.builder.conditional_branch(fast, store_bb, slow_bb);

        self.builder.position_at_end(store_bb);
        let less = self.builder.int_sub(len, i64_ty.const_int(1, false), "pop_less");
        self.builder.store(len_ptr, less);
        if let Some(fields) = record {
            let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
            let data_ptr = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(DATA, false)], "pop_data_p") };
            let data = self.builder.load(ptr_ty, data_ptr, "pop_data").into_pointer_value();
            let slot = unsafe { self.builder.gep(ptr_ty, data, &[less], "pop_slot") };
            let old = self.builder.load(ptr_ty, slot, "pop_old").into_pointer_value();
            self.emit_sealed_release_inline(old, fields);
        }
        self.builder.unconditional_branch(cont_bb);

        self.builder.position_at_end(slow_bb);
        self.call_cold(remove, &[arr.into(), idx.into()]);
        self.builder.unconditional_branch(cont_bb);
        self.builder.position_at_end(cont_bb);
    }

    /// `arr[i] = record` on a list of record pointers, `idx` already bounds-checked: the slot takes a
    /// reference and gives up the old record's. An immortal, shared or read-only list, and a null list or
    /// record, go to `lin_sealed_ptr_array_set`, which does the same and what those need besides.
    pub(crate) fn sealed_ptr_array_set(&mut self, arr: BasicValueEnum<'ctx>, idx: inkwell::values::IntValue<'ctx>, record: BasicValueEnum<'ctx>, fields: &indexmap::IndexMap<String, Type>) {
        // `LinArray` header offsets, held to the runtime's layout by its own assertions.
        const READ_ONLY: u64 = 7;
        const FIXED_LENGTH: u64 = 4;
        const DATA: u64 = 24;
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let (i8_ty, i32_ty, i64_ty) = (self.context.i8_type(), self.context.i32_type(), self.context.i64_type());
        let set_fn = self.get_or_declare_fn("lin_sealed_ptr_array_set",
            self.context.void_type().fn_type(&[ptr_ty.into(), i64_ty.into(), ptr_ty.into()], false));
        if !arr.is_pointer_value() || !record.is_pointer_value() {
            self.builder.call(set_fn, &[arr.into(), idx.into(), record.into()], "");
            return;
        }
        let (arr_ptr, record_ptr) = (arr.into_pointer_value(), record.into_pointer_value());
        let idx = if idx.get_type().get_bit_width() == 64 { idx } else { self.builder.int_s_extend(idx, i64_ty, "rset_idx64") };
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let header_bb = self.context.append_basic_block(llvm_fn, "rset_header");
        let store_bb = self.context.append_basic_block(llvm_fn, "rset_store");
        let slow_bb = self.context.append_basic_block(llvm_fn, "rset_slow");
        let cont_bb = self.context.append_basic_block(llvm_fn, "rset_cont");

        let no_arr = self.builder.build_is_null(arr_ptr, "rset_nullarr").unwrap();
        let no_record = self.builder.build_is_null(record_ptr, "rset_nullrec").unwrap();
        let either = self.builder.or(no_arr, no_record, "rset_null");
        self.builder.conditional_branch(either, slow_bb, header_bb);

        self.builder.position_at_end(header_bb);
        let flags_ptr = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(READ_ONLY, false)], "rset_flags_p") };
        let flags = self.builder.load(i8_ty, flags_ptr, "rset_flags").into_int_value();
        let read_only = self.builder.and(flags, i8_ty.const_int(!FIXED_LENGTH & 0xff, false), "rset_ro");
        let writable = self.builder.int_compare(IntPredicate::EQ, read_only, i8_ty.const_zero(), "rset_writable");
        let count = self.builder.load(i32_ty, arr_ptr, "rset_rc").into_int_value();
        let plain = self.builder.int_compare(IntPredicate::SGE, count, i32_ty.const_zero(), "rset_plain");
        let fast = self.builder.and(writable, plain, "rset_fast");
        self.builder.conditional_branch(fast, store_bb, slow_bb);

        self.builder.position_at_end(store_bb);
        self.emit_rc_retain_inline(record_ptr);
        let data_ptr = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(DATA, false)], "rset_data_p") };
        let data = self.builder.load(ptr_ty, data_ptr, "rset_data").into_pointer_value();
        let slot = unsafe { self.builder.gep(ptr_ty, data, &[idx], "rset_slot") };
        let old = self.builder.load(ptr_ty, slot, "rset_old").into_pointer_value();
        self.builder.store(slot, record_ptr);
        self.emit_sealed_release_inline(old, fields);
        self.builder.unconditional_branch(cont_bb);

        self.builder.position_at_end(slow_bb);
        self.builder.call(set_fn, &[arr.into(), idx.into(), record.into()], "");
        self.builder.unconditional_branch(cont_bb);
        self.builder.position_at_end(cont_bb);
    }

    /// `arr[i] = flag` on a `Boolean[]`. Stored inline where `lin_array_set` would do no more than that:
    /// a list neither immortal (a module value, frozen or shared between threads) nor a read-only copy,
    /// an index in bounds and, for tagged slots, no declared element shape and a slot that owns nothing.
    /// Anything else goes to the runtime.
    pub(crate) fn bool_array_set(&mut self, arr: BasicValueEnum<'ctx>, idx: inkwell::values::IntValue<'ctx>, value: BasicValueEnum<'ctx>) {
        // `LinArray` header offsets, held to the runtime's layout by its own assertions.
        const ELEM_TAG: u64 = 4;
        const READ_ONLY: u64 = 7;
        const DATA: u64 = 24;
        const SHAPE: u64 = 48;
        const SLOT_SIZE: u64 = 16;
        const SLOT_PAYLOAD: u64 = 8;
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let (i8_ty, i32_ty, i64_ty) = (self.context.i8_type(), self.context.i32_type(), self.context.i64_type());
        let arr_ptr = arr.into_pointer_value();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let plain_bb = self.context.append_basic_block(llvm_fn, "bset_plain");
        let shaped_bb = self.context.append_basic_block(llvm_fn, "bset_shaped");
        let slot_bb = self.context.append_basic_block(llvm_fn, "bset_slot");
        let store_bb = self.context.append_basic_block(llvm_fn, "bset_store");
        let slow_bb = self.context.append_basic_block(llvm_fn, "bset_slow");
        let done_bb = self.context.append_basic_block(llvm_fn, "bset_done");
        let field = |cg: &mut Self, at: u64| unsafe { cg.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(at, false)], "bset_p") };

        // Every block of a loop that writes bytes must leave the headers alone, so that LICM can hold
        // them: the byte path is a flat list's, whose faults do not return, and the writes and the
        // call of the tagged path carry the slot tag.
        let tag_p = field(self, ELEM_TAG);
        let tag = self.builder.load(i8_ty, tag_p, "bset_etag");
        self.tbaa_tag_hdr(tag);
        // Where a `Boolean[]` may be frozen, one compare of the header word asks both that the list holds
        // bytes and that no mark is set on it. A list of bytes with a mark is told apart below.
        let frozen = self.may_write_frozen_list();
        self.verify_never_frozen(arr_ptr, 8);
        let bytes = if frozen {
            let word = self.builder.load(i32_ty, tag_p, "bset_header");
            self.tbaa_tag_hdr(word);
            self.builder.int_compare(IntPredicate::EQ, word.into_int_value(), i32_ty.const_int(u64::from(TAG_BOOL), false), "bset_bytes")
        } else {
            self.builder.int_compare(IntPredicate::EQ, tag.into_int_value(), i8_ty.const_int(u64::from(TAG_BOOL), false), "bset_bytes")
        };
        let byte_bb = self.context.append_basic_block(llvm_fn, "bset_byte");
        let other_bb = self.context.append_basic_block(llvm_fn, "bset_other");
        let form = self.builder.conditional_branch(bytes, byte_bb, other_bb);
        self.set_branch_weights(form, 2000, 1);

        self.builder.position_at_end(byte_bb);
        let byte = self.builder.int_z_extend(value.into_int_value(), i8_ty, "bset_flag");
        if self.copied_records.may_copy_flat_lists() && !frozen {
            self.emit_read_only_list_check(arr_ptr);
        }
        self.flat_store(arr, idx, byte.into(), &Type::UInt8, false, false);
        self.builder.unconditional_branch(done_bb);

        self.builder.position_at_end(other_bb);
        if frozen {
            let marked_bb = self.context.append_basic_block(llvm_fn, "bset_marked");
            let tagged_bb = self.context.append_basic_block(llvm_fn, "bset_unmarked");
            let held = self.builder.int_compare(IntPredicate::EQ, tag.into_int_value(), i8_ty.const_int(u64::from(TAG_BOOL), false), "bset_held");
            self.builder.conditional_branch(held, marked_bb, tagged_bb);
            self.builder.position_at_end(marked_bb);
            self.emit_read_only_list_check(arr_ptr);
            self.builder.unconditional_branch(byte_bb);
            self.builder.position_at_end(tagged_bb);
        }
        let rc = self.builder.load(i32_ty, arr_ptr, "bset_rc").into_int_value();
        let flag_p = field(self, READ_ONLY);
        let flag = self.builder.load(i8_ty, flag_p, "bset_ro").into_int_value();
        let len = self.array_len_inline(arr);
        let counted = self.builder.int_compare(IntPredicate::SGE, rc, i32_ty.const_zero(), "bset_counted");
        let writable = self.builder.int_compare(IntPredicate::EQ, flag, i8_ty.const_zero(), "bset_writable");
        let at_u = self.unsigned_index(idx);
        let bound = self.index_bound(idx, len);
        let inside = self.builder.int_compare(IntPredicate::ULT, at_u, bound, "bset_inside");
        let tagged = self.builder.int_compare(IntPredicate::EQ, tag.into_int_value(), i8_ty.const_int(0xFF, false), "bset_tagged");
        let ok = self.builder.and(counted, writable, "bset_ok");
        let ok = self.builder.and(ok, inside, "bset_ok_inside");
        let plain = self.builder.and(ok, tagged, "bset_plain_list");
        self.builder.conditional_branch(plain, plain_bb, slow_bb);

        // The `SHAPE` word is the element shape only in a tagged list.
        self.builder.position_at_end(plain_bb);
        let shape_p = field(self, SHAPE);
        let shape = self.builder.load(ptr_ty, shape_p, "bset_shape").into_pointer_value();
        let shapeless = self.builder.build_is_null(shape, "bset_shapeless").unwrap();
        self.builder.conditional_branch(shapeless, slot_bb, shaped_bb);

        // A list once viewed as `AnyVal` has a shape; a flag is stored as it is where that accepts one.
        self.builder.position_at_end(shaped_bb);
        let accepts = self.builder.load(i32_ty, shape, "bset_accepts").into_int_value();
        let bit = self.builder.and(accepts, i32_ty.const_int(u64::from(lin_common::shape::BOOL), false), "bset_bit");
        let takes = self.builder.int_compare(IntPredicate::NE, bit, i32_ty.const_zero(), "bset_takes");
        self.builder.conditional_branch(takes, slot_bb, slow_bb);

        self.builder.position_at_end(slot_bb);
        let data_p = field(self, DATA);
        let data = self.builder.load(ptr_ty, data_p, "bset_data").into_pointer_value();
        let at = self.builder.int_mul(idx, i64_ty.const_int(SLOT_SIZE, false), "bset_at");
        let slot = unsafe { self.builder.gep(i8_ty, data, &[at], "bset_elem") };
        let old = self.builder.load(i8_ty, slot, "bset_old").into_int_value();
        let null = self.builder.int_compare(IntPredicate::EQ, old, i8_ty.const_int(lin_common::tags::TAG_NULL as u64, false), "bset_null");
        let boolean = self.builder.int_compare(IntPredicate::EQ, old, i8_ty.const_int(lin_common::tags::TAG_BOOL as u64, false), "bset_bool");
        let owns_nothing = self.builder.or(null, boolean, "bset_scalar");
        self.builder.conditional_branch(owns_nothing, store_bb, slow_bb);

        self.builder.position_at_end(store_bb);
        let store = self.builder.store(slot, i64_ty.const_int(lin_common::tags::TAG_BOOL as u64, false));
        let _ = store.set_metadata(self.tbaa.slot, self.tbaa.kind_id);
        let payload_p = unsafe { self.builder.gep(i8_ty, slot, &[i64_ty.const_int(SLOT_PAYLOAD, false)], "bset_payload_p") };
        let payload = self.builder.int_z_extend(value.into_int_value(), i64_ty, "bset_payload");
        let store = self.builder.store(payload_p, payload);
        let _ = store.set_metadata(self.tbaa.slot, self.tbaa.kind_id);
        self.builder.unconditional_branch(done_bb);

        self.builder.position_at_end(slow_bb);
        self.emit_array_write_bounds_check(arr, idx);
        let set = self.get_or_declare_fn("lin_flag_slot_set",
            self.context.void_type().fn_type(&[ptr_ty.into(), i64_ty.into(), i8_ty.into()], false));
        let flag = self.builder.int_z_extend(value.into_int_value(), i8_ty, "bset_value");
        let call = self.builder.call(set, &[arr.into(), idx.into(), flag.into()], "");
        // It writes no list header (see the runtime function). An `invoke` takes no tag.
        if let Some(call) = call.try_as_basic_value().instruction()
            .filter(|c| c.get_opcode() == inkwell::values::InstructionOpcode::Call)
        {
            let _ = call.set_metadata(self.tbaa.slot, self.tbaa.kind_id);
        }
        self.builder.unconditional_branch(done_bb);
        self.builder.position_at_end(done_bb);
    }

    pub(crate) fn emit_array_set(&mut self, arr_ptr: BasicValueEnum<'ctx>, idx_i64: inkwell::values::IntValue<'ctx>, value: BasicValueEnum<'ctx>, val_ty: &Type) {
        self.emit_array_write_bounds_check(arr_ptr, idx_i64);
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let i8_ty = self.context.i8_type();
        let void_ty = self.context.void_type();
        // A SEALED-repr record value (`{id:String, dep:Int32, …}`) being set into a TAGGED `Object[]`
        // is a PACKED struct pointer, NOT a boxed LinMap. `build_tagged_val_alloca` would tag it
        // TAG_RECORD with the raw struct pointer as payload — the runtime then reads the packed bytes
        // as a LinMap header on read-back (heap-buffer-overflow / misaligned deref). Materialize it
        // to a fresh LinMap first (heap fields retained into the new map), then store that pointer
        // under TAG_MAP — the SAME representation `tagged_array_push_value` stores for the
        // `push$Object` case. The materialized map is a fresh +1 whose reference moves into the
        // array slot (`lin_array_set` raw-copies the 16-byte TaggedVal without an inner retain for a
        // tagged array), so it is NOT released here; the source struct keeps its own ownership (the IR
        // `ArraySetDyn` transfer leaves it owned, released at scope exit, dropping its heap fields).
        // Without this, `set(boxedSealedArr, i, {…})` crashed (ASan heap-buffer-overflow); the
        // boxed-array set is the index-set analogue of the boxed-array push fix.
        if let Type::Object { .. } = val_ty {
            if let Some(fields) = Self::sealed_fields(val_ty).cloned() {
                let obj = self.sealed_materialize_to_map(value, &fields);
                let tag = i8_ty.const_int(Self::type_tag(val_ty) as u64, false);
                // Hoist to entry block: TaggedVal is a fixed 16-byte scratch slot; emitting it
                // at the call site (potentially inside a fused loop body) would leak one stack
                // slot per iteration — same class as the flatMap stack-overflow fix.
                let tv_ty = self.context.struct_type(
                    &[i8_ty.into(), i8_ty.array_type(7).into(), i64_ty.into()], false);
                let cell = self.entry_alloca(tv_ty, "set_tv");
                let tag_ptr = self.builder.struct_gep(tv_ty, cell, 0, "set_tv_tag");
                self.builder.store(tag_ptr, tag);
                let pay_ptr = self.builder.struct_gep(tv_ty, cell, 2, "set_tv_pay");
                let pay = self.builder.ptr_to_int(obj.into_pointer_value(), i64_ty, "set_tv_payi");
                self.builder.store(pay_ptr, pay);
                let set_fn = self.get_or_declare_fn("lin_array_set",
                    void_ty.fn_type(&[ptr_ty.into(), i64_ty.into(), ptr_ty.into()], false));
                self.builder.call(set_fn, &[arr_ptr.into(), idx_i64.into(), cell.into()], "");
                return;
            }
        }
        let elem_tagged: BasicValueEnum<'ctx> = if Self::is_union_type(val_ty) {
            value
        } else {
            self.build_tagged_val_alloca(&value, val_ty).into()
        };
        let set_fn = self.get_or_declare_fn("lin_array_set",
            void_ty.fn_type(&[ptr_ty.into(), i64_ty.into(), ptr_ty.into()], false));
        self.builder.call(set_fn, &[arr_ptr.into(), idx_i64.into(), elem_tagged.into()], "");
    }

    /// Project an AnyVal/union/`Object[]` source into a sealed-record array, ALWAYS returning a FRESH
    /// +1-OWNED packed buffer that the caller transfers ownership of (into a function return of
    /// `: T[]`, a sealed-record field it owns, a match-arm slot, etc.). Two paths, dispatched on the
    /// runtime `elem_tag` (byte 4): a KEEP-PACKED fast path when the unboxed source is ALREADY a
    /// packed 0xFE (inline) / 0xFD (pointer-backed) buffer — RETAIN it by pointer (O(1)), no
    /// element rebuild; otherwise (a genuinely-boxed `Object[]`, e.g. a `fromJson` result) fall to
    /// the element-wise rebuild, which is already +1.
    ///
    /// This always-owned contract replaced an earlier borrowing variant (which returned the
    /// keep-packed buffer verbatim with no retain). The borrow was wrong for an OWNING consumer — a
    /// function return of `: T[]` whose body is a union box (e.g. `f(): T[] => xs.flatMap(…).reduce(
    /// seed, …)`, where `reduce` over an empty array returns the boxed seed) had the returned array
    /// alias a value that scope-exit then double-released → freed-before-return → corrupt header
    /// (the bug#2 journey corruption). For a borrowing consumer the redundant retain pairs with that
    /// site's own scope-exit Release and the `rc_elide` pass cancels them (RSS-flat over millions of
    /// narrowings), so a single always-owned method serves both.
    pub(crate) fn sealed_array_project_owned(&mut self, src: BasicValueEnum<'ctx>, src_ty: &Type, arr_ty: &Type, strict: bool) -> BasicValueEnum<'ctx> {
        self.sealed_array_project(src, src_ty, arr_ty, strict, false)
    }

    /// [`Self::sealed_array_project_owned`] for a source whose storage is the SAME value as the
    /// target, only not yet packed: a recursive record's `Array(Named(n))` field (a tagged 0xFF
    /// literal / `fromJson` buffer) crossing into a packed `n[]` slot. The rebuild converts the
    /// source array IN PLACE (`lin_array_adopt_contents`), so the param / alias and the field keep
    /// one buffer: a `push` / `set` / index write through either is visible through the other, and
    /// the next crossing is the O(1) keep-packed retain.
    pub(crate) fn sealed_array_project_aliased(&mut self, src: BasicValueEnum<'ctx>, src_ty: &Type, arr_ty: &Type, strict: bool) -> BasicValueEnum<'ctx> {
        self.sealed_array_project(src, src_ty, arr_ty, strict, true)
    }

    fn sealed_array_project(&mut self, src: BasicValueEnum<'ctx>, src_ty: &Type, arr_ty: &Type, strict: bool, in_place: bool) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i64_ty = self.context.i64_type();
        if Self::sealed_array_elem(arr_ty).is_none() {
            return ptr_ty.const_null().into();
        }
        let src_raw = if Self::is_union_type(src_ty) {
            self.builder.call(self.rt.unbox_ptr, &[src.into()], "sarrpo_unbox").try_as_basic_value().unwrap_basic()
        } else { src };
        let i8_ty = self.context.i8_type();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let tag_ptr = unsafe {
            self.builder.gep(i8_ty, src_raw.into_pointer_value(), &[i64_ty.const_int(4, false)], "sarrpo_tagp")
        };
        let etag = self.builder.load(i8_ty, tag_ptr, "sarrpo_etag").into_int_value();
        // Accept BOTH 0xFE (old inline-packed) and 0xFD (Stage-1 pointer-backed) as "already sealed".
        // A 0xFD array is shared-ownership: retain transfers the caller's +1 into the struct slot.
        // A 0xFE array is similarly: retain the buffer pointer for the struct slot.
        // Only a genuinely-tagged 0xFF array (or other) needs a rebuild.
        let is_fe = self.builder.int_compare(IntPredicate::EQ, etag, i8_ty.const_int(0xFE, false), "sarrpo_isfe");
        let is_fd = self.builder.int_compare(IntPredicate::EQ, etag, i8_ty.const_int(0xFD, false), "sarrpo_isfd");
        let is_packed = self.builder.or(is_fe, is_fd, "sarrpo_ispk");
        let kp_b = self.context.append_basic_block(llvm_fn, "sarrpo_kp");
        let rebuild_b = self.context.append_basic_block(llvm_fn, "sarrpo_rebuild");
        let merge_b = self.context.append_basic_block(llvm_fn, "sarrpo_merge");
        // A packed array of another layout (an `Acc[]` passed to a `{ balance }[] | Null`, or one an
        // `AnyVal` holds) is not the target: it is rebuilt like any other source. An in-place
        // crossing only ever meets its own element type, and must never rewrite a caller's array.
        // No static types relate a checked `AnyVal`'s records to the target's.
        let checked_any = strict && self.coercing_checked_anyval && src_ty.is_any_val();
        if !in_place || checked_any {
            let elem = Self::sealed_array_elem(arr_ty).expect("checked above").clone();
            let expected = self.sealed_named_descriptor(&elem);
            let same_b = self.context.append_basic_block(llvm_fn, "sarrpo_same");
            let other_b = self.context.append_basic_block(llvm_fn, "sarrpo_other");
            self.builder.conditional_branch(is_packed, same_b, rebuild_b);
            // The target's own descriptor, the common case, needs no call.
            self.builder.position_at_end(same_b);
            let named_p = unsafe {
                self.builder.gep(i8_ty, src_raw.into_pointer_value(), &[i64_ty.const_int(48, false)], "sarrpo_namedp")
            };
            let named = self.builder.load(ptr_ty, named_p, "sarrpo_named").into_pointer_value();
            let named = self.builder.ptr_to_int(named, i64_ty, "sarrpo_named_i");
            let expected_i = self.builder.ptr_to_int(expected, i64_ty, "sarrpo_expected_i");
            let same = self.builder.int_compare(IntPredicate::EQ, named, expected_i, "sarrpo_issame");
            self.builder.conditional_branch(same, kp_b, other_b);
            self.builder.position_at_end(other_b);
            let holds_fn = self.get_or_declare_fn("lin_packed_array_holds", i8_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), i8_ty.into()], false));
            let typed = i8_ty.const_int(u64::from(!checked_any), false);
            let holds = self.builder.call(holds_fn, &[src_raw.into(), expected.into(), typed.into()], "sarrpo_holds")
                .try_as_basic_value().unwrap_basic().into_int_value();
            let holds = self.builder.int_compare(IntPredicate::NE, holds, i8_ty.const_zero(), "sarrpo_held");
            self.builder.conditional_branch(holds, kp_b, rebuild_b);
        } else {
            self.builder.conditional_branch(is_packed, kp_b, rebuild_b);
        }
        // Keep-packed: the unboxed 0xFE/0xFD buffer is shared with the source. To TRANSFER a +1 into
        // the owning struct, RETAIN it (so the struct's later release is balanced against the source's
        // own release) — the borrowing variant this replaced returned it verbatim with no retain.
        self.builder.position_at_end(kp_b);
        self.emit_rc_retain_inline(src_raw.into_pointer_value());
        let kp_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_b);
        // Rebuild: a genuinely-boxed `Object[]` (e.g. an AnyVal literal field) → element-wise rebuild into
        // a fresh +1 pointer-backed (0xFD) buffer.
        self.builder.position_at_end(rebuild_b);
        let mut rebuilt = self.sealed_array_rebuild_from_boxed(src_raw, arr_ty, strict);
        if in_place {
            rebuilt = self.builder.call(self.rt.array_adopt_contents, &[src_raw.into(), rebuilt.into()], "sarrpo_adopt")
                .try_as_basic_value().unwrap_basic();
        }
        let rebuild_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_b);
        self.builder.position_at_end(merge_b);
        let phi = self.builder.phi(ptr_ty, "sarrpo_phi");
        phi.add_incoming(&[(&src_raw, kp_exit), (&rebuilt, rebuild_exit)]);
        phi.as_basic_value()
    }

    /// Allocate an empty pointer-backed record array, passing the static named and heap descriptors
    /// so the runtime never derives the heap descriptor per call.
    pub(crate) fn sealed_ptr_array_alloc(&mut self, cap: inkwell::values::IntValue<'ctx>, fields: &indexmap::IndexMap<String, Type>, name: &str) -> BasicValueEnum<'ctx> {
        let named_desc = self.sealed_named_descriptor(fields);
        let heap_desc = self.sealed_descriptor(fields);
        let elem_drop = self.sealed_array_drop_fn(fields).as_global_value().as_pointer_value();
        self.builder.call(self.rt.sealed_ptr_array_alloc_d, &[cap.into(), named_desc.into(), heap_desc.into(), elem_drop.into()], name)
            .try_as_basic_value().unwrap_basic()
    }

    /// Element-by-element rebuild of a sealed-record array from a genuinely-boxed `Object[]` source
    /// (each element a boxed `LinObject` projected into the sealed element layout). The cold path of
    /// `sealed_array_project_owned` — used only when the source is NOT already a sealed 0xFE/0xFD
    /// buffer (e.g. a `fromJson` result or a tagged literal). Split out so the keep-packed fast path
    /// is the common case. Stage 1: output is a 0xFD pointer-backed array.
    /// A list rebuilt from a read-only copy is one too: its writes would not reach the original
    /// either. Nothing is emitted in a program that makes no copy.
    pub(crate) fn inherit_read_only(&mut self, source: BasicValueEnum<'ctx>, out: BasicValueEnum<'ctx>) {
        if self.copied_records.is_empty() || !source.is_pointer_value() {
            return;
        }
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let mark = self.get_or_declare_fn("lin_array_inherit_mark",
            self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        self.builder.call(mark, &[source.into(), out.into()], "");
    }

    pub(crate) fn sealed_array_rebuild_from_boxed(&mut self, src_raw: BasicValueEnum<'ctx>, arr_ty: &Type, strict: bool) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let fields = match Self::sealed_array_elem(arr_ty) {
            Some(f) => f.clone(),
            None => return ptr_ty.const_null().into(),
        };
        let len = self.array_len_inline(src_raw);
        // Fast path: a tagged array whose elements are all `TAG_RECORD` boxes of this very record
        // type is re-viewed as a pointer-backed array (pointers copied + retained), with no
        // per-element box or projection.
        let named_desc = self.sealed_named_descriptor(&fields);
        let heap_desc = self.sealed_descriptor(&fields);
        let alias_fn = self.get_or_declare_fn("lin_sealed_ptr_array_from_tagged_records",
            ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), ptr_ty.into()], false));
        let aliased = self.builder.call(alias_fn, &[src_raw.into(), named_desc.into(), heap_desc.into()], "sarrp_alias")
            .try_as_basic_value().unwrap_basic().into_pointer_value();
        let llvm_fn0 = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let alias_hit = self.context.append_basic_block(llvm_fn0, "sarrp_alias_hit");
        let slow_b = self.context.append_basic_block(llvm_fn0, "sarrp_slow");
        let join_b = self.context.append_basic_block(llvm_fn0, "sarrp_join");
        let aliased_i = self.builder.ptr_to_int(aliased, i64_ty, "sarrp_alias_i");
        let alias_null = self.builder.int_compare(IntPredicate::EQ, aliased_i, i64_ty.const_zero(), "sarrp_alias_null");
        self.builder.conditional_branch(alias_null, slow_b, alias_hit);
        self.builder.position_at_end(alias_hit);
        self.builder.unconditional_branch(join_b);
        self.builder.position_at_end(slow_b);
        // Stage 1: out = lin_sealed_ptr_array_alloc_d(len, named_desc, heap_desc) — produces a 0xFD pointer-backed array.
        let out = self.sealed_ptr_array_alloc(len, &fields, "sarrp_out");
        // Push each projected struct via lin_sealed_ptr_array_push (retains the struct pointer).
        let push_fn = self.get_or_declare_fn("lin_sealed_ptr_array_push",
            self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        let get_tagged = self.get_or_declare_fn("lin_array_get_tagged", ptr_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
        // Loop i in [0, len): proj = project(boxed src[i]); push proj (retaining the struct pointer).
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let head = self.context.append_basic_block(llvm_fn, "sarrp_head");
        let body = self.context.append_basic_block(llvm_fn, "sarrp_body");
        let done = self.context.append_basic_block(llvm_fn, "sarrp_done");
        let idx_slot = self.entry_alloca(i64_ty, "sarrp_i");
        self.builder.store(idx_slot, i64_ty.const_zero());
        self.builder.unconditional_branch(head);
        self.builder.position_at_end(head);
        let i = self.builder.load(i64_ty, idx_slot, "sarrp_iv").into_int_value();
        let cond = self.builder.int_compare(IntPredicate::SLT, i, len, "sarrp_cond");
        self.builder.conditional_branch(cond, body, done);
        self.builder.position_at_end(body);
        let elem_box = self.builder.call(get_tagged, &[src_raw.into(), i.into()], "sarrp_get").try_as_basic_value().unwrap_basic();
        if strict {
            let tag_ok_b = self.context.append_basic_block(llvm_fn, "sarrp_tagchk");
            let bad_b = self.context.append_basic_block(llvm_fn, "sarrp_bad");
            let proj_b = self.context.append_basic_block(llvm_fn, "sarrp_proj");
            let nn = self.builder.build_is_not_null(elem_box.into_pointer_value(), "sarrp_nn").unwrap();
            self.builder.conditional_branch(nn, tag_ok_b, bad_b);
            self.builder.position_at_end(tag_ok_b);
            let i8_ty = self.context.i8_type();
            let etag = self.builder.load(i8_ty, elem_box.into_pointer_value(), "sarrp_etag").into_int_value();
            let is_map = self.builder.int_compare(IntPredicate::EQ, etag, i8_ty.const_int(lin_common::tags::TAG_MAP as u64, false), "sarrp_ismap");
            let is_rec = self.builder.int_compare(IntPredicate::EQ, etag, i8_ty.const_int(lin_common::tags::TAG_RECORD as u64, false), "sarrp_isrec");
            let is_sum = self.builder.int_compare(IntPredicate::EQ, etag, i8_ty.const_int(lin_common::tags::TAG_SUMNODE as u64, false), "sarrp_issum");
            let ok = self.builder.or(is_map, is_rec, "sarrp_ok0");
            let ok = self.builder.or(ok, is_sum, "sarrp_ok");
            self.builder.conditional_branch(ok, proj_b, bad_b);
            self.builder.position_at_end(bad_b);
            self.builder.call(self.rt.sealed_array_elem_fault, &[out.into(), elem_box.into()], "");
            self.builder.unreachable();
            self.builder.position_at_end(proj_b);
        }
        // Project the boxed element into the element record's struct layout.
        // Source layout == target layout (rebuilding same element type), so pass hint for
        // const-offset GEP reads in the TAG_RECORD arm (no descriptor walk).
        let fields_ref = &fields;
        let proj = self.sealed_project_from_hint(elem_box, &Type::TypeVar(u32::MAX), &fields, Some(fields_ref));
        // push retains the struct (+1), so struct rc: 1 (from sealed_project_from) → 2 after push.
        self.builder.call(push_fn, &[out.into(), proj.into()], "");
        // Release our alloc ref to the projected struct (push holds it now).
        self.emit_sealed_release(proj, &fields);
        if elem_box.is_pointer_value() {
            self.builder.call(self.rt.tagged_release, &[elem_box.into()], "");
        }
        let next = self.builder.int_add(i, i64_ty.const_int(1, false), "sarrp_next");
        self.builder.store(idx_slot, next);
        self.builder.unconditional_branch(head);
        self.builder.position_at_end(done);
        let slow_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(join_b);
        self.builder.position_at_end(join_b);
        let phi = self.builder.phi(ptr_ty, "sarrp_phi");
        phi.add_incoming(&[(&aliased, alias_hit), (&out, slow_exit)]);
        self.inherit_read_only(src_raw, phi.as_basic_value());
        phi.as_basic_value()
    }

    /// Materialize a whole SEALED-RECORD ARRAY into a tagged `Object[]` `LinArray*` (the AnyVal view).
    /// Dispatches at runtime on `elem_tag`: 0xFE (inline Phase-2) OR 0xFD (pointer-backed Stage-1).
    /// The returned tagged array is fresh +1 owned.
    pub(crate) fn sealed_array_to_tagged(&mut self, arr: BasicValueEnum<'ctx>, arr_ty: &Type) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        if Self::sealed_array_elem(arr_ty).is_none() {
            return arr;
        }
        // Dynamic dispatch: lin_sealed_any_to_tagged reads elem_tag and routes to 0xFE or 0xFD path.
        let to_tagged = self.get_or_declare_fn("lin_sealed_any_to_tagged",
            ptr_ty.fn_type(&[ptr_ty.into()], false));
        self.builder.call(to_tagged, &[arr.into()], "sarr_tagged")
            .try_as_basic_value().unwrap_basic()
    }

    /// [`Self::sealed_array_to_tagged`] for an array of OPEN records: each `TAG_RECORD` element of the
    /// fresh tagged copy is replaced by a `TAG_MAP` of its fields. A `TAG_RECORD` element read at an
    /// open type is unboxed into a fresh map on every read (`lin_union_force_to_map`), so a write
    /// through one (`a[0]["b"] = 7`) was made to a copy and lost (#507).
    pub(crate) fn sealed_array_to_map_array(&mut self, arr: BasicValueEnum<'ctx>, arr_ty: &Type) -> BasicValueEnum<'ctx> {
        let tagged = self.sealed_array_to_tagged(arr, arr_ty);
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let void_ty = self.context.void_type();
        // An already-tagged input comes back shared with its owner; the rewrite below must not
        // reach through to the owner's elements.
        let unshare = self.get_or_declare_fn("lin_tagged_array_unshare", ptr_ty.fn_type(&[ptr_ty.into()], false));
        let tagged = self.builder.call(unshare, &[tagged.into()], "smap_unshared").try_as_basic_value().unwrap_basic();
        let to_maps = self.get_or_declare_fn("lin_tagged_array_records_to_maps", void_ty.fn_type(&[ptr_ty.into()], false));
        self.builder.call(to_maps, &[tagged.into()], "");
        tagged
    }

    /// Load element `idx` of a packed sealed-record array as an owned (+1) sealed struct pointer.
    ///
    /// Dispatches on the runtime `elem_tag` (byte at arr+4):
    ///   - **0xFD pointer-backed** (common): load the 8-byte struct pointer from the data buffer
    ///     and retain it (+1 rc). The caller owns an independent +1 copy.
    ///   - **0xFE inline** (container-sourced arrays): get the element payload pointer, allocate a
    ///     fresh sealed struct, `memcpy` the payload into it, and retain heap fields.
    ///   - **0xFF dynamic tagged** (array round-tripped through a boxed container, e.g. stored in a
    ///     FixedArray tuple via `lin_sealed_any_to_tagged` → the Trip[] in GtfsData): each element
    ///     is a `LinArrayElem` (TAG_MAP + `*LinMap`). Call `lin_array_get_tagged` → owned TaggedVal,
    ///     then `sealed_project_from` (which calls `lin_union_force_to_map`) to produce a fresh
    ///     owned sealed struct. Release the temporary TaggedVal box after projection.
    ///
    /// Used for `arr[i]` as a whole value. The fused `arr[i].field` path uses
    /// `compile_ir_sealed_array_field_get`.
    pub(crate) fn sealed_array_materialize_elem(
        &mut self,
        arr: BasicValueEnum<'ctx>,
        idx: inkwell::values::IntValue<'ctx>,
        fields: &indexmap::IndexMap<String, Type>,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let i8_ty = self.context.i8_type();
        let arr_ptr = arr.into_pointer_value();

        // Read elem_tag at arr+4 and dispatch: 0xFE → fe_b, 0xFD → fd_b, else → dyn_b.
        let etag_p = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(4, false)], "smat_etag_p") };
        let etag = self.builder.load(i8_ty, etag_p, "smat_etag").into_int_value();
        let is_fe = self.builder.int_compare(IntPredicate::EQ, etag, i8_ty.const_int(0xFE, false), "smat_isfe");

        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        // A read straight into by-value storage copies the payload out of either form and takes no
        // reference (no struct is allocated for an inline element).
        let copy_into = match self.index_copy_into.take() {
            Some((layout, storage)) if matches!(&layout, lin_ir::repr::Layout::PackedStruct { fields: f } if Type::same_layout(f, fields)) => Some((layout, storage)),
            other => {
                self.index_copy_into = other;
                None
            }
        };
        let fe_b      = self.context.append_basic_block(llvm_fn, "smat_fe");
        let fd_check_b = self.context.append_basic_block(llvm_fn, "smat_fdck");
        let fd_b      = self.context.append_basic_block(llvm_fn, "smat_fd");
        let dyn_b     = self.context.append_basic_block(llvm_fn, "smat_dyn");
        let merge_b   = self.context.append_basic_block(llvm_fn, "smat_mrg");

        // Entry → fe_b if 0xFE, else fd_check_b.
        self.builder.conditional_branch(is_fe, fe_b, fd_check_b);

        // ── fd_check_b: check for 0xFD ────────────────────────────────────────────────────────────
        self.builder.position_at_end(fd_check_b);
        let is_fd = self.builder.int_compare(IntPredicate::EQ, etag, i8_ty.const_int(0xFD, false), "smat_isfd");
        self.builder.conditional_branch(is_fd, fd_b, dyn_b);

        // ── 0xFE branch: allocate a fresh standalone struct from the inline payload ──────────────
        self.builder.position_at_end(fe_b);
        let elem_ptr_fn = self.get_or_declare_fn("lin_sealed_array_elem_ptr",
            ptr_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
        let payload_ptr = self.builder.call(elem_ptr_fn, &[arr_ptr.into(), idx.into()], "smat_fe_pp")
            .try_as_basic_value().unwrap_basic().into_pointer_value();
        if let Some((layout, storage)) = &copy_into {
            let back = i64_ty.const_int(Self::SEALED_HEADER, false).const_neg();
            let base = unsafe { self.builder.gep(i8_ty, payload_ptr, &[back], "smat_fe_base") };
            let payload = self.copy_load(layout, base);
            self.copy_store(layout, *storage, &payload);
            self.builder.unconditional_branch(merge_b);
            self.builder.position_at_end(fd_b);
            let fd_len_p = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(8, false)], "smat_fd_lenp") };
            let fd_len = self.builder.load(i64_ty, fd_len_p, "smat_fd_len").into_int_value();
            let fd_actual = idx;
            let fd_oob = self.builder.int_compare(IntPredicate::UGE, fd_actual, fd_len, "smat_fd_oob");
            let fd_ok_b = self.context.append_basic_block(llvm_fn, "smat_fd_ok");
            let fd_oob_b = self.context.append_basic_block(llvm_fn, "smat_fd_oob");
            self.builder.conditional_branch(fd_oob, fd_oob_b, fd_ok_b);
            self.builder.position_at_end(fd_oob_b);
            let get_fn = self.get_or_declare_fn("lin_sealed_ptr_array_get_ptr", ptr_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
            self.builder.call(get_fn, &[arr_ptr.into(), idx.into()], "smat_fd_oobcall");
            self.builder.unreachable();
            self.builder.position_at_end(fd_ok_b);
            let fd_data_pp = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(24, false)], "smat_fd_dpp") };
            let fd_data = self.builder.load(ptr_ty, fd_data_pp, "smat_fd_data").into_pointer_value();
            let fd_slot_off = self.builder.int_mul(fd_actual, i64_ty.const_int(8, false), "smat_fd_soff");
            let fd_slot_p = unsafe { self.builder.gep(i8_ty, fd_data, &[fd_slot_off], "smat_fd_sp") };
            let sptr = self.builder.load(ptr_ty, fd_slot_p, "smat_fd_sptr").into_pointer_value();
            let payload = self.copy_load(layout, sptr);
            self.copy_store(layout, *storage, &payload);
            self.builder.unconditional_branch(merge_b);
            self.builder.position_at_end(dyn_b);
            self.builder.unreachable();
            self.builder.position_at_end(merge_b);
            return (*storage).into();
        }
        let struct_size = Self::sealed_struct_size(fields);
        let size_v = i64_ty.const_int(struct_size, false);
        let heap_desc = self.sealed_descriptor(fields);
        let named_desc = self.sealed_named_descriptor(fields);
        let alloc_fn = self.get_or_declare_fn("lin_sealed_alloc",
            ptr_ty.fn_type(&[i64_ty.into(), ptr_ty.into(), ptr_ty.into()], false));
        let fresh = self.builder.call(alloc_fn, &[size_v.into(), heap_desc.into(), named_desc.into()], "smat_fe_s")
            .try_as_basic_value().unwrap_basic().into_pointer_value();
        let stride = struct_size - Self::SEALED_HEADER;
        let dst_payload = unsafe { self.builder.gep(i8_ty, fresh, &[i64_ty.const_int(Self::SEALED_HEADER as u64, false)], "smat_fe_dp") };
        let memcpy_fn = self.get_or_declare_fn("memcpy",
            ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), i64_ty.into()], false));
        self.builder.call(memcpy_fn, &[dst_payload.into(), payload_ptr.into(), i64_ty.const_int(stride as u64, false).into()], "");
        // The copy of a frozen list's element is as frozen as the list.
        if self.copied_records.may_freeze_record(fields.keys()) {
            let i32_ty = self.context.i32_type();
            let flags_p = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(7, false)], "smat_fe_flags_p") };
            let flags = self.builder.load(i8_ty, flags_p, "smat_fe_flags").into_int_value();
            let bit = self.builder.and(flags, i8_ty.const_int(8, false), "smat_fe_frozen_bit");
            let frozen = self.builder.int_compare(IntPredicate::NE, bit, i8_ty.const_zero(), "smat_fe_frozen");
            let marked = self.builder.select(frozen, i32_ty.const_int(struct_size | 0x9000_0000, false), i32_ty.const_int(struct_size, false), "smat_fe_size");
            let size_p = unsafe { self.builder.gep(i8_ty, fresh, &[i64_ty.const_int(4, false)], "smat_fe_size_p") };
            self.builder.store(size_p, marked);
        }
        let retain_fn = self.get_or_declare_fn("retain_sealed_payload_fields",
            self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        // Immortal early-out: if the source array is frozen (refcount >= IMMORTAL_RC), frozen()
        // guarantees all element heap-field payloads are also immortal, so every per-field retain
        // inside retain_sealed_payload_fields would be a no-op. Skip the call entirely.
        let i32_ty = self.context.i32_type();
        let arr_rc = self.builder.load(i32_ty, arr_ptr, "smat_fe_rc").into_int_value();
        let immortal_val = i32_ty.const_int(0x8000_0000u64, false);
        let arr_is_immortal = self.builder.int_compare(IntPredicate::EQ, arr_rc, immortal_val, "smat_fe_imm");
        let retain_bb = self.context.append_basic_block(llvm_fn, "smat_fe_ret");
        let after_retain_bb = self.context.append_basic_block(llvm_fn, "smat_fe_noret");
        self.builder.conditional_branch(arr_is_immortal, after_retain_bb, retain_bb);
        self.builder.position_at_end(retain_bb);
        self.builder.call(retain_fn, &[dst_payload.into(), heap_desc.into()], "");
        self.builder.unconditional_branch(after_retain_bb);
        self.builder.position_at_end(after_retain_bb);
        let fe_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_b);

        // ── 0xFD branch: inline bounds-check + pointer-spine load + retain ───────────────────────
        // Inlined equivalent of lin_sealed_ptr_array_get_ptr (eliminates the call overhead on the
        // hot routeTrips[i] path — ~7% RANGE self-time at profile). LinArray layout: len u64 @ 8,
        // data ptr @ 24. Spine is an array of 8-byte struct pointers: data[actual] is the Trip ptr.
        self.builder.position_at_end(fd_b);
        // len @ arr+8 (already loaded for the fe_b etag dispatch above, but in a different block —
        // re-load here; LLVM CSE will hoist it).
        let fd_len_p = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(8, false)], "smat_fd_lenp") };
        let fd_len = self.builder.load(i64_ty, fd_len_p, "smat_fd_len").into_int_value();
        let fd_actual = idx;
        // OOB cold path: delegate to the runtime for the fault message (same as 0xFE path above).
        let fd_oob = self.builder.int_compare(IntPredicate::UGE, fd_actual, fd_len, "smat_fd_oob");
        let fd_ok_b  = self.context.append_basic_block(llvm_fn, "smat_fd_ok");
        let fd_oob_b = self.context.append_basic_block(llvm_fn, "smat_fd_oob");
        self.builder.conditional_branch(fd_oob, fd_oob_b, fd_ok_b);
        self.builder.position_at_end(fd_oob_b);
        let get_fn = self.get_or_declare_fn("lin_sealed_ptr_array_get_ptr",
            ptr_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
        self.builder.call(get_fn, &[arr_ptr.into(), idx.into()], "smat_fd_oobcall");
        self.builder.unreachable();
        // Fast (in-bounds) path: load the struct pointer from data[actual * 8].
        self.builder.position_at_end(fd_ok_b);
        let fd_data_pp = unsafe { self.builder.gep(i8_ty, arr_ptr, &[i64_ty.const_int(24, false)], "smat_fd_dpp") };
        let fd_data = self.builder.load(ptr_ty, fd_data_pp, "smat_fd_data").into_pointer_value();
        let fd_slot_off = self.builder.int_mul(fd_actual, i64_ty.const_int(8, false), "smat_fd_soff");
        let fd_slot_p = unsafe { self.builder.gep(i8_ty, fd_data, &[fd_slot_off], "smat_fd_sp") };
        let sptr = self.builder.load(ptr_ty, fd_slot_p, "smat_fd_sptr");
        let borrow = std::mem::take(&mut self.borrow_record);
        if !borrow {
            self.emit_rc_retain_inline(sptr.into_pointer_value());
        }
        let fd_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_b);

        // ── dyn branch: statically unreachable for a sealed array ─────────────────────────────────
        // `sealed_array_materialize_elem` is called ONLY when the object repr is
        // `Packed(PackedSealedArray)`, which is established at IR-lowering time for statically-typed
        // sealed-record arrays. For such arrays the runtime elem_tag is ALWAYS 0xFE (inline) or 0xFD
        // (pointer-backed) — any other tag would mean a type-system violation. Emit `unreachable` to
        // let LLVM DCE the block. Do NOT branch to merge_b so it is NOT a phi predecessor.
        self.builder.position_at_end(dyn_b);
        self.builder.unreachable();

        // ── Merge ──────────────────────────────────────────────────────────────────────────────────
        self.builder.position_at_end(merge_b);
        let phi = self.builder.phi(ptr_ty, "smat_phi");
        let fresh_bv: BasicValueEnum<'ctx> = fresh.into();
        phi.add_incoming(&[(&fresh_bv, fe_exit), (&sptr, fd_exit)]);
        if borrow {
            let owned = self.builder.phi(ptr_ty, "smat_owned");
            owned.add_incoming(&[(&fresh_bv, fe_exit), (&ptr_ty.const_null(), fd_exit)]);
            self.record_owner = Some(owned.as_basic_value());
        }
        phi.as_basic_value()
    }
}
