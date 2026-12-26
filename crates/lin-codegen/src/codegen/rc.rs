use super::builder_ext::BuilderExt;
use inkwell::values::{BasicValueEnum, FunctionValue, PointerValue};
use inkwell::IntPredicate;

use lin_check::types::Type;
use lin_ir::repr::Repr;
use super::Codegen;
use super::types::{FieldSlot, PtrSlot};

// IMMORTAL_RC sentinel — mirrors `lin_runtime::string::IMMORTAL_RC = 0x8000_0000`.
// Kept in lockstep: any change to the runtime constant requires a matching change here.
pub(crate) const IMMORTAL_RC: u32 = 0x8000_0000;
// SHARED_FLAG — mirrors `lin_runtime::string::SHARED_FLAG`: a refcount at or above it belongs to a value
// reachable from every thread (atomic count) or to an immortal one; both leave the inline fast path.
pub(crate) const SHARED_FLAG: u32 = 0xC000_0000;

/// What the out-of-line path of an inline refcount sequence does for a count at or above `SHARED_FLAG`.
#[derive(Clone, Copy)]
pub(crate) enum SharedSlow<'ctx> {
    Retain,
    SealedRelease(Option<inkwell::values::IntValue<'ctx>>),
    SumNodeRelease(Option<inkwell::values::IntValue<'ctx>>),
    StringRelease,
}

use lin_common::tags::MAX_DROP_DEPTH;

/// The cleanup block of the instructions that unwind while holding the same references: it releases them and
/// resumes the unwind. `used` is set when some `invoke` was routed to it; an unused block is deleted.
pub(crate) struct UnwindPad<'ctx> {
    pub key: Vec<(usize, u32, bool, Option<bool>)>,
    pub block: inkwell::basic_block::BasicBlock<'ctx>,
    pub used: std::rc::Rc<std::cell::Cell<bool>>,
    pub items: Vec<UnwindItem<'ctx>>,
}

/// One reference-holding value a cleanup block drops: released `count` times, or, for `shell`, only its box freed.
#[derive(Clone)]
pub(crate) struct UnwindItem<'ctx> {
    pub val: BasicValueEnum<'ctx>,
    /// Release by calling this function on `val` (a value codegen itself holds, with no IR temp).
    pub release_fn: Option<FunctionValue<'ctx>>,
    pub ty: Type,
    pub repr: Repr,
    pub count: u32,
    pub shell: bool,
    /// A cell the frame made and has not freed (`Some(stack)`; `ty` is its contents): released as `FreeCell` does.
    pub cell: Option<bool>,
}

impl<'ctx> Codegen<'ctx> {
    /// Fill the cleanup blocks of one function: each releases what its instructions hold, then resumes the
    /// unwind to the async boundary that catches it. Blocks no `invoke` unwinds to are removed.
    pub(crate) fn emit_unwind_pads(
        &mut self,
        llvm_fn: FunctionValue<'ctx>,
        func: &lin_ir::ir::LinFunction,
        pads: Vec<UnwindPad<'ctx>>,
        tco_owns: &[Option<PointerValue<'ctx>>],
        param_allocs: &[PointerValue<'ctx>],
    ) {
        super::builder_ext::set_unwind_site(None);
        let mut any = false;
        for pad in pads {
            if !pad.used.get() {
                let _ = unsafe { pad.block.delete() };
                continue;
            }
            any = true;
            if let Some(last) = llvm_fn.get_last_basic_block() {
                if last != pad.block {
                    let _ = pad.block.move_after(last);
                }
            }
            self.builder.position_at_end(pad.block);
            self.set_fallback_debug_location(func.id);
            let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
            let lp_ty = self.context.struct_type(&[ptr_ty.into(), self.context.i32_type().into()], false);
            let personality = self.eh_personality();
            let lp = self.builder.build_landing_pad(lp_ty, personality, &[], true, "unwind_lp").unwrap();
            self.outline_releases = true;
            for item in &pad.items {
                if let Some(stack) = item.cell {
                    if stack {
                        if Self::ty_is_concrete_rc(&item.ty) || Self::is_union_type(&item.ty) {
                            let llvm_ty = self.llvm_type(&item.ty);
                            let old = self.builder.load(llvm_ty, item.val.into_pointer_value(), "unwind_cell_final");
                            self.emit_release(old, &item.ty);
                        }
                    } else {
                        let rel_fn = self.get_or_declare_fn("lin_cell_release", self.context.void_type().fn_type(&[ptr_ty.into()], false));
                        self.builder.call(rel_fn, &[item.val.into_pointer_value().into()], "");
                    }
                    continue;
                }
                if let Some(f) = item.release_fn {
                    self.builder.call(f, &[item.val.into()], "");
                    continue;
                }
                if item.shell {
                    let free_box = self.get_or_declare_fn("lin_tagged_free_box", self.context.void_type().fn_type(&[ptr_ty.into()], false));
                    self.builder.call(free_box, &[item.val.into()], "");
                    continue;
                }
                for _ in 0..item.count {
                    self.emit_release_repr(item.val, &item.ty, &item.repr);
                }
            }
            // A tail-call slot the loop owns holds a reference nothing else releases.
            self.emit_tco_release_exit(func, llvm_fn, tco_owns, param_allocs);
            self.outline_releases = false;
            self.builder.build_resume(lp).unwrap();
        }
        if any {
            llvm_fn.set_personality_function(self.eh_personality());
        }
    }

    /// Release `val` from a cleanup block with a single call: to the runtime when the release is one
    /// runtime call, else to a function holding the inline sequence.
    fn call_pad_release(&mut self, val: BasicValueEnum<'ctx>, ty: &Type, repr: Option<&Repr>) {
        let key = format!("{:?} {ty:?} {repr:?}", val.get_type());
        let release = match self.pad_releases.get(&key) {
            Some(f) => *f,
            None => {
                let f = self.build_pad_release(val.get_type(), ty, repr);
                self.pad_releases.insert(key, f);
                f
            }
        };
        if let Some(f) = release {
            self.builder.call(f, &[val.into()], "");
        }
    }

    fn build_pad_release(&mut self, val_ty: inkwell::types::BasicTypeEnum<'ctx>, ty: &Type, repr: Option<&Repr>) -> Option<FunctionValue<'ctx>> {
        let f = self.module.add_function(
            &format!("__lin_unwind_release_{}", self.pad_releases.len()),
            self.context.void_type().fn_type(&[val_ty.into()], false),
            Some(inkwell::module::Linkage::Internal),
        );
        let saved_bb = self.builder.get_insert_block().unwrap();
        let saved_dbg = self.enter_helper_fn_dbg();
        let entry = self.context.append_basic_block(f, "entry");
        self.builder.position_at_end(entry);
        let arg = f.get_nth_param(0).unwrap();
        self.outline_releases = false;
        match repr {
            Some(repr) => self.emit_release_repr(arg, ty, repr),
            None => self.emit_release(arg, ty),
        }
        self.outline_releases = true;
        self.builder.build_return(None).unwrap();
        self.builder.position_at_end(saved_bb);
        self.leave_helper_fn_dbg(saved_dbg);

        let direct = (f.count_basic_blocks() == 1).then(|| Self::sole_call_of_param(entry, arg)).flatten();
        let nothing = f.count_basic_blocks() == 1 && entry.get_first_instruction() == entry.get_terminator();
        if direct.is_some() || nothing {
            unsafe { f.delete() };
            return direct;
        }
        self.mark_user_fn_nounwind(f);
        self.add_fn_attrs(f, &["noinline", "cold"]);
        Some(f)
    }

    /// The callee, when `block` is nothing but `callee(arg)` and a return.
    fn sole_call_of_param(block: inkwell::basic_block::BasicBlock<'ctx>, arg: BasicValueEnum<'ctx>) -> Option<FunctionValue<'ctx>> {
        let first = block.get_first_instruction()?;
        if first.get_next_instruction() != block.get_terminator() {
            return None;
        }
        let call = inkwell::values::CallSiteValue::try_from(first).ok()?;
        let only_the_param = first.get_num_operands() == 2 && first.get_operand(0).and_then(|o| o.value()) == Some(arg);
        only_the_param.then(|| call.get_called_fn_value()).flatten()
    }

    /// Run `body` with an unwind of its calls that also releases `val` with `release_fn`: a value codegen holds for
    /// the duration of the call (a forced map, a clone) that has no IR temp and so is not in the instruction's set.
    pub(crate) fn with_unwind_release<R>(&mut self, val: BasicValueEnum<'ctx>, release_fn: FunctionValue<'ctx>, body: impl FnOnce(&mut Self) -> R) -> R {
        self.with_unwind_releases(&[(val, release_fn)], body)
    }

    /// [`Self::with_unwind_release`] for several values, each with its own release function.
    pub(crate) fn with_unwind_releases<R>(&mut self, vals: &[(BasicValueEnum<'ctx>, FunctionValue<'ctx>)], body: impl FnOnce(&mut Self) -> R) -> R {
        // `ty` and `repr` are never read: an item with a `release_fn` is released by calling it, not by type.
        let items = vals
            .iter()
            .filter(|(v, _)| v.is_pointer_value())
            .map(|(val, release_fn)| UnwindItem { val: *val, release_fn: Some(*release_fn), ty: Type::Null, repr: Repr::Unknown, count: 1, shell: false, cell: None })
            .collect();
        self.with_unwind_items(items, body)
    }

    /// Run `body` (the checks ahead of an element store) with an unwind that also releases the reference the
    /// store is about to consume.
    pub(crate) fn with_unwind_before_consume<R>(&mut self, body: impl FnOnce(&mut Self) -> R) -> R {
        let items = self.unwind_before_consume.clone();
        self.with_unwind_items(items, body)
    }

    /// A call that writes a map entry, which faults on a read-only copy before it takes anything.
    pub(crate) fn map_write(&mut self, f: FunctionValue<'ctx>, args: &[inkwell::values::BasicMetadataValueEnum<'ctx>]) {
        self.with_unwind_before_consume(|cg| {
            cg.builder.call(f, args, "");
        });
    }

    /// [`Self::map_write`] (also a record field set by name) of a value boxed for the call, released by the caller afterwards. A fault
    /// frees the box, and what it holds too when that is `whole`ly the box's own.
    pub(crate) fn map_write_boxed(&mut self, f: FunctionValue<'ctx>, args: &[inkwell::values::BasicMetadataValueEnum<'ctx>], boxed: Option<BasicValueEnum<'ctx>>, whole: bool) {
        let mut items = self.unwind_before_consume.clone();
        if let Some(val) = boxed.filter(|v| v.is_pointer_value()) {
            let name = if whole { "lin_tagged_release" } else { "lin_tagged_free_box" };
            let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
            let release = self.get_or_declare_fn(name, self.context.void_type().fn_type(&[ptr_ty.into()], false));
            items.push(UnwindItem { val, release_fn: Some(release), ty: Type::Null, repr: Repr::Unknown, count: 1, shell: false, cell: None });
        }
        self.with_unwind_items(items, |cg| {
            cg.builder.call(f, args, "");
        });
    }

