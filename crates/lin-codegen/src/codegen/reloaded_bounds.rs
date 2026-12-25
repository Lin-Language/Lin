//! An `Int32` index is tested as `zext(i) <u umin(len, 2^31)` (`Codegen::index_bound`). For any length below
//! 2^63 that is the same test as `sext(i) <u len`: a negative index is at least 2^31 zero-extended and at
//! least 2^63 sign-extended. The first form shares one clamp between its compares, the second pays an
//! extension in each, and this pass over the optimised module picks the cheaper for each clamp: it keeps a
//! clamp that a loop reuses or that serves more compares than it costs instructions, and otherwise removes
//! it. An index that passes is non-negative, so the zero-extension the element address takes has the same
//! value.

use inkwell::basic_block::BasicBlock;
use inkwell::builder::Builder;
use indexmap::IndexMap;
use inkwell::context::ContextRef;
use inkwell::module::Module;
use inkwell::values::{AsValueRef, BasicValueEnum, InstructionOpcode, InstructionValue, IntValue};
use inkwell::IntPredicate;
use std::collections::HashSet;

const CLAMP: u64 = 1 << 31;
/// Instructions that computing a clamp takes (the limit, the compare, the conditional move); it holds a
/// register besides.
const CLAMP_COST: usize = 3;

pub(crate) fn rewrite(context: ContextRef<'_>, module: &Module<'_>) {
    let builder = context.create_builder();
    for function in module.get_functions() {
        let mut clamps: IndexMap<_, Vec<_>> = IndexMap::new();
        for block in function.get_basic_blocks() {
            for compare in block.get_instructions() {
                if compare.get_opcode() != InstructionOpcode::ICmp {
                    continue;
                }
                if let Some(test) = clamped_test(compare) {
                    clamps.entry(test.bound.as_value_ref()).or_default().push((block, compare, test));
                }
            }
        }
        for tests in clamps.into_values() {
            let remove = worth_removing(&tests);
            for (_, compare, test) in tests {
                if test.non_negative || remove {
                    replace(&builder, compare, &test);
                }
            }
        }
    }
}

/// Whether one clamp's compares are cheaper without it. Only an index that may be negative needs an
/// extension, and the clamp goes only if nothing else uses it.
fn worth_removing<'ctx>(tests: &[(BasicBlock<'ctx>, InstructionValue<'ctx>, ClampedTest<'ctx>)]) -> bool {
    let bound = tests[0].2.bound;
    let uses = std::iter::successors(bound.get_first_use(), |one| one.get_next_use()).count();
    let extensions = tests.iter().filter(|(_, _, test)| !test.non_negative).count();
    uses == tests.len() && extensions <= CLAMP_COST && !tests.iter().any(|(block, _, test)| computed_once(*block, test.bound_block))
}

struct ClampedTest<'ctx> {
    /// The zero-extended index, and the instruction that extends it.
    index: IntValue<'ctx>,
    extension: InstructionValue<'ctx>,
    len: IntValue<'ctx>,
    bound: InstructionValue<'ctx>,
    bound_block: BasicBlock<'ctx>,
    /// The optimiser proved the index non-negative, so it compares with the length as it is.
    non_negative: bool,
    index_first: bool,
    predicate: IntPredicate,
}

fn int_operand<'ctx>(inst: InstructionValue<'ctx>, at: u32) -> Option<IntValue<'ctx>> {
    match inst.get_operand(at)?.value()? {
        BasicValueEnum::IntValue(value) => Some(value),
        _ => None,
    }
}

fn is_const(value: IntValue<'_>, expected: u64) -> bool {
    value.get_zero_extended_constant() == Some(expected)
}

