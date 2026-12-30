//! The functions of a module which write no list header: neither they nor what they call can push to,
//! resize, replace the storage of or freeze any list, through whatever name. A header loaded before a
//! call of one of them therefore still holds after it, and LLVM is told so.
//!
//! An instruction not listed here, and a call of anything else, counts as writing every header. A
//! release may free a list, but not one whose header the caller goes on to read through a pointer it
//! loaded before the call: it holds that list itself, or loads the pointer again, from memory the call
//! may have written.

use crate::ir::{CallTarget, FuncId, Instruction, Intrinsic, LinFunction, LinModule};
use lin_check::types::Type;
use std::collections::HashSet;

/// `keeping_symbols` names the functions of the modules compiled before this one which keep headers,
/// and gains those of this module.
pub fn keeping_functions(module: &LinModule, keeping_symbols: &mut HashSet<String>) -> HashSet<FuncId> {
    let mut keeping: HashSet<FuncId> = module
        .functions
        .iter()
        .filter(|f| f.blocks.iter().all(|b| b.instructions.iter().all(|i| writes_none(i, keeping_symbols))))
        .map(|f| f.id)
        .collect();
    // Recursion is taken to keep them until a call shows otherwise.
    loop {
        let lost: Vec<FuncId> = module
            .functions
            .iter()
            .filter(|f| keeping.contains(&f.id) && !calls(f).all(|callee| keeping.contains(&callee)))
            .map(|f| f.id)
            .collect();
        if lost.is_empty() {
            break;
        }
        for id in lost {
            keeping.remove(&id);
        }
    }
    keeping_symbols.extend(module.functions.iter().filter(|f| keeping.contains(&f.id)).filter_map(|f| f.name.clone()));
    keeping
}

fn calls(f: &LinFunction) -> impl Iterator<Item = FuncId> + '_ {
    f.blocks.iter().flat_map(|b| &b.instructions).filter_map(|i| match i {
        Instruction::Call { callee: CallTarget::Direct(id), .. } => Some(*id),
        _ => None,
    })
}

fn is_scalar(ty: &Type) -> bool {
    ty.is_numeric() || matches!(ty, Type::Bool | Type::Null)
}

fn writes_none(instr: &Instruction, keeping_symbols: &HashSet<String>) -> bool {
    match instr {
        Instruction::Const { .. }
        | Instruction::Copy { .. }
        | Instruction::Phi { .. }
        | Instruction::Unary { .. }
        | Instruction::Bind { .. }
        | Instruction::FieldSet { .. }
        | Instruction::GlobalValGet { .. }
        | Instruction::CellGet { .. }
        | Instruction::CellSet { .. }
        | Instruction::MakeCell { .. }
        | Instruction::FreeCell { .. }
        | Instruction::EnvCapture { .. }
        | Instruction::Retain { .. }
        | Instruction::Release { .. }
        | Instruction::DebugDeclare { .. }
        | Instruction::Panic { .. }
        | Instruction::Call { callee: CallTarget::Direct(_), .. }
        | Instruction::CallIntrinsic { intrinsic: Intrinsic::Length, .. } => true,
        Instruction::Binary { operand_ty, .. } => is_scalar(operand_ty),
        // Other coercions may rebuild a list.
        Instruction::Coerce { from_ty, to_ty, .. } => is_scalar(from_ty) && is_scalar(to_ty),
        Instruction::Index { obj_ty, .. } => matches!(obj_ty, Type::Array(_) | Type::Object { .. }),
        Instruction::FieldGet { obj_ty, .. } => matches!(obj_ty, Type::Object { .. }),
        Instruction::SealedArrayFieldGet { .. } => true,
        // An element of a list of numbers is written where it is.
        Instruction::IndexSet { obj_ty: Type::Array(elem), .. } => is_scalar(elem),
        Instruction::Call { callee: CallTarget::Named(name), .. } => {
            name.starts_with("lin_narrow_") || keeping_symbols.contains(name)
        }
        _ => false,
    }
}
