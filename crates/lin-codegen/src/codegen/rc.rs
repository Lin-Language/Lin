use super::builder_ext::BuilderExt;
use inkwell::values::{BasicValueEnum, FunctionValue, PointerValue};
use inkwell::IntPredicate;

use lin_check::types::Type;
use lin_ir::repr::Repr;
use super::Codegen;

// IMMORTAL_RC sentinel — mirrors `lin_runtime::string::IMMORTAL_RC = 0x8000_0000`.
// Kept in lockstep: any change to the runtime constant requires a matching change here.
const IMMORTAL_RC: u32 = 0x8000_0000;

impl<'ctx> Codegen<'ctx> {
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
    // NON-ATOMIC: by design (ADR-028). The Lin thread-transfer model deep-copies all heap values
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
        let imm = i32_ty.const_int(IMMORTAL_RC as u64, false);
        let is_imm = self.builder.int_compare(IntPredicate::UGE, rc, imm, "rcret_isimm");
        let inc_bb = self.context.append_basic_block(llvm_fn, "rcret_inc");
        self.builder.conditional_branch(is_imm, cont_bb, inc_bb);

        // Increment rc.
        self.builder.position_at_end(inc_bb);
        let one32 = i32_ty.const_int(1, false);
        let new_rc = self.builder.int_add(rc, one32, "rcret_new");
        self.builder.store(ptr, new_rc);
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
    // Semantics mirror `lin_sealed_release(ptr, size)` EXACTLY.

    /// Emit an inline sealed-record release of `ptr` with static `size`. Null-safe; IMMORTAL-safe.
    /// Replaces a call to `lin_sealed_release(ptr, size)`.
    pub(crate) fn emit_sealed_release_inline(&mut self, ptr: PointerValue<'ctx>, size: u64) {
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
        let imm = i32_ty.const_int(IMMORTAL_RC as u64, false);
        let is_imm = self.builder.int_compare(IntPredicate::UGE, rc, imm, "srel_isimm");
        let dec_bb = self.context.append_basic_block(llvm_fn, "srel_dec");
        self.builder.conditional_branch(is_imm, cont_bb, dec_bb);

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
        let size_val = i64_ty.const_int(size, false);
        self.builder.call(self.rt.sealed_drop_at_zero, &[ptr.into(), size_val.into()], "");
        self.builder.unconditional_branch(cont_bb);

        self.builder.position_at_end(cont_bb);
    }
    /// Release a TCO parameter slot's value when the loop owns it (`owns_flag` is set: a back edge stored a `fresh`
    /// argument into it, ADR-126 `tco_exact_slots`). Used on the back edge before the slot is overwritten and on the
    /// loop exit for the final value. The release follows the slot's PHYSICAL representation (`emit_release_repr`):
    /// an unboxed sum-node slot holds a raw `*SumNode` even though its static type is a `Union`.
    pub(crate) fn emit_tco_release_owned(
        &mut self,
        llvm_fn: FunctionValue<'ctx>,
        owns_flag: PointerValue<'ctx>,
        val: PointerValue<'ctx>,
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
        self.emit_release_repr(val.into(), ty, repr);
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
            let slot_val = self.builder.load(self.llvm_type(ty), *slot, "tco_fslot");
            if slot_val.is_pointer_value() {
                let repr = func.repr_of(*t).clone();
                self.emit_tco_release_owned(llvm_fn, *owns, slot_val.into_pointer_value(), ty, &repr, "tco_frel");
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
        if !val.is_pointer_value() { return; }
        match repr {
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
            // UNBOXED SUM TYPE (unboxed-sumtype Stage 1) → `lin_sumnode_release(ptr, total_size)`.
            // Stage 1 is scalar-only so this is a refcount decrement + free (no per-field walk).
            Repr::Packed(lin_ir::repr::Layout::SumNode { sum_ty }) => {
                let total = Self::sumnode_total_size(sum_ty);
                let i64_ty = self.context.i64_type();
                self.builder.call(
                    self.rt.sumnode_release,
                    &[val.into_pointer_value().into(), i64_ty.const_int(total, false).into()],
                    "",
                );
                return;
            }
            // ADR-099 NullableSumNode: `lin_sumnode_release` is null-safe, so a nullable `*SumNode`
            // releases exactly like a SumNode.
            Repr::Packed(lin_ir::repr::Layout::NullableSumNode { sum_ty }) => {
                let total = Self::sumnode_total_size(sum_ty);
                let i64_ty = self.context.i64_type();
                self.builder.call(
                    self.rt.sumnode_release,
                    &[val.into_pointer_value().into(), i64_ty.const_int(total, false).into()],
                    "",
                );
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
            Repr::Boxed(_) | Repr::FlatScalar(_) | Repr::FlatNullable { .. } | Repr::Unknown | Repr::Bottom => {}
        }
        self.emit_release(val, ty);
    }

    /// Null-guarded release of a RAW `T | Null` sealed-record pointer (ADR-095).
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
            // Typed index-signature map (`{ K: V }`, ADR-055 + numeric-key): the hashed LinMap container.
            Type::Map { .. } => { self.builder.call(self.rt.map_release, &[ptr.into()], ""); }
            Type::Function { .. } => { self.builder.call(self.rt.closure_release, &[ptr.into()], ""); }
            // Stage 3 NullableRecord: a `T | Null` union where T is a sealed record is physically a
            // RAW nullable sealed-struct pointer (NOT a TaggedVal box) — its repr is TYPE-DETERMINED,
            // so this gate fires wherever such a value is released by static type (notably the
            // CellSet/FreeCell release-of-old-value of a `var last: Record | Null` slot). Release it
            // null-guarded as a sealed struct; routing it to `lin_tagged_release` reads offset 0 as a
            // TAG byte and dealloc's the 56-byte struct as a 16-byte TaggedVal box → mismatched-size
            // free / double-free (the captured-record-`var`-across-a-call closure crash, ADR-083).
            // Gate BEFORE the generic Union arm.
            Type::Union(_) if Self::nullable_sealed_record_type(ty).is_some() => {
                let fields = Self::nullable_sealed_record_type(ty).unwrap().clone();
                self.emit_raw_nullable_record_release(ptr, &fields);
            }
            // ADR-099: a `S | Null` sum value is a raw nullable `*SumNode` (type-determined repr), so a
            // release by static type (cell/global release-old) goes to the null-safe SumNode release.
            Type::Union(_) if Self::nullable_sum_type(ty).is_some() => {
                let sum_ty = Self::nullable_sum_type(ty).unwrap();
                let total = Self::sumnode_total_size(&sum_ty);
                let i64_ty = self.context.i64_type();
                self.builder.call(self.rt.sumnode_release, &[ptr.into(), i64_ty.const_int(total, false).into()], "");
            }
            // A plain eligible sum `S` is likewise a raw `*SumNode` wherever it is released by static
            // type (a captured `var` cell's release-old / FreeCell, a global reassign): routing it to
            // `lin_tagged_release` read the node's refcount as a tag and freed it as a 16-byte box
            // (`var acc: Ex` reassigned inside a closure crashed).
            Type::Union(_) if Self::is_sum_type(ty) => {
                let total = Self::sumnode_total_size(ty);
                let i64_ty = self.context.i64_type();
                self.builder.call(self.rt.sumnode_release, &[ptr.into(), i64_ty.const_int(total, false).into()], "");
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