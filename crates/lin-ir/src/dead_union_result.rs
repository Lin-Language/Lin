//! Dead boxed-union results, removed on the lowered IR before any ownership pass.
//!
//! A `match` or `if` in statement position still joins its arm values in a `Phi` of the branches' common
//! union type, boxing each scalar arm value into it (`Coerce`) although nothing reads the result. Every
//! executed arm then allocates a box that the ownership pass releases straight away. An unused `Phi`, an
//! unused scalar-into-union `Coerce`, and the unused `Copy`/`Const` left behind are pure, so they are
//! deleted (to a fixed point: removing the `Phi` frees the `Coerce`s that fed it). Anything with an effect
//! (a call, a store, a checked conversion) is kept; the ownership pass releases an unused result itself.

use std::collections::HashMap;

use lin_check::types::Type;

use crate::ir::*;

pub fn run(module: &mut LinModule) {
    for func in &mut module.functions {
        run_function(func);
    }
}

fn scalar_into_union(from: &Type, to: &Type) -> bool {
    (from.is_flat_scalar() || matches!(from, Type::Bool | Type::Null | Type::IntLit(_)))
        && matches!(to, Type::Union(_))
        && crate::lower::is_union_ty(to)
}

fn removable(instr: &Instruction) -> Option<Temp> {
    match instr {
        Instruction::Phi { dst, .. } | Instruction::Copy { dst, .. } | Instruction::Const { dst, .. } => Some(*dst),
        Instruction::Coerce { dst, from_ty, to_ty, .. } if scalar_into_union(from_ty, to_ty) => Some(*dst),
        _ => None,
    }
}

fn run_function(func: &mut LinFunction) {
    loop {
        let mut uses: HashMap<Temp, usize> = HashMap::new();
        for block in &func.blocks {
            for instr in &block.instructions {
                for t in crate::liveness::instr_use_def(instr).0 {
                    *uses.entry(t).or_default() += 1;
                }
            }
            for t in crate::liveness::terminator_uses(&block.terminator) {
                *uses.entry(t).or_default() += 1;
            }
        }
        let mut changed = false;
        for block in &mut func.blocks {
            let keep_spans = block.instr_spans.len() == block.instructions.len();
            let mut i = 0;
            while i < block.instructions.len() {
                let dead = removable(&block.instructions[i]).is_some_and(|d| uses.get(&d).copied().unwrap_or(0) == 0);
                if dead {
                    block.instructions.remove(i);
                    if keep_spans {
                        block.instr_spans.remove(i);
                    }
                    changed = true;
                } else {
                    i += 1;
                }
            }
        }
        if !changed {
            return;
        }
    }
}