    /// Run `body` with an unwind of its calls that also drops `extra`, on top of what the instruction holds.
    fn with_unwind_items<R>(&mut self, extra: Vec<UnwindItem<'ctx>>, body: impl FnOnce(&mut Self) -> R) -> R {
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        if !(self.uses_async && self.unwind_pads) || extra.is_empty() || self.unwind_owner != Some(llvm_fn) {
            return body(self);
        }
        let outer = super::builder_ext::unwind_site();
        let mut items = extra;
        items.extend(self.unwind_items.iter().cloned());
        let block = self.context.append_basic_block(llvm_fn, "unwind");
        let used = std::rc::Rc::new(std::cell::Cell::new(false));
        super::builder_ext::set_unwind_site(Some((block, llvm_fn, used.clone())));
        let result = body(self);
        super::builder_ext::set_unwind_site(outer);
        if used.get() {
            self.extra_unwind_pads.push(UnwindPad { key: Vec::new(), block, used, items });
        } else {
            let _ = unsafe { block.delete() };
        }
        result
    }

    /// Run `body` in a hand-written frame `llvm_fn` (one with no IR function behind it) so that a fault in its calls
    /// runs `release` and then resumes the unwind.
    pub(crate) fn with_unwind_cleanup<R>(&mut self, llvm_fn: FunctionValue<'ctx>, release: &dyn Fn(&mut Self), body: impl FnOnce(&mut Self) -> R) -> R {
        if !(self.uses_async && self.unwind_pads) {
            return body(self);
        }
        let outer = super::builder_ext::unwind_site();
        let block = self.context.append_basic_block(llvm_fn, "unwind");
        let used = std::rc::Rc::new(std::cell::Cell::new(false));
        super::builder_ext::set_unwind_site(Some((block, llvm_fn, used.clone())));
        let result = body(self);
        super::builder_ext::set_unwind_site(outer);
        if used.get() {
            let resume_at = self.builder.get_insert_block().unwrap();
            self.builder.position_at_end(block);
            let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
            let lp_ty = self.context.struct_type(&[ptr_ty.into(), self.context.i32_type().into()], false);
            let personality = self.eh_personality();
            let lp = self.builder.build_landing_pad(lp_ty, personality, &[], true, "unwind_lp").unwrap();
            release(self);
            self.builder.build_resume(lp).unwrap();
            llvm_fn.set_personality_function(personality);
            self.builder.position_at_end(resume_at);
        } else {
            let _ = unsafe { block.delete() };
        }
        result
    }