/// `index <u bound` or `index >=u bound`, with the operands in either order.
fn clamped_test<'ctx>(compare: InstructionValue<'ctx>) -> Option<ClampedTest<'ctx>> {
    use IntPredicate::{UGE, UGT, ULE, ULT};
    let predicate = compare.get_icmp_predicate()?;
    let (lhs, rhs) = (int_operand(compare, 0)?, int_operand(compare, 1)?);
    [(lhs, rhs, true, [ULT, UGE]), (rhs, lhs, false, [UGT, ULE])].into_iter().find_map(|(index, bound, index_first, exact)| {
        if !exact.contains(&predicate) {
            return None;
        }
        let bound = bound.as_instruction()?;
        let len = clamped_length(bound)?;
        let extension = index.as_instruction()?;
        let non_negative = match extension.get_opcode() {
            InstructionOpcode::ZExt if int_operand(extension, 0)?.get_type().get_bit_width() == 32 => {
                unsafe { llvm_sys::core::LLVMGetNNeg(extension.as_value_ref()) != 0 }
            }
            InstructionOpcode::And if int_operand(extension, 1).is_some_and(|mask| is_const(mask, u32::MAX as u64)) => false,
            _ => return None,
        };
        Some(ClampedTest { index, extension, len, bound, bound_block: bound.get_parent()?, non_negative, index_first, predicate })
    })
}

/// The length of a `umin(len, 2^31)`, written as the intrinsic or as a select.
fn clamped_length<'ctx>(bound: InstructionValue<'ctx>) -> Option<IntValue<'ctx>> {
    match bound.get_opcode() {
        InstructionOpcode::Call => {
            let callee = bound.get_operand(bound.get_num_operands() - 1)?.value()?;
            let is_umin = matches!(callee, BasicValueEnum::PointerValue(f) if f.get_name().to_bytes() == b"llvm.umin.i64");
            (is_umin && is_const(int_operand(bound, 1)?, CLAMP)).then(|| int_operand(bound, 0))?
        }
        InstructionOpcode::Select => {
            let condition = int_operand(bound, 0)?.as_instruction()?;
            let len = int_operand(bound, 1)?;
            (is_const(int_operand(bound, 2)?, CLAMP)
                && condition.get_icmp_predicate() == Some(IntPredicate::ULT)
                && int_operand(condition, 0)? == len
                && is_const(int_operand(condition, 1)?, CLAMP))
            .then_some(len)
        }
        _ => None,
    }
}

/// Whether some loop around `compare` goes round without passing `bound`.
fn computed_once<'ctx>(compare: BasicBlock<'ctx>, bound: BasicBlock<'ctx>) -> bool {
    if compare == bound {
        return false;
    }
    let mut pending = vec![compare];
    let mut seen = HashSet::new();
    while let Some(block) = pending.pop() {
        let Some(terminator) = block.get_terminator() else { continue };
        for operand in terminator.get_operands().flatten() {
            let Some(next) = operand.block() else { continue };
            if next == compare {
                return true;
            }
            if next != bound && seen.insert(next) {
                pending.push(next);
            }
        }
    }
    false
}

fn replace<'ctx>(builder: &Builder<'ctx>, compare: InstructionValue<'ctx>, test: &ClampedTest<'ctx>) {
    builder.position_before(&compare);
    let index = if test.non_negative {
        test.index
    } else {
        let source = int_operand(test.extension, 0).expect("matched by clamped_test");
        let narrow = if test.extension.get_opcode() == InstructionOpcode::And {
            let i32_ty = test.len.get_type().get_context().i32_type();
            builder.build_int_truncate(source, i32_ty, "idx_low").expect("positioned")
        } else {
            source
        };
        builder.build_int_s_extend(narrow, test.len.get_type(), "idx_sx").expect("positioned")
    };
    let (lhs, rhs) = if test.index_first { (index, test.len) } else { (test.len, index) };
    let new = builder.build_int_compare(test.predicate, lhs, rhs, "idx_in_len").expect("positioned");
    let new = new.as_instruction().expect("neither operand of the compare is constant");
    compare.replace_all_uses_with(&new);
    compare.erase_from_basic_block();
}
