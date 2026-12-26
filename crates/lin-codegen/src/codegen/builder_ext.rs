//! Builder façade extension trait.
//!
//! Inkwell's `build_*` methods all return `Result<_, BuilderError>`. In codegen a
//! failed `build_*` is a compiler bug, so panicking (via `.unwrap()`) is the correct
//! behaviour — but writing `.unwrap()` on every single builder call is pure visual
//! noise. This trait provides a thin forwarding method per `build_*` function we use,
//! named by dropping the `build_` prefix, that calls the real inkwell method and
//! unwraps the result.
//!
//! The signatures mirror inkwell 0.9.0's exactly (with the `llvm22-1` / opaque-pointer
//! feature set), only changing the return type from `Result<X, BuilderError>` to `X`.
//! `gep` / `in_bounds_gep` are `unsafe` in inkwell, so the forwarders are too.

use inkwell::basic_block::BasicBlock;
use inkwell::builder::Builder;
use inkwell::types::{BasicType, FloatMathType, FunctionType, IntMathType, PointerMathType};
use inkwell::values::{
    AggregateValue, AggregateValueEnum, BasicMetadataValueEnum, BasicValue, BasicValueEnum,
    CallSiteValue, FloatMathValue, FunctionValue, InstructionValue, IntMathValue, IntValue,
    PhiValue, PointerMathValue, PointerValue,
};
use inkwell::{FloatPredicate, IntPredicate};

include!(concat!(env!("OUT_DIR"), "/unwinding_runtime_fns.rs"));

/// Where a call emitted right now unwinds to, so the frame can release what it owns before the unwind
/// continues: the cleanup block of the instruction being emitted, and the function that block is in.
struct UnwindSite {
    pad: BasicBlock<'static>,
    func: FunctionValue<'static>,
    used: std::rc::Rc<std::cell::Cell<bool>>,
}

thread_local! {
    static UNWIND_SITE: std::cell::RefCell<Option<UnwindSite>> = const { std::cell::RefCell::new(None) };
}

/// Route the calls emitted from now on, until cleared, through `invoke` to `pad` (a cleanup block of `func`).
/// `used` is set when a call was actually routed there.
pub fn set_unwind_site<'ctx>(site: Option<(BasicBlock<'ctx>, FunctionValue<'ctx>, std::rc::Rc<std::cell::Cell<bool>>)>) {
    // The lifetime is erased only for storage: a site is read back solely while its context is alive and the
    // builder is positioned inside `func`, which `unwind_target` checks.
    let site = site.map(|(pad, func, used)| UnwindSite {
        pad: unsafe { std::mem::transmute::<BasicBlock<'ctx>, BasicBlock<'static>>(pad) },
        func: unsafe { std::mem::transmute::<FunctionValue<'ctx>, FunctionValue<'static>>(func) },
        used,
    });
    UNWIND_SITE.with(|s| *s.borrow_mut() = site);
}

/// The active unwind site, to restore after a nested one.
pub fn unwind_site<'ctx>() -> Option<(BasicBlock<'ctx>, FunctionValue<'ctx>, std::rc::Rc<std::cell::Cell<bool>>)> {
    UNWIND_SITE.with(|s| {
        s.borrow().as_ref().map(|site| unsafe {
            (
                std::mem::transmute::<BasicBlock<'static>, BasicBlock<'ctx>>(site.pad),
                std::mem::transmute::<FunctionValue<'static>, FunctionValue<'ctx>>(site.func),
                site.used.clone(),
            )
        })
    })
}

/// Whether a call to `f` can unwind. Runtime functions are listed by their ABI; anything else that is not
/// `nounwind` (a Lin function, a foreign symbol) may.
fn callee_may_unwind(f: FunctionValue<'_>) -> bool {
    let nounwind = inkwell::attributes::Attribute::get_named_enum_kind_id("nounwind");
    if f.get_enum_attribute(inkwell::attributes::AttributeLoc::Function, nounwind).is_some() {
        return false;
    }
    let name = f.get_name().to_string_lossy();
    if name.starts_with("llvm.") {
        return false;
    }
    // Helpers codegen emits itself (sum projectors and materializers call the type fault).
    if name.starts_with("lin_sumproj_") || name.starts_with("lin_summat_") {
        return true;
    }
    if name.starts_with("lin_") {
        return UNWINDING_RUNTIME_FNS.binary_search(&&*name).is_ok();
    }
    !matches!(
        &*name,
        "memcmp"
            | "memcpy"
            | "memmove"
            | "memset"
            | "malloc"
            | "calloc"
            | "realloc"
            | "free"
            | "strlen"
            | "exit"
            | "abort"
            | "rust_eh_personality"
            | "retain_sealed_payload_fields"
    )
}

