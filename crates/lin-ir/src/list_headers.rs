//! The functions of a module which write no list header: neither they nor what they call can push to,
//! resize, replace the storage of or freeze any list, through whatever name. A header loaded before a
//! call of one of them therefore still holds after it, and LLVM is told so.
//!
//! An instruction not listed here, and a call of anything else, counts as writing every header. A
//! release may free a list, but not one whose header the caller goes on to read through a pointer it
//! loaded before the call: it holds that list itself, or loads the pointer again, from memory the call
//! may have written.

use crate::ir::{BlockId, CallTarget, FuncId, Instruction, Intrinsic, LinFunction, LinModule};
use lin_check::types::Type;
use std::collections::HashSet;

/// `symbol_keeps` answers for a call by name, of a function outside this module. It must answer for
/// the symbol the call resolves to: a `LinFunction`'s name need not be the symbol it is emitted as, and
/// two functions may share one.
pub fn keeping_functions(module: &LinModule, symbol_keeps: &dyn Fn(&str) -> bool) -> HashSet<FuncId> {
    let mut keeping: HashSet<FuncId> = module
        .functions
        .iter()
        .filter(|f| f.blocks.iter().all(|b| b.instructions.iter().all(|i| writes_none(i, symbol_keeps))))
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
            return keeping;
        }
        for id in lost {
            keeping.remove(&id);
        }
    }
}

/// Whether the blocks `body` of `f` write no list header, `keeping` being [`keeping_functions`].
pub fn blocks_keep(f: &LinFunction, body: &[BlockId], keeping: &HashSet<FuncId>, symbol_keeps: &dyn Fn(&str) -> bool) -> bool {
    f.blocks.iter().filter(|b| body.contains(&b.id)).flat_map(|b| &b.instructions).all(|i| {
        writes_none(i, symbol_keeps)
            && !matches!(i, Instruction::Call { callee: CallTarget::Direct(id), .. } if !keeping.contains(id))
    })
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

/// A value which is a number, boolean or null, boxed or not: converting and comparing one reaches no
/// list.
fn is_scalar_or_nullable(ty: &Type) -> bool {
    is_scalar(ty) || matches!(ty, Type::Union(variants) if variants.iter().all(is_scalar))
}

fn writes_none(instr: &Instruction, symbol_keeps: &dyn Fn(&str) -> bool) -> bool {
    match instr {
        Instruction::Const { .. }
        | Instruction::Copy { .. }
        | Instruction::Phi { .. }
        | Instruction::Unary { .. }
        | Instruction::Bind { .. }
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
        | Instruction::RangeInBounds { .. }
        | Instruction::PrefetchElem { .. }
        | Instruction::PrefetchChain { .. }
        | Instruction::Call { callee: CallTarget::Direct(_), .. }
        | Instruction::CallIntrinsic { intrinsic: Intrinsic::Length, .. } => true,
        Instruction::Binary { operand_ty, .. } => is_scalar_or_nullable(operand_ty),
        // Testing for a number, boolean or null reads a tag.
        Instruction::IsType { ty, .. } => is_scalar_or_nullable(ty),
        // Other coercions may rebuild a list. Boxing a scalar, or reading one out of a box, cannot.
        Instruction::Coerce { from_ty, to_ty, .. } => is_scalar_or_nullable(from_ty) || is_scalar_or_nullable(to_ty),
        Instruction::Index { obj_ty, .. } => matches!(obj_ty, Type::Array(_) | Type::Object { .. }),
        Instruction::FieldGet { obj_ty, .. } => matches!(obj_ty, Type::Object { .. }),
        Instruction::SealedArrayFieldGet { .. } => true,
        // Storing a list in a container with an element shape may repack the list where it is.
        Instruction::FieldSet { val_ty, .. } => is_scalar(val_ty),
        // An element of a list of numbers is written where it is.
        Instruction::IndexSet { obj_ty: Type::Array(elem), .. } => is_scalar(elem),
        Instruction::Call { callee: CallTarget::Named(name), .. } => symbol_keeps(name),
        _ => false,
    }
}
