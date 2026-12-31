//! Calls of functions which write no list header (`lin_ir::list_headers`) are marked as not aliasing
//! the header loads, so a loop around such a call keeps a list's length and data pointer in registers.
//! This is done after the main pipeline: inlining into a caller which unwinds turns a call into an
//! `invoke` and drops the metadata, while the attribute on the callee stays.

use inkwell::module::Module;
use inkwell::targets::TargetMachine;
use inkwell::values::{AsValueRef, FunctionValue, InstructionOpcode, InstructionValue, MetadataValue};
use inkwell::attributes::AttributeLoc;

pub(crate) const KEEPS_HEADERS: &str = "lin-keeps-headers";

/// Hoisting what the marks free, then merging the bounds checks which now compare the same values.
const PASSES: &std::ffi::CStr = c"function(loop-mssa(licm),gvn)";

pub(crate) fn hoist_past_calls<'ctx>(
    module: &Module<'ctx>,
    machine: &TargetMachine,
    scope: MetadataValue<'ctx>,
) -> Result<(), String> {
    let noalias = module.get_context().get_kind_id("noalias");
    let mut marked: Vec<FunctionValue<'ctx>> = Vec::new();
    let alias_scope = module.get_context().get_kind_id("alias.scope");
    for function in module.get_functions() {
        let instructions = || function.get_basic_blocks().into_iter().flat_map(|b| b.get_instructions());
        // Only a function which reads a header has anything to gain, and running the passes again on
        // others changes code for no reason.
        if !instructions().any(|i| i.get_opcode() == InstructionOpcode::Load && i.get_metadata(alias_scope).is_some()) {
            continue;
        }
        let mut found = false;
        for inst in instructions().filter(|i| calls_a_keeper(*i, function)) {
            let _ = inst.set_metadata(scope, noalias);
            found = true;
        }
        if found {
            marked.push(function);
        }
    }
    for function in marked {
        // SAFETY: the function, the machine and the options all outlive the call.
        let error = unsafe {
            let options = llvm_sys::transforms::pass_builder::LLVMCreatePassBuilderOptions();
            let error = llvm_sys::transforms::pass_builder::LLVMRunPassesOnFunction(
                function.as_value_ref(),
                PASSES.as_ptr(),
                machine.as_mut_ptr(),
                options,
            );
            llvm_sys::transforms::pass_builder::LLVMDisposePassBuilderOptions(options);
            error
        };
        if !error.is_null() {
            return Err("the passes hoisting list headers failed".into());
        }
    }
    Ok(())
}

/// A call of another such function. A function's calls of itself are left unmarked: what hoisting
/// past one frees stays live across the recursion, which costs more than reading it again.
fn calls_a_keeper<'ctx>(inst: InstructionValue<'ctx>, caller: FunctionValue<'ctx>) -> bool {
    if !matches!(inst.get_opcode(), InstructionOpcode::Call | InstructionOpcode::Invoke) {
        return false;
    }
    // SAFETY: `inst` is a call or an invoke.
    let callee = unsafe { llvm_sys::core::LLVMGetCalledValue(inst.as_value_ref()) };
    // SAFETY: any value may be asked whether it is a function.
    let function = unsafe { llvm_sys::core::LLVMIsAFunction(callee) };
    // SAFETY: a non-null answer is a function of this module.
    unsafe { FunctionValue::new(function) }
        .is_some_and(|f| f != caller && f.get_string_attribute(AttributeLoc::Function, KEEPS_HEADERS).is_some())
}