/// The cleanup block a call emitted at the builder's position must unwind to, if one is active.
fn unwind_target<'ctx>(b: &Builder<'ctx>, callee: Option<FunctionValue<'ctx>>) -> Option<BasicBlock<'ctx>> {
    if let Some(f) = callee {
        if !callee_may_unwind(f) {
            return None;
        }
    }
    UNWIND_SITE.with(|s| {
        let s = s.borrow();
        let site = s.as_ref()?;
        let here = b.get_insert_block()?.get_parent()?;
        if here != site.func {
            return None;
        }
        site.used.set(true);
        Some(unsafe { std::mem::transmute::<BasicBlock<'static>, BasicBlock<'ctx>>(site.pad) })
    })
}

fn basic_args<'ctx>(args: &[BasicMetadataValueEnum<'ctx>]) -> Option<Vec<BasicValueEnum<'ctx>>> {
    args.iter().map(|a| BasicValueEnum::try_from(*a).ok()).collect()
}

/// A fresh block placed right after the one the builder is in: where an `invoke` continues on success.
fn next_block<'ctx>(b: &Builder<'ctx>, name: &str) -> BasicBlock<'ctx> {
    let cur = b.get_insert_block().unwrap();
    cur.get_context().insert_basic_block_after(cur, name)
}