    pub(crate) fn eh_personality(&self) -> FunctionValue<'ctx> {
        let i32_ty = self.context.i32_type();
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let ty = i32_ty.fn_type(&[i32_ty.into(), i32_ty.into(), self.context.i64_type().into(), ptr_ty.into(), ptr_ty.into()], false);
        self.get_or_declare_fn("rust_eh_personality", ty)

    }

    /// [`Self::route_shared`] for a sequence that first skips a zero count. Without shared counts it is
    /// the original single branch on `zero || immortal`.
    fn route_zero_or_shared(
        &mut self,
        rc: inkwell::values::IntValue<'ctx>,
        is_zero: inkwell::values::IntValue<'ctx>,
        ptr: PointerValue<'ctx>,
        cont: inkwell::basic_block::BasicBlock<'ctx>,
        live: inkwell::basic_block::BasicBlock<'ctx>,
        slow: SharedSlow<'ctx>,
    ) {
        if !self.seal_globals {
            let imm = self.context.i32_type().const_int(IMMORTAL_RC as u64, false);
            let is_imm = self.builder.int_compare(IntPredicate::UGE, rc, imm, "rc_is_imm");
            let skip = self.builder.or(is_zero, is_imm, "rc_skip");
            self.builder.conditional_branch(skip, cont, live);
            return;
        }
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let chk_bb = self.context.append_basic_block(llvm_fn, "rc_chk");
        self.builder.conditional_branch(is_zero, cont, chk_bb);
        self.builder.position_at_end(chk_bb);
        self.route_shared(rc, ptr, cont, live, slow);
    }

    /// Branch on `rc >= SHARED_FLAG` (in a program that can run Lin code on other threads; otherwise on
    /// `rc >= IMMORTAL_RC`): such a count is atomic or immortal, so the runtime function does
    /// the retain or release (it is inert for an immortal count) and control continues at `cont`;
    /// every other count continues at `live` (the plain inline path). The builder is left in the
    /// shared block's successor-less position; callers position at `live` next.
    fn route_shared(
        &mut self,
        rc: inkwell::values::IntValue<'ctx>,
        ptr: PointerValue<'ctx>,
        cont: inkwell::basic_block::BasicBlock<'ctx>,
        live: inkwell::basic_block::BasicBlock<'ctx>,
        slow: SharedSlow<'ctx>,
    ) {
        let i32_ty = self.context.i32_type();
        if !self.seal_globals {
            // No value can carry a shared count in a program that never spawns a thread.
            let imm = i32_ty.const_int(IMMORTAL_RC as u64, false);
            let is_imm = self.builder.int_compare(IntPredicate::UGE, rc, imm, "rc_is_imm");
            self.builder.conditional_branch(is_imm, cont, live);
            return;
        }
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let shared_bb = self.context.append_basic_block(llvm_fn, "rc_shared");
        let imm_flag = i32_ty.const_int(IMMORTAL_RC as u64, false);
        let is_nonplain = self.builder.int_compare(IntPredicate::UGE, rc, imm_flag, "rc_nonplain");
        self.builder.conditional_branch(is_nonplain, shared_bb, live);
        self.builder.position_at_end(shared_bb);
        let slow_bb = self.context.append_basic_block(llvm_fn, "rc_shared_slow");
        let shared_flag = i32_ty.const_int(SHARED_FLAG as u64, false);
        let is_imm = self.builder.int_compare(IntPredicate::ULT, rc, shared_flag, "rc_is_imm");
        self.builder.conditional_branch(is_imm, cont, slow_bb);
        self.builder.position_at_end(slow_bb);
        match slow {
            SharedSlow::Retain => {
                self.builder.call(self.rt.rc_shared_retain, &[ptr.into()], "");
            }
            SharedSlow::SealedRelease(d) => {
                let d = d.unwrap_or_else(|| i32_ty.const_zero());
                let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
                let f = self.get_or_declare_fn("lin_sealed_shared_release", self.context.void_type().fn_type(&[ptr_ty.into(), i32_ty.into()], false));
                self.builder.call(f, &[ptr.into(), d.into()], "");
            }
            SharedSlow::SumNodeRelease(d) => {
                let d = d.unwrap_or_else(|| i32_ty.const_zero());
                let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
                let f = self.get_or_declare_fn("lin_sumnode_shared_release", self.context.void_type().fn_type(&[ptr_ty.into(), i32_ty.into()], false));
                self.builder.call(f, &[ptr.into(), d.into()], "");
            }
            SharedSlow::StringRelease => {
                let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
                let f = self.get_or_declare_fn("lin_string_release", self.context.void_type().fn_type(&[ptr_ty.into()], false));
                self.builder.call(f, &[ptr.into()], "");
            }
        }
        self.builder.unconditional_branch(cont);
    }

    // ── Inline RC retain ───────────────────────────────────────────────────────────────────────────
    //
    // Emits the retain body inline (single-instruction inc + IMMORTAL guard) so that LLVM's
    // `mem2reg` + `instcombine` can cancel non-escaping retain/release pairs after inlining.
    // Semantics mirror `lin_rc_retain(ptr)` EXACTLY (field-offsets, guard, arithmetic) except
    // for `LIN_RC_COUNT` instrumentation, which is a debug-only measurement and is intentionally
    // omitted here (the hot path is the common case; the cold count path adds a branch for every
    // retain, negating the gain).
    //
    // SAFETY INVARIANT: `ptr` must be null-safe — callers should pass non-null (codegen only emits
    // Retain for live allocated values). A null pointer check is emitted defensively to match the
    // original runtime behavior (the original `lin_rc_retain` null-guards unconditionally).
    //
    // NON-ATOMIC: by design (ADR-041). The Lin thread-transfer model deep-copies all heap values
    // before handing them to a worker, so the refcount of any live value on the single-threaded
    // hot path is only manipulated by one thread at a time. Objects that cross thread boundaries
    // are deep-copied first; the original and copy each have a fresh rc=1 owned exclusively by
    // their respective thread.

    /// Emit an inline retain of `ptr` (the u32 at offset 0). Null-safe; IMMORTAL_RC-safe.
    /// Replaces a call to `lin_rc_retain` — behaviorally identical on the correctness path.
    pub(crate) fn emit_rc_retain_inline(&mut self, ptr: PointerValue<'ctx>) {
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();

        // All paths merge here (null / immortal short-circuit, and post-inc).
        let cont_bb = self.context.append_basic_block(llvm_fn, "rcret_cont");

        // Null guard: if ptr == null, skip to cont.
        let pi = self.builder.ptr_to_int(ptr, i64_ty, "rcret_pi");
        let is_null = self.builder.int_compare(IntPredicate::EQ, pi, i64_ty.const_zero(), "rcret_isnull");
        let check_bb = self.context.append_basic_block(llvm_fn, "rcret_check");
        self.builder.conditional_branch(is_null, cont_bb, check_bb);

        // Load rc @ offset 0, check IMMORTAL_RC.
        self.builder.position_at_end(check_bb);
        let rc = self.builder.load(i32_ty, ptr, "rcret_rc").into_int_value();
        let inc_bb = self.context.append_basic_block(llvm_fn, "rcret_inc");
        self.route_shared(rc, ptr, cont_bb, inc_bb, SharedSlow::Retain);

        // Increment rc.
        self.builder.position_at_end(inc_bb);
        let one32 = i32_ty.const_int(1, false);
        let new_rc = self.builder.int_add(rc, one32, "rcret_new");
        self.builder.store(ptr, new_rc);
        self.builder.unconditional_branch(cont_bb);

        self.builder.position_at_end(cont_bb);
    }

    /// Release a string that is not null: a plain count is decremented in place, an immortal one is left
    /// alone and a shared one goes to `lin_string_release`. The free is out of line.
    pub(crate) fn emit_string_release_inline(&mut self, ptr: PointerValue<'ctx>) {
        let i32_ty = self.context.i32_type();
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let dec_bb = self.context.append_basic_block(llvm_fn, "strrel_dec");
        let free_bb = self.context.append_basic_block(llvm_fn, "strrel_free");
        let cont_bb = self.context.append_basic_block(llvm_fn, "strrel_cont");
        let rc = self.builder.load(i32_ty, ptr, "strrel_rc").into_int_value();
        self.route_shared(rc, ptr, cont_bb, dec_bb, SharedSlow::StringRelease);
        self.builder.position_at_end(dec_bb);
        let new_rc = self.builder.int_sub(rc, i32_ty.const_int(1, false), "strrel_new");
        self.builder.store(ptr, new_rc);
        let now_zero = self.builder.int_compare(IntPredicate::EQ, new_rc, i32_ty.const_zero(), "strrel_zero");
        self.builder.conditional_branch(now_zero, free_bb, cont_bb);
        self.builder.position_at_end(free_bb);
        let free = self.get_or_declare_fn("lin_string_free", self.context.void_type().fn_type(&[ptr_ty.into()], false));
        self.builder.call(free, &[ptr.into()], "");
        self.builder.unconditional_branch(cont_bb);
        self.builder.position_at_end(cont_bb);
    }

    /// Release a closure: a plain count above one is decremented in place and an immortal one (a function
    /// that captures nothing) is left alone; the last reference and a shared word go through
    /// `lin_closure_release`, which owns the capture walk and the free.
    pub(crate) fn emit_closure_release_inline(&mut self, ptr: PointerValue<'ctx>) {
        let i32_ty = self.context.i32_type();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let dec_bb = self.context.append_basic_block(llvm_fn, "clsrel_dec");
        let slow_bb = self.context.append_basic_block(llvm_fn, "clsrel_slow");
        let cont_bb = self.context.append_basic_block(llvm_fn, "clsrel_cont");
        let is_null = self.builder.build_is_null(ptr, "clsrel_isnull").unwrap();
        let check_bb = self.context.append_basic_block(llvm_fn, "clsrel_check");
        self.builder.conditional_branch(is_null, cont_bb, check_bb);
        self.builder.position_at_end(check_bb);
        let rc = self.builder.load(i32_ty, ptr, "clsrel_rc").into_int_value();
        let above_one = self.builder.int_compare(IntPredicate::SGT, rc, i32_ty.const_int(1, false), "clsrel_gt1");
        let not_plain_bb = self.context.append_basic_block(llvm_fn, "clsrel_notplain");
        self.builder.conditional_branch(above_one, dec_bb, not_plain_bb);
        self.builder.position_at_end(not_plain_bb);
        let immortal = i32_ty.const_int(IMMORTAL_RC as u64, false);
        let is_immortal = if self.seal_globals {
            let past = self.builder.int_sub(rc, immortal, "clsrel_past");
            let span = i32_ty.const_int((SHARED_FLAG - IMMORTAL_RC) as u64, false);
            self.builder.int_compare(IntPredicate::ULT, past, span, "clsrel_imm")
        } else {
            self.builder.int_compare(IntPredicate::UGE, rc, immortal, "clsrel_imm")
        };
        self.builder.conditional_branch(is_immortal, cont_bb, slow_bb);
        self.builder.position_at_end(dec_bb);
        let new_rc = self.builder.int_sub(rc, i32_ty.const_int(1, false), "clsrel_new");
        self.builder.store(ptr, new_rc);
        self.builder.unconditional_branch(cont_bb);
        self.builder.position_at_end(slow_bb);
        self.builder.call(self.rt.closure_release, &[ptr.into()], "");
        self.builder.unconditional_branch(cont_bb);
        self.builder.position_at_end(cont_bb);
    }

    // ── Inline sealed-record release ───────────────────────────────────────────────────────────────
    //
    // Emits the sealed-release body inline: null guard + zero-rc guard + IMMORTAL guard + dec +
    // conditional call to the cold path `lin_sealed_drop_at_zero(ptr, size)` on zero.
    //
    // The cold path (heap-field walk + dealloc) stays out-of-line so its call target is visible to
    // LLVM as a call instruction — LLVM will not try to inline it, keeping code size bounded. The
    // HOT path (dec > 0 → continue) is the plain LLVM instructions that mem2reg/instcombine can
    // see and cancel against matching inline retains.
    //
    // Same guards and decrement as `lin_sealed_release(ptr, size)`; at zero the generated per-layout
    // drop function (or a direct free for a heap-free record) replaces the runtime descriptor walk, and
    // checks the block's header descriptor so a differently-laid-out value still drops correctly.

    /// Emit an inline sealed-record release of `ptr` (layout `fields`). Null-safe; IMMORTAL-safe.
    pub(crate) fn emit_sealed_release_inline(&mut self, ptr: PointerValue<'ctx>, fields: &indexmap::IndexMap<String, Type>) {
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let zero32 = i32_ty.const_zero();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();

        // All early-exit (null / zero-rc / immortal) and the post-dec path converge here.
        let cont_bb = self.context.append_basic_block(llvm_fn, "srel_cont");

        // Null guard.
        let pi = self.builder.ptr_to_int(ptr, i64_ty, "srel_pi");
        let is_null = self.builder.int_compare(IntPredicate::EQ, pi, i64_ty.const_zero(), "srel_isnull");
        let rc_bb = self.context.append_basic_block(llvm_fn, "srel_rc");
        self.builder.conditional_branch(is_null, cont_bb, rc_bb);

        // Load rc @ offset 0.
        self.builder.position_at_end(rc_bb);
        let rc = self.builder.load(i32_ty, ptr, "srel_rc").into_int_value();

        // Zero-rc guard (double-free protection, mirrors the runtime).
        let is_zero = self.builder.int_compare(IntPredicate::EQ, rc, zero32, "srel_iszero");
        let chkimm_bb = self.context.append_basic_block(llvm_fn, "srel_chkimm");
        self.builder.conditional_branch(is_zero, cont_bb, chkimm_bb);

        // IMMORTAL_RC guard.
        self.builder.position_at_end(chkimm_bb);
        let dec_bb = self.context.append_basic_block(llvm_fn, "srel_dec");
        self.route_shared(rc, ptr, cont_bb, dec_bb, SharedSlow::SealedRelease(None));

        // Decrement rc.
        self.builder.position_at_end(dec_bb);
        let one32 = i32_ty.const_int(1, false);
        let new_rc = self.builder.int_sub(rc, one32, "srel_new");
        self.builder.store(ptr, new_rc);
        // If rc reached zero, call the cold drop path; otherwise skip to cont.
        let at_zero_bb = self.context.append_basic_block(llvm_fn, "srel_atzero");
        let now_zero = self.builder.int_compare(IntPredicate::EQ, new_rc, zero32, "srel_nowzero");
        self.builder.conditional_branch(now_zero, at_zero_bb, cont_bb);

        // Cold path: heap-field walk + free. Stays out-of-line so LLVM sees a call it can sink.
        self.builder.position_at_end(at_zero_bb);
        match self.sealed_drop_fn(fields) {
            Some(drop_fn) => {
                self.builder.call(drop_fn, &[ptr.into(), zero32.into()], "");
            }
            None => {
                let null_desc = self.context.ptr_type(inkwell::AddressSpace::default()).const_null();
                self.emit_guarded_free(ptr, null_desc, self.rt.sealed_free, self.rt.sealed_drop_at_zero, true, None);
            }
        }
        self.builder.unconditional_branch(cont_bb);

        self.builder.position_at_end(cont_bb);
    }
    /// Release the last reference to a stack-resident record shell: its heap fields only, since there
    /// is no count to test and nothing to free. `false` when `ty` needs the ordinary release.
    pub(crate) fn release_shell_fields(&mut self, ptr: BasicValueEnum<'ctx>, ty: &Type) -> bool {
        let Some(fields) = Type::sealed_fields(ty) else { return false };
        if !ptr.is_pointer_value() || !lin_ir::dps::is_dps_record_type(ty) {
            return false;
        }
        let Some(drop_fn) = self.sealed_shell_drop_fn(fields) else { return false };
        let zero = self.context.i32_type().const_zero();
        self.builder.call(drop_fn, &[ptr.into(), zero.into()], "");
        true
    }

    /// At-zero free of a block whose static type has no heap field. The block is freed directly only
    /// when `expected_desc` equals its header descriptor (NULL for a heap-free record, the type's
    /// SumDesc for a sum node); otherwise `fallback` finishes it by the runtime descriptor walk.
    fn emit_guarded_free(
        &mut self,
        p: PointerValue<'ctx>,
        expected_desc: PointerValue<'ctx>,
        free_fn: FunctionValue<'ctx>,
        fallback: FunctionValue<'ctx>,
        sealed: bool,
        depth: Option<inkwell::values::IntValue<'ctx>>,
    ) {
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let free_bb = self.context.append_basic_block(llvm_fn, "gfree_ok");
        let fb_bb = self.context.append_basic_block(llvm_fn, "gfree_fallback");
        let join_bb = self.context.append_basic_block(llvm_fn, "gfree_join");
        let desc_p = unsafe { self.builder.gep(i8_ty, p, &[i64_ty.const_int(8, false)], "gfree_desc_p") };
        let desc = self.builder.load(ptr_ty, desc_p, "gfree_desc").into_pointer_value();
        let ok = self.builder.int_compare(IntPredicate::EQ, desc, expected_desc, "gfree_match");
        self.builder.conditional_branch(ok, free_bb, fb_bb);
        self.builder.position_at_end(free_bb);
        let size = self.load_header_size(p);
        self.builder.call(free_fn, &[p.into(), size.into()], "");
        self.builder.unconditional_branch(join_bb);
        self.builder.position_at_end(fb_bb);
        if sealed {
            let size = self.load_header_size(p);
            match depth {
                Some(d) => self.builder.call(self.rt.sealed_drop_at_zero_depth, &[p.into(), size.into(), d.into()], ""),
                None => self.builder.call(fallback, &[p.into(), size.into()], ""),
            };
        } else {
            self.builder.call(fallback, &[p.into()], "");
        }
        self.builder.unconditional_branch(join_bb);
        self.builder.position_at_end(join_bb);
    }

    /// Release one owned reference to a sealed child record of statically known layout, found at drop
    /// depth `depth` inside generated function `f`: null/zero/immortal guards, the decrement, and at
    /// zero the child's generated drop function (`child_fn`; `None` for a record with no heap field)
    /// below `MAX_DROP_DEPTH`, the iterative runtime path at the bound.
    fn emit_sealed_child_release_at(
        &mut self,
        f: FunctionValue<'ctx>,
        c: PointerValue<'ctx>,
        depth: inkwell::values::IntValue<'ctx>,
        child_fn: Option<FunctionValue<'ctx>>,
    ) {
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let nonnull_bb = self.context.append_basic_block(f, "dropC_nn");
        let live_bb = self.context.append_basic_block(f, "dropC_live");
        let zero_bb = self.context.append_basic_block(f, "dropC_zero");
        let next_bb = self.context.append_basic_block(f, "dropC_next");
        let ci = self.builder.ptr_to_int(c, i64_ty, "dropC_ci");
        let is_null = self.builder.int_compare(IntPredicate::EQ, ci, i64_ty.const_zero(), "dropC_isnull");
        self.builder.conditional_branch(is_null, next_bb, nonnull_bb);

        self.builder.position_at_end(nonnull_bb);
        let rc = self.builder.load(i32_ty, c, "dropC_rc").into_int_value();
        let is_zero = self.builder.int_compare(IntPredicate::EQ, rc, i32_ty.const_zero(), "dropC_rc0");
        self.route_zero_or_shared(rc, is_zero, c, next_bb, live_bb, SharedSlow::SealedRelease(Some(depth)));

        self.builder.position_at_end(live_bb);
        let new_rc = self.builder.int_sub(rc, i32_ty.const_int(1, false), "dropC_newrc");
        self.builder.store(c, new_rc);
        let now_zero = self.builder.int_compare(IntPredicate::EQ, new_rc, i32_ty.const_zero(), "dropC_nowzero");
        self.builder.conditional_branch(now_zero, zero_bb, next_bb);

        self.builder.position_at_end(zero_bb);
        match child_fn {
            Some(cf) => {
                let shallow_bb = self.context.append_basic_block(f, "dropC_shallow");
                let deep_bb = self.context.append_basic_block(f, "dropC_deep");
                let max_depth = i32_ty.const_int(MAX_DROP_DEPTH as u64, false);
                let below = self.builder.int_compare(IntPredicate::ULE, depth, max_depth, "dropC_below");
                self.builder.conditional_branch(below, shallow_bb, deep_bb);
                self.builder.position_at_end(shallow_bb);
                self.builder.call(cf, &[c.into(), depth.into()], "");
                self.builder.unconditional_branch(next_bb);
                self.builder.position_at_end(deep_bb);
                self.builder.call(self.rt.sealed_release_deep, &[c.into()], "");
                self.builder.unconditional_branch(next_bb);
            }
            None => {
                let null_desc = self.context.ptr_type(inkwell::AddressSpace::default()).const_null();
                self.emit_guarded_free(c, null_desc, self.rt.sealed_free, self.rt.sealed_drop_at_zero, true, Some(depth));
                self.builder.unconditional_branch(next_bb);
            }
        }
        self.builder.position_at_end(next_bb);
    }

    /// The byte size stored in a sealed/sum block header (offset 4), zero-extended to i64.
    fn load_header_size(&mut self, p: PointerValue<'ctx>) -> inkwell::values::IntValue<'ctx> {
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let sz_p = unsafe { self.builder.gep(i8_ty, p, &[i64_ty.const_int(4, false)], "hdr_sz_p") };
        let sz = self.builder.load(i32_ty, sz_p, "hdr_sz").into_int_value();
        self.builder.int_z_extend(sz, i64_ty, "hdr_sz64")
    }

    /// Inline release of one owned reference to a `*SumNode` of sum type `sum_ty` (null-, zero-rc- and
    /// IMMORTAL-safe). At zero it calls the generated `__dropS_*` function.
    pub(crate) fn emit_sumnode_release_inline(&mut self, ptr: PointerValue<'ctx>, sum_ty: &Type) {
        self.emit_sumnode_release_inline_at(ptr, sum_ty, None);
    }

    /// [`Self::emit_sumnode_release_inline`] for a node at drop depth `depth` (its own depth, as seen
    /// from an enclosing generated drop function; `None` starts a fresh walk at 0). At the depth bound
    /// the node is handed to the iterative runtime path.
    pub(crate) fn emit_sumnode_release_inline_at(&mut self, ptr: PointerValue<'ctx>, sum_ty: &Type, depth: Option<inkwell::values::IntValue<'ctx>>) {
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let zero32 = i32_ty.const_zero();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let cont_bb = self.context.append_basic_block(llvm_fn, "snrel_cont");
        let rc_bb = self.context.append_basic_block(llvm_fn, "snrel_rc");
        let live_bb = self.context.append_basic_block(llvm_fn, "snrel_live");
        let zero_bb = self.context.append_basic_block(llvm_fn, "snrel_zero");

        let pi = self.builder.ptr_to_int(ptr, i64_ty, "snrel_pi");
        let is_null = self.builder.int_compare(IntPredicate::EQ, pi, i64_ty.const_zero(), "snrel_isnull");
        self.builder.conditional_branch(is_null, cont_bb, rc_bb);

        self.builder.position_at_end(rc_bb);
        let rc = self.builder.load(i32_ty, ptr, "snrel_rc").into_int_value();
        let is_zero = self.builder.int_compare(IntPredicate::EQ, rc, zero32, "snrel_iszero");
        self.route_zero_or_shared(rc, is_zero, ptr, cont_bb, live_bb, SharedSlow::SumNodeRelease(depth));

        self.builder.position_at_end(live_bb);
        let new_rc = self.builder.int_sub(rc, i32_ty.const_int(1, false), "snrel_new");
        self.builder.store(ptr, new_rc);
        let now_zero = self.builder.int_compare(IntPredicate::EQ, new_rc, zero32, "snrel_nowzero");
        self.builder.conditional_branch(now_zero, zero_bb, cont_bb);

        self.builder.position_at_end(zero_bb);
        match self.sumnode_drop_fn(sum_ty) {
            Some(drop_fn) => match depth {
                None => {
                    self.builder.call(drop_fn, &[ptr.into(), zero32.into()], "");
                }
                Some(d) => {
                    let shallow_bb = self.context.append_basic_block(llvm_fn, "snrel_shallow");
                    let deep_bb = self.context.append_basic_block(llvm_fn, "snrel_deep");
                    let join_bb = self.context.append_basic_block(llvm_fn, "snrel_join");
                    let max_depth = i32_ty.const_int(MAX_DROP_DEPTH as u64, false);
                    let below = self.builder.int_compare(IntPredicate::ULE, d, max_depth, "snrel_below");
                    self.builder.conditional_branch(below, shallow_bb, deep_bb);
                    self.builder.position_at_end(shallow_bb);
                    self.builder.call(drop_fn, &[ptr.into(), d.into()], "");
                    self.builder.unconditional_branch(join_bb);
                    self.builder.position_at_end(deep_bb);
                    self.builder.call(self.rt.sumnode_release_deep, &[ptr.into()], "");
                    self.builder.unconditional_branch(join_bb);
                    self.builder.position_at_end(join_bb);
                }
            },
            None => {
                let own_desc = self.sumnode_descriptor(sum_ty);
                self.emit_guarded_free(ptr, own_desc, self.rt.sumnode_free, self.rt.sumnode_release_deep, false, None);
            }
        }
        self.builder.unconditional_branch(cont_bb);
        self.builder.position_at_end(cont_bb);
    }

    /// The generated at-zero drop function `void(ptr node, i32 depth)` for sum type `sum_ty`: switches on
    /// the inline tag, releases the variant's heap slots in reverse layout order (the runtime walk's
    /// order), then frees the node. `None` when no variant has a heap slot (the caller frees directly).
    /// Self-recursive children recurse directly below `MAX_DROP_DEPTH` and finish in the runtime's
    /// iterative path beyond it.
    pub(crate) fn sumnode_drop_fn(&mut self, sum_ty: &Type) -> Option<FunctionValue<'ctx>> {
        let canon = Type::sum_canon(sum_ty);
        let sum_ty = &canon;
        let variants = Self::sumnode_variant_heap_slots(sum_ty)?;
        if variants.iter().all(|v| v.is_empty()) {
            return None;
        }
        let name = format!(
            "__dropS_{:x}_{}",
            Self::sum_layout_hash(sum_ty),
            variants
                .iter()
                .map(|v| v.iter().map(|(o, k, r, _)| format!("{o}_{k}{}", if *r { "r" } else { "" })).collect::<Vec<_>>().join(","))
                .collect::<Vec<_>>()
                .join("|")
        );
        if let Some(f) = self.module.get_function(&name) {
            return Some(f);
        }
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let void_ty = self.context.void_type();
        let f = self.module.add_function(
            &name,
            void_ty.fn_type(&[ptr_ty.into(), i32_ty.into()], false),
            Some(inkwell::module::Linkage::Internal),
        );
        self.mark_user_fn_nounwind(f);
        if variants.iter().flatten().any(|(_, _, r, _)| *r) {
            let kind = inkwell::attributes::Attribute::get_named_enum_kind_id("noinline");
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, self.context.create_enum_attribute(kind, 0));
        }
        let own_desc = self.sumnode_descriptor(sum_ty);
        let saved_bb = self.builder.get_insert_block();
        let saved_dbg = self.enter_helper_fn_dbg();
        let entry = self.context.append_basic_block(f, "entry");
        let free_bb = self.context.append_basic_block(f, "free");
        self.builder.position_at_end(entry);
        let p = f.get_nth_param(0).unwrap().into_pointer_value();
        let depth = f.get_nth_param(1).unwrap().into_int_value();
        let max_depth = i32_ty.const_int(MAX_DROP_DEPTH as u64, false);
        let release_depth = self.rt.sumnode_release_depth;
        let sealed_release_depth = self.rt.sealed_release_depth;
        let child_depth = self.builder.int_add(depth, i32_ty.const_int(1, false), "dropS_cd");

        let body_bb = self.context.append_basic_block(f, "dropS_body");
        let fallback_bb = self.context.append_basic_block(f, "dropS_fallback");
        let hdr_desc_p = unsafe { self.builder.gep(i8_ty, p, &[i64_ty.const_int(8, false)], "dropS_hdesc_p") };
        let hdr_desc = self.builder.load(ptr_ty, hdr_desc_p, "dropS_hdesc").into_pointer_value();
        let desc_ok = self.builder.int_compare(IntPredicate::EQ, hdr_desc, own_desc, "dropS_desc_ok");
        self.builder.conditional_branch(desc_ok, body_bb, fallback_bb);
        self.builder.position_at_end(fallback_bb);
        self.builder.call(self.rt.sumnode_release_deep, &[p.into()], "");
        self.builder.r#return(None);
        self.builder.position_at_end(body_bb);

        let tag_p = unsafe { self.builder.gep(i8_ty, p, &[i64_ty.const_int(Self::SUMNODE_TAG_OFFSET, false)], "dropS_tag_p") };
        let tag = self.builder.load(i32_ty, tag_p, "dropS_tag").into_int_value();
        let variant_bbs: Vec<_> = variants
            .iter()
            .enumerate()
            .map(|(i, v)| (i, v, if v.is_empty() { free_bb } else { self.context.append_basic_block(f, "variant") }))
            .collect();
        let cases: Vec<_> = variant_bbs
            .iter()
            .filter(|(_, v, _)| !v.is_empty())
            .map(|(i, _, bb)| (i32_ty.const_int(*i as u64, false), *bb))
            .collect();
        self.builder.switch(tag, free_bb, &cases);

        for (_, slots, bb) in variant_bbs.iter().filter(|(_, v, _)| !v.is_empty()) {
            self.builder.position_at_end(*bb);
            let known = |k: u32| matches!(k, Self::KIND_STRING | Self::KIND_ARRAY | Self::KIND_SEALED | Self::KIND_SUMNODE | Self::KIND_VARIANT_MAP | Self::KIND_TAGGED);
            if !slots.iter().all(|(_, k, _, _)| known(*k)) {
                // A kind the generator does not know: the whole node is finished by the runtime walk.
                self.builder.call(self.rt.sumnode_release_deep, &[p.into()], "");
                self.builder.r#return(None);
                continue;
            }
            for (off, kind, recursive, fty) in slots.iter().rev() {
                let slot_p = unsafe { self.builder.gep(i8_ty, p, &[i64_ty.const_int(*off, false)], "dropS_slot") };
                if *kind == Self::KIND_TAGGED {
                    self.builder.call(self.rt.tagged_slot_release, &[slot_p.into()], "");
                    continue;
                }
                let v = self.builder.load(ptr_ty, slot_p, "dropS_v").into_pointer_value();
                match *kind {
                    Self::KIND_STRING => { self.builder.call(self.rt.string_release, &[v.into()], ""); }
                    Self::KIND_ARRAY => { self.builder.call(self.rt.array_release, &[v.into()], ""); }
                    Self::KIND_VARIANT_MAP => { self.builder.call(self.rt.map_release, &[v.into()], ""); }
                    Self::KIND_SEALED => match Self::sealed_child_fields(fty) {
                        Some(cf) => {
                            let cf_fn = self.sealed_drop_fn(&cf);
                            self.emit_sealed_child_release_at(f, v, child_depth, cf_fn);
                        }
                        None => { self.builder.call(sealed_release_depth, &[v.into(), child_depth.into()], ""); }
                    },
                    Self::KIND_SUMNODE if !*recursive => match Self::sealed_slot_sum_type(fty) {
                        Some(st) => self.emit_sumnode_release_inline_at(v, &st, Some(child_depth)),
                        None => { self.builder.call(release_depth, &[v.into(), child_depth.into()], ""); }
                    },
                    Self::KIND_SUMNODE => {
                        let nn_bb = self.context.append_basic_block(f, "dropS_nn");
                        let live_bb = self.context.append_basic_block(f, "dropS_live");
                        let zero_bb = self.context.append_basic_block(f, "dropS_zero");
                        let shallow_bb = self.context.append_basic_block(f, "dropS_shallow");
                        let deep_bb = self.context.append_basic_block(f, "dropS_deep");
                        let next_bb = self.context.append_basic_block(f, "dropS_next");
                        let ci = self.builder.ptr_to_int(v, i64_ty, "dropS_ci");
                        let is_null = self.builder.int_compare(IntPredicate::EQ, ci, i64_ty.const_zero(), "dropS_isnull");
                        self.builder.conditional_branch(is_null, next_bb, nn_bb);

                        self.builder.position_at_end(nn_bb);
                        let rc = self.builder.load(i32_ty, v, "dropS_rc").into_int_value();
                        let is_zero = self.builder.int_compare(IntPredicate::EQ, rc, i32_ty.const_zero(), "dropS_rc0");
                        self.route_zero_or_shared(rc, is_zero, v, next_bb, live_bb, SharedSlow::SumNodeRelease(Some(child_depth)));

                        self.builder.position_at_end(live_bb);
                        let new_rc = self.builder.int_sub(rc, i32_ty.const_int(1, false), "dropS_newrc");
                        self.builder.store(v, new_rc);
                        let now_zero = self.builder.int_compare(IntPredicate::EQ, new_rc, i32_ty.const_zero(), "dropS_nowzero");
                        self.builder.conditional_branch(now_zero, zero_bb, next_bb);

                        self.builder.position_at_end(zero_bb);
                        let below = self.builder.int_compare(IntPredicate::ULT, depth, max_depth, "dropS_below");
                        self.builder.conditional_branch(below, shallow_bb, deep_bb);
                        self.builder.position_at_end(shallow_bb);
                        let nd = self.builder.int_add(depth, i32_ty.const_int(1, false), "dropS_nd");
                        self.builder.call(f, &[v.into(), nd.into()], "");
                        self.builder.unconditional_branch(next_bb);
                        self.builder.position_at_end(deep_bb);
                        self.builder.call(self.rt.sumnode_release_deep, &[v.into()], "");
                        self.builder.unconditional_branch(next_bb);
                        self.builder.position_at_end(next_bb);
                    }
                    _ => unreachable!("unknown kinds are routed to the runtime walk above"),
                }
            }
            self.builder.unconditional_branch(free_bb);
        }

        self.builder.position_at_end(free_bb);
        let sz_p = unsafe { self.builder.gep(i8_ty, p, &[i64_ty.const_int(4, false)], "dropS_sz_p") };
        let sz = self.builder.load(i32_ty, sz_p, "dropS_sz").into_int_value();
        let sz64 = self.builder.int_z_extend(sz, i64_ty, "dropS_sz64");
        self.builder.call(self.rt.sumnode_free, &[p.into(), sz64.into()], "");
        self.builder.r#return(None);

        if let Some(bb) = saved_bb {
            self.builder.position_at_end(bb);
        }
        self.leave_helper_fn_dbg(saved_dbg);
        Some(f)
    }

    /// The generated element-drop loop `void(slots: ptr, len: i64)` of a pointer-backed record array
    /// whose element layout is `fields`: releases one reference to each of the `len` records in
    /// `slots` (null-safe), running the record's generated drop function at zero. Stored in the array
    /// header (`elem_drop`) so `lin_array_release` needs no per-element descriptor walk.
    pub(crate) fn sealed_array_drop_fn(&mut self, fields: &indexmap::IndexMap<String, Type>) -> FunctionValue<'ctx> {
        let name = format!("__dropA_{}", Self::sealed_drop_key(fields));
        if let Some(f) = self.module.get_function(&name) {
            return f;
        }
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let void_ty = self.context.void_type();
        let f = self.module.add_function(
            &name,
            void_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false),
            Some(inkwell::module::Linkage::Internal),
        );
        self.mark_user_fn_nounwind(f);
        let saved_bb = self.builder.get_insert_block();
        let saved_dbg = self.enter_helper_fn_dbg();
        let child_fn = self.sealed_drop_fn(fields);

        let entry = self.context.append_basic_block(f, "entry");
        let exit_bb = self.context.append_basic_block(f, "dropA_exit");
        let slots = f.get_nth_param(0).unwrap().into_pointer_value();
        let len = f.get_nth_param(1).unwrap().into_int_value();
        self.builder.position_at_end(entry);
        // A long list's strings, lists, maps and records are freed with it, and are fetched ahead. A
        // loop of its own does that, so that freeing a shorter list runs no test for each element.
        let heap: Vec<String> = fields
            .iter()
            .filter(|(_, ty)| matches!(ty, Type::Str | Type::Array(_) | Type::Map { .. } | Type::Object { sealed: true, .. }))
            .map(|(name, _)| name.clone())
            .collect();
        let mask = Self::prefetch_field_mask(fields, &heap);
        let mut loops = vec![(0, "dropA_loop")];
        if mask != 0 {
            loops.push((mask, "dropA_long_loop"));
        }
        let heads: Vec<_> = loops.iter().map(|(_, name)| self.context.append_basic_block(f, name)).collect();
        match heads[..] {
            [short, long] => {
                let is_long = self.builder.int_compare(IntPredicate::UGE, len, i64_ty.const_int(crate::codegen::PREFETCH_FIELDS_MIN_LEN, false), "dropA_is_long");
                self.builder.conditional_branch(is_long, long, short);
            }
            _ => {
                self.builder.unconditional_branch(heads[0]);
            }
        }
        for ((mask, _), head_bb) in loops.into_iter().zip(heads) {
            let body_bb = self.context.append_basic_block(f, "dropA_body");
            self.builder.position_at_end(head_bb);
            let i = self.builder.phi(i64_ty, "dropA_i");
            let more = self.builder.int_compare(IntPredicate::ULT, i.as_basic_value().into_int_value(), len, "dropA_more");
            self.builder.conditional_branch(more, body_bb, exit_bb);
            self.builder.position_at_end(body_bb);
            let slot_p = unsafe { self.builder.gep(ptr_ty, slots, &[i.as_basic_value().into_int_value()], "dropA_slot") };
            if mask != 0 {
                self.emit_prefetch_fields(slots, i.as_basic_value().into_int_value(), len, mask);
            }
            let c = self.builder.load(ptr_ty, slot_p, "dropA_c").into_pointer_value();
            self.emit_sealed_child_release_at(f, c, i32_ty.const_zero(), child_fn);
            let next = self.builder.int_add(i.as_basic_value().into_int_value(), i64_ty.const_int(1, false), "dropA_next");
            let latch = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(head_bb);
            i.add_incoming(&[(&i64_ty.const_zero(), entry), (&next, latch)]);
        }
        self.builder.position_at_end(exit_bb);
        self.builder.r#return(None);

        if let Some(bb) = saved_bb {
            self.builder.position_at_end(bb);
        }
        self.leave_helper_fn_dbg(saved_dbg);
        f
    }

    /// The generated element-drop loop `void(slots: ptr, len: i64)` of a tagged (0xFF) array whose
    /// static element type is the sum `sum_ty`: a `TAG_SUMNODE` slot is released inline (the node's own
    /// generated drop function at zero, the runtime for a node of another layout), and every other tag
    /// is sent to `lin_array_release_elem`, so a value written through an `AnyVal` view is released
    /// exactly as the runtime's generic walk would. Stored in the array header (`elem_drop`).
    pub(crate) fn sum_array_drop_fn(&mut self, sum_ty: &Type) -> FunctionValue<'ctx> {
        let canon = Type::sum_canon(sum_ty);
        let name = format!("__dropSA_{:x}", Self::sum_layout_hash(&canon));
        if let Some(f) = self.module.get_function(&name) {
            return f;
        }
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let void_ty = self.context.void_type();
        let f = self.module.add_function(
            &name,
            void_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false),
            Some(inkwell::module::Linkage::Internal),
        );
        self.mark_user_fn_nounwind(f);
        let release_elem = self.get_or_declare_fn("lin_array_release_elem", void_ty.fn_type(&[ptr_ty.into()], false));
        let saved_bb = self.builder.get_insert_block();
        let saved_dbg = self.enter_helper_fn_dbg();

        let entry = self.context.append_basic_block(f, "entry");
        let head_bb = self.context.append_basic_block(f, "dropSA_head");
        let body_bb = self.context.append_basic_block(f, "dropSA_body");
        let node_bb = self.context.append_basic_block(f, "dropSA_node");
        let other_bb = self.context.append_basic_block(f, "dropSA_other");
        let latch_bb = self.context.append_basic_block(f, "dropSA_latch");
        let exit_bb = self.context.append_basic_block(f, "dropSA_exit");
        let slots = f.get_nth_param(0).unwrap().into_pointer_value();
        let len = f.get_nth_param(1).unwrap().into_int_value();
        self.builder.position_at_end(entry);
        self.builder.unconditional_branch(head_bb);
        self.builder.position_at_end(head_bb);
        let i = self.builder.phi(i64_ty, "dropSA_i");
        let more = self.builder.int_compare(IntPredicate::ULT, i.as_basic_value().into_int_value(), len, "dropSA_more");
        self.builder.conditional_branch(more, body_bb, exit_bb);
        self.builder.position_at_end(body_bb);
        let off = self.builder.int_mul(i.as_basic_value().into_int_value(), i64_ty.const_int(16, false), "dropSA_off");
        let slot_p = unsafe { self.builder.gep(i8_ty, slots, &[off], "dropSA_slot") };
        let tag = self.builder.load(i8_ty, slot_p, "dropSA_tag").into_int_value();
        let is_node = self.builder.int_compare(
            IntPredicate::EQ, tag, i8_ty.const_int(lin_common::tags::TAG_SUMNODE as u64, false), "dropSA_isnode");
        self.builder.conditional_branch(is_node, node_bb, other_bb);
        self.builder.position_at_end(node_bb);
        let payload_p = unsafe { self.builder.gep(i8_ty, slot_p, &[i64_ty.const_int(8, false)], "dropSA_payload_p") };
        let node = self.builder.load(ptr_ty, payload_p, "dropSA_node").into_pointer_value();
        self.emit_sumnode_release_inline(node, &canon);
        self.builder.unconditional_branch(latch_bb);
        self.builder.position_at_end(other_bb);
        self.builder.call(release_elem, &[slot_p.into()], "");
        self.builder.unconditional_branch(latch_bb);
        self.builder.position_at_end(latch_bb);
        let next = self.builder.int_add(i.as_basic_value().into_int_value(), i64_ty.const_int(1, false), "dropSA_next");
        self.builder.unconditional_branch(head_bb);
        i.add_incoming(&[(&i64_ty.const_zero(), entry), (&next, latch_bb)]);
        self.builder.position_at_end(exit_bb);
        self.builder.r#return(None);

        if let Some(bb) = saved_bb {
            self.builder.position_at_end(bb);
        }
        self.leave_helper_fn_dbg(saved_dbg);
        f
    }

    /// Allocate a tagged array with capacity `cap`; an array whose static element type is a sum gets
    /// the generated element-drop loop (`sum_array_drop_fn`).
    pub(crate) fn tagged_array_alloc(&mut self, cap: inkwell::values::IntValue<'ctx>, arr_ty: &Type, name: &str) -> BasicValueEnum<'ctx> {
        if let Type::Array(e) = arr_ty {
            if Self::is_sum_type(e) {
                let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
                let i64_ty = self.context.i64_type();
                let drop_fn = self.sum_array_drop_fn(e).as_global_value().as_pointer_value();
                let alloc_d = self.get_or_declare_fn("lin_array_alloc_d", ptr_ty.fn_type(&[i64_ty.into(), ptr_ty.into()], false));
                return self.builder.call(alloc_d, &[cap.into(), drop_fn.into()], name).try_as_basic_value().unwrap_basic();
            }
        }
        self.builder.call(self.rt.array_alloc, &[cap.into()], name).try_as_basic_value().unwrap_basic()
    }

    /// Key identifying a generated drop function: the heap slots in layout order, with a resolved
    /// nested record contributing its own key and an unresolved self-reference contributing `?`.
    fn sealed_drop_key(fields: &indexmap::IndexMap<String, Type>) -> String {
        Self::sealed_heap_slots(fields)
            .iter()
            .map(|(off, slot, fty)| match slot {
                FieldSlot::Ptr(PtrSlot::Sealed) => match Self::sealed_child_fields(fty) {
                    Some(cf) => format!("{}S[{}]", off, Self::sealed_drop_key(&cf)),
                    None => format!("{}S?", off),
                },
                FieldSlot::Ptr(PtrSlot::SumNode) => match Self::sealed_slot_sum_type(fty) {
                    Some(st) => format!("{}M{:x}", off, Self::sum_layout_hash(&st)),
                    None => format!("{}M?", off),
                },
                _ => format!("{}_{}", off, slot.heap_kind().unwrap()),
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    /// The sum type of a record field held in a `*SumNode` slot (plain or nullable).
    fn sealed_slot_sum_type(fty: &Type) -> Option<Type> {
        Self::nullable_sum_type(fty).or_else(|| Self::is_sum_type(fty).then(|| fty.clone()))
    }

    fn sealed_child_fields(fty: &Type) -> Option<indexmap::IndexMap<String, Type>> {
        Self::sealed_fields(fty).or_else(|| Self::nullable_sealed_record_type(fty)).cloned()
    }

    /// The generated at-zero drop function `void(ptr block, i32 depth)` for a sealed record of layout
    /// `fields`: releases each heap field in descriptor order, then frees the block. `None` when the
    /// record has no heap field (the caller frees directly). Nested sealed children recurse directly
    /// below `MAX_DROP_DEPTH` and finish in the runtime's iterative path beyond it. A child whose
    /// layout is not statically resolved (a self-reference) is dispatched on its descriptor pointer.
    pub(crate) fn sealed_drop_fn(&mut self, fields: &indexmap::IndexMap<String, Type>) -> Option<FunctionValue<'ctx>> {
        self.sealed_drop_fn_of(fields, false)
    }

    /// [`Self::sealed_drop_fn`] for a record whose storage is known to be a frame's shell: the field
    /// releases alone. `None` for a self-referencing layout, whose recursion needs the whole drop.
    fn sealed_shell_drop_fn(&mut self, fields: &indexmap::IndexMap<String, Type>) -> Option<FunctionValue<'ctx>> {
        let self_referencing = Self::sealed_heap_slots(fields)
            .iter()
            .any(|(_, slot, fty)| *slot == FieldSlot::Ptr(PtrSlot::Sealed) && Self::sealed_child_fields(fty).is_none());
        if self_referencing {
            return None;
        }
        self.sealed_drop_fn_of(fields, true)
    }

    fn sealed_drop_fn_of(&mut self, fields: &indexmap::IndexMap<String, Type>, shell: bool) -> Option<FunctionValue<'ctx>> {
        let slots = Self::sealed_heap_slots(fields);
        if slots.is_empty() {
            return None;
        }
        let prefix = if shell { "__dropf" } else { "__drop" };
        let name = format!("{prefix}_{}", Self::sealed_drop_key(fields));
        if let Some(f) = self.module.get_function(&name) {
            return Some(f);
        }
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let void_ty = self.context.void_type();
        let f = self.module.add_function(
            &name,
            void_ty.fn_type(&[ptr_ty.into(), i32_ty.into()], false),
            Some(inkwell::module::Linkage::Internal),
        );
        self.mark_user_fn_nounwind(f);
        let own_desc = self.sealed_descriptor(fields);
        let saved_bb = self.builder.get_insert_block();
        let saved_dbg = self.enter_helper_fn_dbg();

        // Resolve each sealed child first: generating its function repositions the builder.
        let children: Vec<Option<Option<FunctionValue<'ctx>>>> = slots
            .iter()
            .map(|(_, slot, fty)| match slot {
                FieldSlot::Ptr(PtrSlot::Sealed) => Self::sealed_child_fields(fty).map(|cf| self.sealed_drop_fn(&cf)),
                _ => None,
            })
            .collect();
        let self_referencing = slots
            .iter()
            .zip(&children)
            .any(|((_, slot, _), c)| *slot == FieldSlot::Ptr(PtrSlot::Sealed) && c.is_none());
        if self_referencing {
            let kind = inkwell::attributes::Attribute::get_named_enum_kind_id("noinline");
            f.add_attribute(inkwell::attributes::AttributeLoc::Function, self.context.create_enum_attribute(kind, 0));
        }

        let entry = self.context.append_basic_block(f, "entry");
        self.builder.position_at_end(entry);
        let p = f.get_nth_param(0).unwrap().into_pointer_value();
        let depth = f.get_nth_param(1).unwrap().into_int_value();
        let max_depth = i32_ty.const_int(MAX_DROP_DEPTH as u64, false);
        let body_bb = self.context.append_basic_block(f, "drop_body");
        if shell {
            self.builder.unconditional_branch(body_bb);
        } else {
            let hdr_desc_p = unsafe { self.builder.gep(i8_ty, p, &[i64_ty.const_int(8, false)], "drop_hdesc_p") };
            let hdr_desc = self.builder.load(ptr_ty, hdr_desc_p, "drop_hdesc").into_pointer_value();
            let desc_ok = self.builder.int_compare(IntPredicate::EQ, hdr_desc, own_desc, "drop_desc_ok");
            let fallback_bb = self.context.append_basic_block(f, "drop_fallback");
            self.builder.conditional_branch(desc_ok, body_bb, fallback_bb);
            self.builder.position_at_end(fallback_bb);
            let fb_size = self.load_header_size(p);
            self.builder.call(self.rt.sealed_drop_at_zero_depth, &[p.into(), fb_size.into(), depth.into()], "");
            self.builder.r#return(None);
        }
        self.builder.position_at_end(body_bb);
        let sumnode_release_depth = self.rt.sumnode_release_depth;
        for ((off, slot, fty), child) in slots.iter().zip(&children) {
            let slot_p = unsafe { self.builder.gep(i8_ty, p, &[i64_ty.const_int(*off, false)], "drop_slot") };
            match slot {
                FieldSlot::Scalar => {}
                FieldSlot::Tagged => {
                    self.builder.call(self.rt.tagged_slot_release, &[slot_p.into()], "");
                }
                FieldSlot::Ptr(PtrSlot::Str) => {
                    let v = self.builder.load(ptr_ty, slot_p, "drop_v");
                    self.builder.call(self.rt.string_release, &[v.into()], "");
                }
                FieldSlot::Ptr(PtrSlot::Array) => {
                    let v = self.builder.load(ptr_ty, slot_p, "drop_v");
                    self.builder.call(self.rt.array_release, &[v.into()], "");
                }
                FieldSlot::Ptr(PtrSlot::Map) => {
                    let v = self.builder.load(ptr_ty, slot_p, "drop_v");
                    self.builder.call(self.rt.map_release, &[v.into()], "");
                }
                FieldSlot::Ptr(PtrSlot::SumNode) => {
                    let v = self.builder.load(ptr_ty, slot_p, "drop_v").into_pointer_value();
                    let child_depth = self.builder.int_add(depth, i32_ty.const_int(1, false), "drop_cd");
                    match Self::sealed_slot_sum_type(fty) {
                        Some(sum_ty) => self.emit_sumnode_release_inline_at(v, &sum_ty, Some(child_depth)),
                        None => { self.builder.call(sumnode_release_depth, &[v.into(), child_depth.into()], ""); }
                    }
                }
                FieldSlot::Ptr(PtrSlot::Sealed) => {
                    let c = self.builder.load(ptr_ty, slot_p, "drop_child").into_pointer_value();
                    let nonnull_bb = self.context.append_basic_block(f, "drop_nn");
                    let live_bb = self.context.append_basic_block(f, "drop_live");
                    let zero_bb = self.context.append_basic_block(f, "drop_zero");
                    let next_bb = self.context.append_basic_block(f, "drop_next");
                    let ci = self.builder.ptr_to_int(c, i64_ty, "drop_ci");
                    let is_null = self.builder.int_compare(IntPredicate::EQ, ci, i64_ty.const_zero(), "drop_isnull");
                    self.builder.conditional_branch(is_null, next_bb, nonnull_bb);

                    self.builder.position_at_end(nonnull_bb);
                    let rc = self.builder.load(i32_ty, c, "drop_rc").into_int_value();
                    let is_zero = self.builder.int_compare(IntPredicate::EQ, rc, i32_ty.const_zero(), "drop_rc0");
                    let shared_depth = if self.seal_globals {
                        self.builder.int_add(depth, i32_ty.const_int(1, false), "drop_shd")
                    } else {
                        depth
                    };
                    self.route_zero_or_shared(rc, is_zero, c, next_bb, live_bb, SharedSlow::SealedRelease(Some(shared_depth)));

                    self.builder.position_at_end(live_bb);
                    let new_rc = self.builder.int_sub(rc, i32_ty.const_int(1, false), "drop_newrc");
                    self.builder.store(c, new_rc);
                    let now_zero = self.builder.int_compare(IntPredicate::EQ, new_rc, i32_ty.const_zero(), "drop_nowzero");
                    self.builder.conditional_branch(now_zero, zero_bb, next_bb);

                    self.builder.position_at_end(zero_bb);
                    match child {
                        Some(Some(cf)) => {
                            let deep_bb = self.context.append_basic_block(f, "drop_deep");
                            let shallow_bb = self.context.append_basic_block(f, "drop_shallow");
                            let below = self.builder.int_compare(IntPredicate::ULT, depth, max_depth, "drop_below");
                            self.builder.conditional_branch(below, shallow_bb, deep_bb);
                            self.builder.position_at_end(shallow_bb);
                            let nd = self.builder.int_add(depth, i32_ty.const_int(1, false), "drop_nd");
                            self.builder.call(*cf, &[c.into(), nd.into()], "");
                            self.builder.unconditional_branch(next_bb);
                            self.builder.position_at_end(deep_bb);
                            self.builder.call(self.rt.sealed_release_deep, &[c.into()], "");
                            self.builder.unconditional_branch(next_bb);
                        }
                        Some(None) => {
                            let null_desc = ptr_ty.const_null();
                            let cd = self.builder.int_add(depth, i32_ty.const_int(1, false), "drop_cd");
                            self.emit_guarded_free(c, null_desc, self.rt.sealed_free, self.rt.sealed_drop_at_zero, true, Some(cd));
                            self.builder.unconditional_branch(next_bb);
                        }
                        None => {
                            let cdesc_p = unsafe { self.builder.gep(i8_ty, c, &[i64_ty.const_int(8, false)], "drop_cdesc_p") };
                            let cdesc = self.builder.load(ptr_ty, cdesc_p, "drop_cdesc").into_pointer_value();
                            let same = self.builder.int_compare(IntPredicate::EQ, cdesc, own_desc, "drop_samedesc");
                            let below = self.builder.int_compare(IntPredicate::ULT, depth, max_depth, "drop_below");
                            let same_bb = self.context.append_basic_block(f, "drop_same");
                            let rec_bb = self.context.append_basic_block(f, "drop_selfrec");
                            let bound_bb = self.context.append_basic_block(f, "drop_bound");
                            let other_bb = self.context.append_basic_block(f, "drop_other");
                            self.builder.conditional_branch(same, same_bb, other_bb);
                            self.builder.position_at_end(same_bb);
                            self.builder.conditional_branch(below, rec_bb, bound_bb);
                            self.builder.position_at_end(rec_bb);
                            let nd = self.builder.int_add(depth, i32_ty.const_int(1, false), "drop_nd");
                            self.builder.call(f, &[c.into(), nd.into()], "");
                            self.builder.unconditional_branch(next_bb);
                            self.builder.position_at_end(bound_bb);
                            self.builder.call(self.rt.sealed_release_deep, &[c.into()], "");
                            self.builder.unconditional_branch(next_bb);
                            self.builder.position_at_end(other_bb);
                            // A different layout: the runtime finishes the drop by the block's own descriptor.
                            let csz_p = unsafe { self.builder.gep(i8_ty, c, &[i64_ty.const_int(4, false)], "drop_csz_p") };
                            let csz = self.builder.load(i32_ty, csz_p, "drop_csz").into_int_value();
                            let csz64 = self.builder.int_z_extend(csz, i64_ty, "drop_csz64");
                            let cd = self.builder.int_add(depth, i32_ty.const_int(1, false), "drop_cd");
                            self.builder.call(self.rt.sealed_drop_at_zero_depth, &[c.into(), csz64.into(), cd.into()], "");
                            self.builder.unconditional_branch(next_bb);
                        }
                    }
                    self.builder.position_at_end(next_bb);
                }
            }
        }
        if shell {
            self.builder.r#return(None);
            if let Some(bb) = saved_bb {
                self.builder.position_at_end(bb);
            }
            self.leave_helper_fn_dbg(saved_dbg);
            return Some(f);
        }
        let sz_p = unsafe { self.builder.gep(i8_ty, p, &[i64_ty.const_int(4, false)], "drop_sz_p") };
        let sz = self.builder.load(i32_ty, sz_p, "drop_sz").into_int_value();
        // A stack-resident record (destination passing) has header size 0: its storage is the
        // caller's frame, there is nothing to free.
        let heap_bb = self.context.append_basic_block(f, "drop_free");
        let stack_bb = self.context.append_basic_block(f, "drop_stack");
        let on_stack = self.builder.int_compare(IntPredicate::EQ, sz, i32_ty.const_zero(), "drop_on_stack");
        self.builder.conditional_branch(on_stack, stack_bb, heap_bb);
        self.builder.position_at_end(stack_bb);
        self.builder.r#return(None);
        self.builder.position_at_end(heap_bb);
        let sz64 = self.builder.int_z_extend(sz, i64_ty, "drop_sz64");
        self.builder.call(self.rt.sealed_free, &[p.into(), sz64.into()], "");
        self.builder.r#return(None);

        if let Some(bb) = saved_bb {
            self.builder.position_at_end(bb);
        }
        self.leave_helper_fn_dbg(saved_dbg);
        Some(f)
    }

    /// Release a TCO parameter slot's value when the loop owns it (`owns_flag` is set: a back edge stored a `fresh`
    /// argument into it, PERFORMANCE.md § Ownership insertion `tco_exact_slots`). Used on the back edge before the slot is overwritten and on the
    /// loop exit for the final value. The release follows the slot's PHYSICAL representation (`emit_release_repr`):
    /// an unboxed sum-node slot holds a raw `*SumNode` even though its static type is a `Union`.
    pub(crate) fn emit_tco_release_owned(
        &mut self,
        llvm_fn: FunctionValue<'ctx>,
        owns_flag: PointerValue<'ctx>,
        val: BasicValueEnum<'ctx>,
        ty: &Type,
        repr: &Repr,
        label: &str,
    ) {
        let bool_ty = self.context.bool_type();
        let owned = self.builder.load(bool_ty, owns_flag, "tco_owned").into_int_value();
        let rel_bb = self.context.append_basic_block(llvm_fn, label);
        let cont_bb = self.context.append_basic_block(llvm_fn, &format!("{label}cont"));
        self.builder.conditional_branch(owned, rel_bb, cont_bb);
        self.builder.position_at_end(rel_bb);
        self.emit_release_repr(val, ty, repr);
        self.builder.unconditional_branch(cont_bb);
        self.builder.position_at_end(cont_bb);
    }

    /// The loop-exit half of the TCO protocol: release the final value of every loop-owned parameter slot (a value a
    /// back edge stored with its own reference; nothing else releases it). Called before each `ret` of a function
    /// with a self tail call.
    pub(crate) fn emit_tco_release_exit(
        &mut self,
        func: &lin_ir::ir::LinFunction,
        llvm_fn: FunctionValue<'ctx>,
        tco_owns: &[Option<PointerValue<'ctx>>],
        param_allocs: &[PointerValue<'ctx>],
    ) {
        for (i, (t, ty)) in func.params.iter().enumerate() {
            let (Some(Some(owns)), Some(slot)) = (tco_owns.get(i), param_allocs.get(i)) else { continue };
            let slot_val = self.builder.load(self.slot_type(ty), *slot, "tco_fslot");
            if slot_val.is_pointer_value() || slot_val.is_struct_value() {
                let repr = func.repr_of(*t).clone();
                self.emit_tco_release_owned(llvm_fn, *owns, slot_val, ty, &repr, "tco_frel");
            }
        }
    }

    /// Emit a release dispatched on the value's PHYSICAL representation (`func.repr`), not re-derived from the
    /// static `Type`. A `Packed` temp goes to its packed releaser (struct, sealed array, sum node, nullable
    /// sum node, null-guarded nullable record). A `Boxed` temp whose type is a nullable sealed record (or a raw
    /// `Named | Null`) is a `TaggedVal*` and gets the tagged release: the type-based path would treat it as the
    /// raw nullable pointer (#575 review). Every other repr defers to the static-type [`emit_release`], whose
    /// boxed releaser for the type is the right one.
    pub(crate) fn emit_release_repr(&mut self, val: BasicValueEnum<'ctx>, ty: &Type, repr: &Repr) {
        if self.outline_releases {
            return self.call_pad_release(val, ty, Some(repr));
        }
        if let (Repr::FlatBox { scalar }, true) = (repr, val.is_struct_value()) {
            self.fb_release(val.into_struct_value(), scalar.as_ref());
            return;
        }
        if !val.is_pointer_value() { return; }
        match repr {
            // A by-value record or sum has no reference count.
            Repr::Copy(_) => return,
            // PACKED sealed record → packed struct release (decrement rc, free on zero, per-heap-field
            // release walked inside emit_sealed_release).
            Repr::Packed(lin_ir::repr::Layout::PackedStruct { fields }) => {
                let fields = fields.clone();
                self.emit_sealed_release(val, &fields);
                return;
            }
            // PACKED sealed array → the array release (which also handles a `frozen()`-repacked 0xFE).
            Repr::Packed(lin_ir::repr::Layout::PackedSealedArray { .. }) => {
                self.builder.call(self.rt.array_release, &[val.into_pointer_value().into()], "");
                return;
            }
            // UNBOXED SUM TYPE (unboxed-sumtype Stage 1) → the inline sum-node release (refcount decrement; the generated drop function at zero).
            Repr::Packed(lin_ir::repr::Layout::SumNode { sum_ty }) => {
                let sum_ty = sum_ty.clone();
                self.emit_sumnode_release_inline(val.into_pointer_value(), &sum_ty);
                return;
            }
            // PERFORMANCE.md § Nullable sums NullableSumNode: the inline sum-node release is null-safe, so a nullable `*SumNode`
            // releases exactly like a SumNode.
            Repr::Packed(lin_ir::repr::Layout::NullableSumNode { sum_ty }) => {
                let sum_ty = sum_ty.clone();
                self.emit_sumnode_release_inline(val.into_pointer_value(), &sum_ty);
                return;
            }
            // Stage 3 NullableRecord: a nullable sealed struct pointer. Release the sealed struct only
            // when non-null (emit a conditional null-check + guarded emit_sealed_release).
            Repr::Packed(lin_ir::repr::Layout::NullableRecord { fields }) => {
                let fields = fields.clone();
                let p = val.into_pointer_value();
                let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                let pi = self.builder.ptr_to_int(p, self.context.i64_type(), "nr_p2i");
                let is_null = self.builder.int_compare(
                    inkwell::IntPredicate::EQ, pi, self.context.i64_type().const_zero(), "nr_isnull");
                let rel_bb = self.context.append_basic_block(llvm_fn, "nr_rel");
                let cont_bb = self.context.append_basic_block(llvm_fn, "nr_relcont");
                self.builder.conditional_branch(is_null, cont_bb, rel_bb);
                self.builder.position_at_end(rel_bb);
                self.emit_sealed_release(val, &fields);
                self.builder.unconditional_branch(cont_bb);
                self.builder.position_at_end(cont_bb);
                return;
            }
            // A nullable-record type (`T | Null`, or a `Named | Null` whose alias is a sealed record) whose value the
            // repr pass holds BOXED is a `TaggedVal*`: e.g. an element read out of a boxed `T[] | Null` is a fresh tagged
            // box, not the raw nullable pointer the type-based release below assumes (that path decrements the box's
            // tag word and frees nothing). The repr decides, so the tagged release. (A raw nullable record is labelled
            // `NullableRecord`, handled above.)
            Repr::Boxed(_) if Self::nullable_sealed_record_type(ty).is_some() || lin_check::classify::named_nullable_is_raw(ty) => {
                self.builder.call(self.rt.tagged_release, &[val.into_pointer_value().into()], "");
                return;
            }
            // A boxed slot (Opaque): the box is a TaggedVal/LinMap whose release is the
            // tag-dispatched one. Fall through to the type-based dispatch which already picks the right
            // boxed releaser for the static type (object/array/tagged/map/closure/stream).
            Repr::Boxed(_) | Repr::FlatScalar(_) | Repr::FlatNullable { .. } | Repr::FlatBox { .. } | Repr::Unknown | Repr::Bottom => {}
        }
        self.emit_release(val, ty);
    }

    /// Null-guarded release of a RAW `T | Null` sealed-record pointer (PERFORMANCE.md § Nullable records).
    pub(crate) fn emit_raw_nullable_record_release(&mut self, ptr: PointerValue<'ctx>, fields: &indexmap::IndexMap<String, Type>) {
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let i64_ty = self.context.i64_type();
        let pi = self.builder.ptr_to_int(ptr, i64_ty, "nr_rel_p2i");
        let is_null = self.builder.int_compare(
            inkwell::IntPredicate::EQ, pi, i64_ty.const_zero(), "nr_rel_isnull");
        let rel_bb = self.context.append_basic_block(llvm_fn, "nr_rel");
        let cont_bb = self.context.append_basic_block(llvm_fn, "nr_relcont");
        self.builder.conditional_branch(is_null, cont_bb, rel_bb);
        self.builder.position_at_end(rel_bb);
        if fields.is_empty() {
            // Self-recursive `Named | Null`: the field layout is unknown here, but the struct header
            // records its own size — `lin_sealed_release_self` deallocs with the right size.
            let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
            let f = self.get_or_declare_fn("lin_sealed_release_self",
                self.context.void_type().fn_type(&[ptr_ty.into()], false));
            self.builder.call(f, &[ptr.into()], "");
        } else {
            self.emit_sealed_release(ptr.into(), fields);
        }
        self.builder.unconditional_branch(cont_bb);
        self.builder.position_at_end(cont_bb);
    }

    /// Emit a type-dispatched release call for a heap-allocated value.
    /// No-op for scalars (non-pointer LLVM values) and null pointers.
    pub(crate) fn emit_release(&mut self, val: BasicValueEnum<'ctx>, ty: &Type) {
        if self.outline_releases {
            return self.call_pad_release(val, ty, None);
        }
        if !val.is_pointer_value() { return; }
        let ptr = val.into_pointer_value();
        match ty {
            Type::Str | Type::StrLit(_) => { self.builder.call(self.rt.string_release, &[ptr.into()], ""); }
            Type::Array(_) | Type::FixedArray(_) | Type::Iterator(_) => { self.builder.call(self.rt.array_release, &[ptr.into()], ""); }
            // A sealed scalar record uses the packed-struct layout, NOT a LinMap — route its
            // release to lin_sealed_release (decrement rc, free on zero; no per-field release).
            // Passing it to lin_map_release would walk garbage entries. Gate FIRST.
            Type::Object { .. } if Self::sealed_scalar_fields(ty).is_some() => {
                let fields = Self::sealed_scalar_fields(ty).unwrap().clone();
                self.emit_sealed_release(val, &fields);
            }
            // Non-sealed open objects are now LinMap* (TAG_MAP) — use map_release.
            Type::Object { .. } => { self.builder.call(self.rt.map_release, &[ptr.into()], ""); }
            // Typed index-signature map (`{ K: V }`, ADR-026 + numeric-key): the hashed LinMap container.
            Type::Map { .. } => { self.builder.call(self.rt.map_release, &[ptr.into()], ""); }
            Type::Function { .. } => self.emit_closure_release_inline(ptr),
            // Stage 3 NullableRecord: a `T | Null` union where T is a sealed record is physically a
            // RAW nullable sealed-struct pointer (NOT a TaggedVal box) — its repr is TYPE-DETERMINED,
            // so this gate fires wherever such a value is released by static type (notably the
            // CellSet/FreeCell release-of-old-value of a `var last: Record | Null` slot). Release it
            // null-guarded as a sealed struct; routing it to `lin_tagged_release` reads offset 0 as a
            // TAG byte and dealloc's the 56-byte struct as a 16-byte TaggedVal box → mismatched-size
            // free / double-free (the captured-record-`var`-across-a-call closure crash, PERFORMANCE.md § RC follows representation).
            // Gate BEFORE the generic Union arm.
            Type::Union(_) if Self::nullable_sealed_record_type(ty).is_some() => {
                let fields = Self::nullable_sealed_record_type(ty).unwrap().clone();
                self.emit_raw_nullable_record_release(ptr, &fields);
            }
            // PERFORMANCE.md § Nullable sums: a `S | Null` sum value is a raw nullable `*SumNode` (type-determined repr), so a
            // release by static type (cell/global release-old) goes to the null-safe SumNode release.
            Type::Union(_) if Self::nullable_sum_type(ty).is_some() => {
                let sum_ty = Self::nullable_sum_type(ty).unwrap();
                self.emit_sumnode_release_inline(ptr, &sum_ty);
            }
            // A plain eligible sum `S` is likewise a raw `*SumNode` wherever it is released by static
            // type (a captured `var` cell's release-old / FreeCell, a global reassign): routing it to
            // `lin_tagged_release` read the node's refcount as a tag and freed it as a 16-byte box
            // (`var acc: Ex` reassigned inside a closure crashed).
            Type::Union(_) if Self::is_sum_type(ty) => {
                self.emit_sumnode_release_inline(ptr, ty);
            }
            Type::TypeVar(_) | Type::Union(_) => { self.builder.call(self.rt.tagged_release, &[ptr.into()], ""); }
            // Stream<T> is a boxed TaggedVal*(TAG_STREAM); its release dispatches the tag-aware
            // `lin_tagged_release`, whose TAG_STREAM arm decrements the stream box's refcount and
            // closes the fd when it hits zero (Stage 2). Owning model (is_union_ty), so scope-exit
            // and global-reassign releases land here.
            Type::Stream(_) => { self.builder.call(self.rt.tagged_release, &[ptr.into()], ""); }
            // Promise<T> is a boxed TaggedVal*(TAG_PROMISE); its release dispatches the tag-aware
            // `lin_tagged_release`, whose TAG_PROMISE arm joins/drops the promise box. Owning model.
            Type::Promise(_) => { self.builder.call(self.rt.tagged_release, &[ptr.into()], ""); }
            // Shared<T> is a boxed TaggedVal*(TAG_SHARED) whose release dispatches the tag-aware
            // `lin_tagged_release` (atomic box refcount; the last drop frees the inner value and the
            // box). It was missing here, so a local `Shared` handle was never released (#409).
            Type::Shared(_) => { self.builder.call(self.rt.tagged_release, &[ptr.into()], ""); }
            // Opaque handles (e.g. TarEntry) are all boxed TaggedVal*; their release dispatches
            // through `lin_tagged_release` whose tag-specific arm decrements the box RC. Owning model.
            Type::Opaque(..) => { self.builder.call(self.rt.tagged_release, &[ptr.into()], ""); }
            Type::Named(_) => { self.builder.call(self.rt.tagged_release, &[ptr.into()], ""); }
            _ => {} // scalars: nothing to release
        }
    }

}