#[allow(clippy::too_many_arguments)]
pub trait BuilderExt<'ctx> {
    // --- Calls ---
    fn call(
        &self,
        function: FunctionValue<'ctx>,
        args: &[BasicMetadataValueEnum<'ctx>],
        name: &str,
    ) -> CallSiteValue<'ctx>;

    fn indirect_call(
        &self,
        function_type: FunctionType<'ctx>,
        function_pointer: PointerValue<'ctx>,
        args: &[BasicMetadataValueEnum<'ctx>],
        name: &str,
    ) -> CallSiteValue<'ctx>;

    // --- Memory ---
    fn store<V: BasicValue<'ctx>>(&self, ptr: PointerValue<'ctx>, value: V)
        -> InstructionValue<'ctx>;

    fn load<T: BasicType<'ctx>>(
        &self,
        pointee_ty: T,
        ptr: PointerValue<'ctx>,
        name: &str,
    ) -> BasicValueEnum<'ctx>;

    fn alloca<T: BasicType<'ctx>>(&self, ty: T, name: &str) -> PointerValue<'ctx>;

    /// # Safety
    /// GEP segfaults if indexes are used incorrectly; see inkwell's `build_gep`.
    unsafe fn gep<T: BasicType<'ctx>>(
        &self,
        pointee_ty: T,
        ptr: PointerValue<'ctx>,
        ordered_indexes: &[IntValue<'ctx>],
        name: &str,
    ) -> PointerValue<'ctx>;

    /// # Safety
    /// GEP segfaults if indexes are used incorrectly; see inkwell's `build_in_bounds_gep`.
    unsafe fn in_bounds_gep<T: BasicType<'ctx>>(
        &self,
        pointee_ty: T,
        ptr: PointerValue<'ctx>,
        ordered_indexes: &[IntValue<'ctx>],
        name: &str,
    ) -> PointerValue<'ctx>;

    fn struct_gep<T: BasicType<'ctx>>(
        &self,
        pointee_ty: T,
        ptr: PointerValue<'ctx>,
        index: u32,
        name: &str,
    ) -> PointerValue<'ctx>;

    // --- Control flow ---
    fn r#return(&self, value: Option<&dyn BasicValue<'ctx>>) -> InstructionValue<'ctx>;

    fn unconditional_branch(
        &self,
        destination_block: BasicBlock<'ctx>,
    ) -> InstructionValue<'ctx>;

    fn conditional_branch(
        &self,
        comparison: IntValue<'ctx>,
        then_block: BasicBlock<'ctx>,
        else_block: BasicBlock<'ctx>,
    ) -> InstructionValue<'ctx>;

    fn switch(
        &self,
        value: IntValue<'ctx>,
        else_block: BasicBlock<'ctx>,
        cases: &[(IntValue<'ctx>, BasicBlock<'ctx>)],
    ) -> InstructionValue<'ctx>;

    fn unreachable(&self) -> InstructionValue<'ctx>;

    fn phi<T: BasicType<'ctx>>(&self, type_: T, name: &str) -> PhiValue<'ctx>;

    // --- Integer arithmetic ---
    fn int_add<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T;
    fn int_sub<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T;
    fn int_mul<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T;
    fn int_neg<T: IntMathValue<'ctx>>(&self, value: T, name: &str) -> T;
    fn int_signed_div<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T;
    fn int_unsigned_div<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T;
    fn int_signed_rem<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T;
    fn int_unsigned_rem<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T;

    // --- Bitwise ---
    fn and<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T;
    fn or<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T;
    fn xor<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T;
    fn not<T: IntMathValue<'ctx>>(&self, value: T, name: &str) -> T;
    fn left_shift<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T;
    fn right_shift<T: IntMathValue<'ctx>>(
        &self,
        lhs: T,
        rhs: T,
        sign_extend: bool,
        name: &str,
    ) -> T;

    // --- Integer casts ---
    fn int_s_extend<T: IntMathValue<'ctx>>(
        &self,
        int_value: T,
        int_type: T::BaseType,
        name: &str,
    ) -> T;
    fn int_z_extend<T: IntMathValue<'ctx>>(
        &self,
        int_value: T,
        int_type: T::BaseType,
        name: &str,
    ) -> T;
    fn int_s_extend_or_bit_cast<T: IntMathValue<'ctx>>(
        &self,
        int_value: T,
        int_type: T::BaseType,
        name: &str,
    ) -> T;
    fn int_z_extend_or_bit_cast<T: IntMathValue<'ctx>>(
        &self,
        int_value: T,
        int_type: T::BaseType,
        name: &str,
    ) -> T;
    fn int_truncate<T: IntMathValue<'ctx>>(
        &self,
        int_value: T,
        int_type: T::BaseType,
        name: &str,
    ) -> T;
    fn int_truncate_or_bit_cast<T: IntMathValue<'ctx>>(
        &self,
        int_value: T,
        int_type: T::BaseType,
        name: &str,
    ) -> T;

    // --- Comparisons ---
    fn int_compare<T: IntMathValue<'ctx>>(
        &self,
        op: IntPredicate,
        lhs: T,
        rhs: T,
        name: &str,
    ) -> <T::BaseType as IntMathType<'ctx>>::ValueType;

    fn float_compare<T: FloatMathValue<'ctx>>(
        &self,
        op: FloatPredicate,
        lhs: T,
        rhs: T,
        name: &str,
    ) -> <<T::BaseType as FloatMathType<'ctx>>::MathConvType as IntMathType<'ctx>>::ValueType;

    // --- Float arithmetic ---
    fn float_sub<T: FloatMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T;
    fn float_mul<T: FloatMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T;
    fn float_div<T: FloatMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T;
    fn float_rem<T: FloatMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T;
    fn float_neg<T: FloatMathValue<'ctx>>(&self, value: T, name: &str) -> T;

    // --- Float casts ---
    fn float_ext<T: FloatMathValue<'ctx>>(
        &self,
        float: T,
        float_type: T::BaseType,
        name: &str,
    ) -> T;
    fn float_trunc<T: FloatMathValue<'ctx>>(
        &self,
        float: T,
        float_type: T::BaseType,
        name: &str,
    ) -> T;
    fn float_cast<T: FloatMathValue<'ctx>>(
        &self,
        float: T,
        float_type: T::BaseType,
        name: &str,
    ) -> T;
    fn float_to_signed_int<T: FloatMathValue<'ctx>>(
        &self,
        float: T,
        int_type: <T::BaseType as FloatMathType<'ctx>>::MathConvType,
        name: &str,
    ) -> <<T::BaseType as FloatMathType<'ctx>>::MathConvType as IntMathType<'ctx>>::ValueType;
    fn signed_int_to_float<T: IntMathValue<'ctx>>(
        &self,
        int: T,
        float_type: <T::BaseType as IntMathType<'ctx>>::MathConvType,
        name: &str,
    ) -> <<T::BaseType as IntMathType<'ctx>>::MathConvType as FloatMathType<'ctx>>::ValueType;
    fn unsigned_int_to_float<T: IntMathValue<'ctx>>(
        &self,
        int: T,
        float_type: <T::BaseType as IntMathType<'ctx>>::MathConvType,
        name: &str,
    ) -> <<T::BaseType as IntMathType<'ctx>>::MathConvType as FloatMathType<'ctx>>::ValueType;

    // --- Pointer / value casts ---
    fn bit_cast<T, V>(&self, val: V, ty: T, name: &str) -> BasicValueEnum<'ctx>
    where
        T: BasicType<'ctx>,
        V: BasicValue<'ctx>;

    fn pointer_cast<T: PointerMathValue<'ctx>>(
        &self,
        from: T,
        to: T::BaseType,
        name: &str,
    ) -> T;

    fn ptr_to_int<T: PointerMathValue<'ctx>>(
        &self,
        ptr: T,
        int_type: <T::BaseType as PointerMathType<'ctx>>::PtrConvType,
        name: &str,
    ) -> <<T::BaseType as PointerMathType<'ctx>>::PtrConvType as IntMathType<'ctx>>::ValueType;

    fn select<BV: BasicValue<'ctx>>(
        &self,
        condition: IntValue<'ctx>,
        then_value: BV,
        else_value: BV,
        name: &str,
    ) -> BasicValueEnum<'ctx>;

    fn insert_value<AV: AggregateValue<'ctx>, BV: BasicValue<'ctx>>(
        &self,
        agg: AV,
        value: BV,
        index: u32,
        name: &str,
    ) -> AggregateValueEnum<'ctx>;

    fn extract_value<AV: AggregateValue<'ctx>>(
        &self,
        agg: AV,
        index: u32,
        name: &str,
    ) -> BasicValueEnum<'ctx>;
}

#[allow(clippy::too_many_arguments)]
impl<'ctx> BuilderExt<'ctx> for Builder<'ctx> {
    fn call(
        &self,
        function: FunctionValue<'ctx>,
        args: &[BasicMetadataValueEnum<'ctx>],
        name: &str,
    ) -> CallSiteValue<'ctx> {
        if let Some(pad) = unwind_target(self, Some(function)) {
            if let Some(args) = basic_args(args) {
                let cont = next_block(self, "invoke_cont");
                let site = self.build_invoke(function, &args, cont, pad, name).unwrap();
                self.position_at_end(cont);
                return site;
            }
        }
        self.build_call(function, args, name).unwrap()
    }

    fn indirect_call(
        &self,
        function_type: FunctionType<'ctx>,
        function_pointer: PointerValue<'ctx>,
        args: &[BasicMetadataValueEnum<'ctx>],
        name: &str,
    ) -> CallSiteValue<'ctx> {
        if let Some(pad) = unwind_target(self, None) {
            if let Some(args) = basic_args(args) {
                let cont = next_block(self, "invoke_cont");
                let site = self
                    .build_indirect_invoke(function_type, function_pointer, &args, cont, pad, name)
                    .unwrap();
                self.position_at_end(cont);
                return site;
            }
        }
        self.build_indirect_call(function_type, function_pointer, args, name)
            .unwrap()
    }

    fn store<V: BasicValue<'ctx>>(
        &self,
        ptr: PointerValue<'ctx>,
        value: V,
    ) -> InstructionValue<'ctx> {
        self.build_store(ptr, value).unwrap()
    }

    fn load<T: BasicType<'ctx>>(
        &self,
        pointee_ty: T,
        ptr: PointerValue<'ctx>,
        name: &str,
    ) -> BasicValueEnum<'ctx> {
        self.build_load(pointee_ty, ptr, name).unwrap()
    }

    fn alloca<T: BasicType<'ctx>>(&self, ty: T, name: &str) -> PointerValue<'ctx> {
        self.build_alloca(ty, name).unwrap()
    }

    unsafe fn gep<T: BasicType<'ctx>>(
        &self,
        pointee_ty: T,
        ptr: PointerValue<'ctx>,
        ordered_indexes: &[IntValue<'ctx>],
        name: &str,
    ) -> PointerValue<'ctx> {
        self.build_gep(pointee_ty, ptr, ordered_indexes, name).unwrap()
    }

    unsafe fn in_bounds_gep<T: BasicType<'ctx>>(
        &self,
        pointee_ty: T,
        ptr: PointerValue<'ctx>,
        ordered_indexes: &[IntValue<'ctx>],
        name: &str,
    ) -> PointerValue<'ctx> {
        self.build_in_bounds_gep(pointee_ty, ptr, ordered_indexes, name)
            .unwrap()
    }

    fn struct_gep<T: BasicType<'ctx>>(
        &self,
        pointee_ty: T,
        ptr: PointerValue<'ctx>,
        index: u32,
        name: &str,
    ) -> PointerValue<'ctx> {
        self.build_struct_gep(pointee_ty, ptr, index, name).unwrap()
    }

    fn r#return(&self, value: Option<&dyn BasicValue<'ctx>>) -> InstructionValue<'ctx> {
        self.build_return(value).unwrap()
    }

    fn unconditional_branch(
        &self,
        destination_block: BasicBlock<'ctx>,
    ) -> InstructionValue<'ctx> {
        self.build_unconditional_branch(destination_block).unwrap()
    }

    fn conditional_branch(
        &self,
        comparison: IntValue<'ctx>,
        then_block: BasicBlock<'ctx>,
        else_block: BasicBlock<'ctx>,
    ) -> InstructionValue<'ctx> {
        self.build_conditional_branch(comparison, then_block, else_block)
            .unwrap()
    }

    fn switch(
        &self,
        value: IntValue<'ctx>,
        else_block: BasicBlock<'ctx>,
        cases: &[(IntValue<'ctx>, BasicBlock<'ctx>)],
    ) -> InstructionValue<'ctx> {
        self.build_switch(value, else_block, cases).unwrap()
    }

    fn unreachable(&self) -> InstructionValue<'ctx> {
        self.build_unreachable().unwrap()
    }

    fn phi<T: BasicType<'ctx>>(&self, type_: T, name: &str) -> PhiValue<'ctx> {
        self.build_phi(type_, name).unwrap()
    }

    fn int_add<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T {
        self.build_int_add(lhs, rhs, name).unwrap()
    }

    fn int_sub<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T {
        self.build_int_sub(lhs, rhs, name).unwrap()
    }

    fn int_mul<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T {
        self.build_int_mul(lhs, rhs, name).unwrap()
    }

    fn int_neg<T: IntMathValue<'ctx>>(&self, value: T, name: &str) -> T {
        self.build_int_neg(value, name).unwrap()
    }

    fn int_signed_div<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T {
        self.build_int_signed_div(lhs, rhs, name).unwrap()
    }

    fn int_unsigned_div<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T {
        self.build_int_unsigned_div(lhs, rhs, name).unwrap()
    }

    fn int_signed_rem<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T {
        self.build_int_signed_rem(lhs, rhs, name).unwrap()
    }

    fn int_unsigned_rem<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T {
        self.build_int_unsigned_rem(lhs, rhs, name).unwrap()
    }

    fn and<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T {
        self.build_and(lhs, rhs, name).unwrap()
    }

    fn or<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T {
        self.build_or(lhs, rhs, name).unwrap()
    }

    fn xor<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T {
        self.build_xor(lhs, rhs, name).unwrap()
    }

    fn not<T: IntMathValue<'ctx>>(&self, value: T, name: &str) -> T {
        self.build_not(value, name).unwrap()
    }

    fn left_shift<T: IntMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T {
        self.build_left_shift(lhs, rhs, name).unwrap()
    }

    fn right_shift<T: IntMathValue<'ctx>>(
        &self,
        lhs: T,
        rhs: T,
        sign_extend: bool,
        name: &str,
    ) -> T {
        self.build_right_shift(lhs, rhs, sign_extend, name).unwrap()
    }

    fn int_s_extend<T: IntMathValue<'ctx>>(
        &self,
        int_value: T,
        int_type: T::BaseType,
        name: &str,
    ) -> T {
        self.build_int_s_extend(int_value, int_type, name).unwrap()
    }

    fn int_z_extend<T: IntMathValue<'ctx>>(
        &self,
        int_value: T,
        int_type: T::BaseType,
        name: &str,
    ) -> T {
        self.build_int_z_extend(int_value, int_type, name).unwrap()
    }

    fn int_s_extend_or_bit_cast<T: IntMathValue<'ctx>>(
        &self,
        int_value: T,
        int_type: T::BaseType,
        name: &str,
    ) -> T {
        self.build_int_s_extend_or_bit_cast(int_value, int_type, name)
            .unwrap()
    }

    fn int_z_extend_or_bit_cast<T: IntMathValue<'ctx>>(
        &self,
        int_value: T,
        int_type: T::BaseType,
        name: &str,
    ) -> T {
        self.build_int_z_extend_or_bit_cast(int_value, int_type, name)
            .unwrap()
    }

    fn int_truncate<T: IntMathValue<'ctx>>(
        &self,
        int_value: T,
        int_type: T::BaseType,
        name: &str,
    ) -> T {
        self.build_int_truncate(int_value, int_type, name).unwrap()
    }

    fn int_truncate_or_bit_cast<T: IntMathValue<'ctx>>(
        &self,
        int_value: T,
        int_type: T::BaseType,
        name: &str,
    ) -> T {
        self.build_int_truncate_or_bit_cast(int_value, int_type, name)
            .unwrap()
    }

    fn int_compare<T: IntMathValue<'ctx>>(
        &self,
        op: IntPredicate,
        lhs: T,
        rhs: T,
        name: &str,
    ) -> <T::BaseType as IntMathType<'ctx>>::ValueType {
        self.build_int_compare(op, lhs, rhs, name).unwrap()
    }

    fn float_compare<T: FloatMathValue<'ctx>>(
        &self,
        op: FloatPredicate,
        lhs: T,
        rhs: T,
        name: &str,
    ) -> <<T::BaseType as FloatMathType<'ctx>>::MathConvType as IntMathType<'ctx>>::ValueType {
        self.build_float_compare(op, lhs, rhs, name).unwrap()
    }

    fn float_sub<T: FloatMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T {
        self.build_float_sub(lhs, rhs, name).unwrap()
    }

    fn float_mul<T: FloatMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T {
        self.build_float_mul(lhs, rhs, name).unwrap()
    }

    fn float_div<T: FloatMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T {
        self.build_float_div(lhs, rhs, name).unwrap()
    }

    fn float_rem<T: FloatMathValue<'ctx>>(&self, lhs: T, rhs: T, name: &str) -> T {
        self.build_float_rem(lhs, rhs, name).unwrap()
    }

    fn float_neg<T: FloatMathValue<'ctx>>(&self, value: T, name: &str) -> T {
        self.build_float_neg(value, name).unwrap()
    }

    fn float_ext<T: FloatMathValue<'ctx>>(
        &self,
        float: T,
        float_type: T::BaseType,
        name: &str,
    ) -> T {
        self.build_float_ext(float, float_type, name).unwrap()
    }

    fn float_trunc<T: FloatMathValue<'ctx>>(
        &self,
        float: T,
        float_type: T::BaseType,
        name: &str,
    ) -> T {
        self.build_float_trunc(float, float_type, name).unwrap()
    }

    fn float_cast<T: FloatMathValue<'ctx>>(
        &self,
        float: T,
        float_type: T::BaseType,
        name: &str,
    ) -> T {
        self.build_float_cast(float, float_type, name).unwrap()
    }

    fn float_to_signed_int<T: FloatMathValue<'ctx>>(
        &self,
        float: T,
        int_type: <T::BaseType as FloatMathType<'ctx>>::MathConvType,
        name: &str,
    ) -> <<T::BaseType as FloatMathType<'ctx>>::MathConvType as IntMathType<'ctx>>::ValueType {
        self.build_float_to_signed_int(float, int_type, name).unwrap()
    }

    fn signed_int_to_float<T: IntMathValue<'ctx>>(
        &self,
        int: T,
        float_type: <T::BaseType as IntMathType<'ctx>>::MathConvType,
        name: &str,
    ) -> <<T::BaseType as IntMathType<'ctx>>::MathConvType as FloatMathType<'ctx>>::ValueType {
        self.build_signed_int_to_float(int, float_type, name).unwrap()
    }

    fn unsigned_int_to_float<T: IntMathValue<'ctx>>(
        &self,
        int: T,
        float_type: <T::BaseType as IntMathType<'ctx>>::MathConvType,
        name: &str,
    ) -> <<T::BaseType as IntMathType<'ctx>>::MathConvType as FloatMathType<'ctx>>::ValueType {
        self.build_unsigned_int_to_float(int, float_type, name).unwrap()
    }

    fn bit_cast<T, V>(&self, val: V, ty: T, name: &str) -> BasicValueEnum<'ctx>
    where
        T: BasicType<'ctx>,
        V: BasicValue<'ctx>,
    {
        self.build_bit_cast(val, ty, name).unwrap()
    }

    fn pointer_cast<T: PointerMathValue<'ctx>>(
        &self,
        from: T,
        to: T::BaseType,
        name: &str,
    ) -> T {
        self.build_pointer_cast(from, to, name).unwrap()
    }

    fn ptr_to_int<T: PointerMathValue<'ctx>>(
        &self,
        ptr: T,
        int_type: <T::BaseType as PointerMathType<'ctx>>::PtrConvType,
        name: &str,
    ) -> <<T::BaseType as PointerMathType<'ctx>>::PtrConvType as IntMathType<'ctx>>::ValueType {
        self.build_ptr_to_int(ptr, int_type, name).unwrap()
    }

    fn select<BV: BasicValue<'ctx>>(
        &self,
        condition: IntValue<'ctx>,
        then_value: BV,
        else_value: BV,
        name: &str,
    ) -> BasicValueEnum<'ctx> {
        self.build_select(condition, then_value, else_value, name).unwrap()
    }

    fn insert_value<AV: AggregateValue<'ctx>, BV: BasicValue<'ctx>>(
        &self,
        agg: AV,
        value: BV,
        index: u32,
        name: &str,
    ) -> AggregateValueEnum<'ctx> {
        self.build_insert_value(agg, value, index, name).unwrap()
    }

    fn extract_value<AV: AggregateValue<'ctx>>(
        &self,
        agg: AV,
        index: u32,
        name: &str,
    ) -> BasicValueEnum<'ctx> {
        self.build_extract_value(agg, index, name).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::UNWINDING_RUNTIME_FNS;

    #[test]
    fn the_unwinding_list_includes_macro_generated_runtime_functions() {
        for name in ["lin_flat_array_get_u8", "lin_flat_array_set_u8", "lin_flat_array_get_i32", "lin_flat_array_set_i32", "lin_flat_array_get_f64", "lin_parse_int32_at", "lin_parse_int32_range", "lin_parse_uint8_field_at"] {
            assert!(UNWINDING_RUNTIME_FNS.binary_search(&name).is_ok(), "{name} can fault but is not in the list");
        }
    }

    #[test]
    fn every_literal_c_unwind_runtime_function_is_listed() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../lin-runtime/src");
        let mut stack = vec![src];
        let mut missing = Vec::new();
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let text = std::fs::read_to_string(&p).unwrap();
                    for (i, _) in text.match_indices("extern \"C-unwind\" fn lin_") {
                        let rest = &text[i + "extern \"C-unwind\" fn ".len()..];
                        let n: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                        if UNWINDING_RUNTIME_FNS.binary_search(&n.as_str()).is_err() {
                            missing.push(n);
                        }
                    }
                }
            }
        }
        assert!(missing.is_empty(), "C-unwind runtime functions missing from the list: {missing:?}");
    }
}
