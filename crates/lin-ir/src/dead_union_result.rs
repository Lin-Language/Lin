//! Dead boxed-union results, removed on the lowered IR before any ownership pass.
//!
//! A `match` or `if` in statement position still joins its arm values in a `Phi` of the branches' common
//! union type, boxing each scalar arm value into it (`Coerce`) although nothing reads the result. Every
//! executed arm then allocates a box that the ownership pass releases straight away.
//!
//! Only that exact shape is removed: a union-typed `Phi` nobody uses whose every incoming value is a
//! scalar-into-union `Coerce` used by nothing else, then the unused `Copy`/`Const` chain that fed those
//! coerces. A `Phi` merging reference-counted values, or any instruction with an effect (a call, a store,
//! a checked conversion), is kept: the ownership pass models those through the join itself.

use std::collections::{HashMap, HashSet};

use lin_check::types::Type;

use crate::ir::*;

pub fn run(module: &mut LinModule) {
    for func in &mut module.functions {
        run_function(func);
    }
}

/// A value with no reference count: a scalar, `Bool`, `Null`, or a union of only those.
fn plain_scalar(ty: &Type) -> bool {
    match ty {
        Type::Union(ms) => ms.iter().all(plain_scalar),
        t => t.is_flat_scalar() || matches!(t, Type::Bool | Type::Null | Type::IntLit(_)),
    }
}

fn scalar_into_union(from: &Type, to: &Type) -> bool {
    plain_scalar(from)
        && matches!(to, Type::Union(_))
        && crate::lower::is_union_ty(to)
}

fn run_function(func: &mut LinFunction) {
    let mut uses: HashMap<Temp, usize> = HashMap::new();
    let mut defs: HashMap<Temp, usize> = HashMap::new();
    let mut def_instr: HashMap<Temp, Instruction> = HashMap::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            for t in crate::liveness::instr_use_def(instr).0 {
                *uses.entry(t).or_default() += 1;
            }
            // A debug declaration keeps its value alive for the debugger.
            if let Instruction::DebugDeclare { temp, .. } = instr {
                *uses.entry(*temp).or_default() += 1;
            }
            for d in crate::liveness::instr_use_def(instr).1 {
                *defs.entry(d).or_default() += 1;
                def_instr.insert(d, instr.clone());
            }
        }
        for t in crate::liveness::terminator_uses(&block.terminator) {
            *uses.entry(t).or_default() += 1;
        }
    }
    let used = |t: &Temp| uses.get(t).copied().unwrap_or(0);
    let single_def = |t: &Temp| defs.get(t).copied() == Some(1);

    let mut dead: HashSet<Temp> = HashSet::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            let Instruction::Phi { dst, ty, incomings } = instr else { continue };
            if used(dst) != 0 || !single_def(dst) || !crate::lower::is_union_ty(ty) || incomings.is_empty() {
                continue;
            }
            let all_boxed_scalars = incomings.iter().all(|(t, _)| {
                single_def(t)
                    && used(t) == 1
                    && matches!(def_instr.get(t), Some(Instruction::Coerce { from_ty, to_ty, .. }) if scalar_into_union(from_ty, to_ty))
            });
            if !all_boxed_scalars {
                continue;
            }
            dead.insert(*dst);
            for (t, _) in incomings {
                dead.insert(*t);
                // The pure scalar source of a removed box goes with it when nothing else reads it.
                let mut src = match def_instr.get(t) {
                    Some(Instruction::Coerce { src, .. }) => Some(*src),
                    _ => None,
                };
                while let Some(s) = src.take() {
                    if used(&s) != 1 || !single_def(&s) {
                        break;
                    }
                    match def_instr.get(&s) {
                        Some(Instruction::Const { .. }) => {
                            dead.insert(s);
                        }
                        Some(Instruction::Copy { src: next, .. }) => {
                            dead.insert(s);
                            src = Some(*next);
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    if dead.is_empty() {
        return;
    }
    for block in &mut func.blocks {
        let keep_spans = block.instr_spans.len() == block.instructions.len();
        let mut spans = std::mem::take(&mut block.instr_spans).into_iter();
        let mut kept_spans = Vec::new();
        block.instructions.retain(|instr| {
            let span = if keep_spans { spans.next() } else { None };
            let drop = match instr {
                Instruction::Phi { dst, .. } | Instruction::Coerce { dst, .. } | Instruction::Const { dst, .. } | Instruction::Copy { dst, .. } => dead.contains(dst),
                _ => false,
            };
            if !drop {
                if let Some(s) = span {
                    kept_spans.push(s);
                }
            }
            !drop
        });
        block.instr_spans = if keep_spans { kept_spans } else { Vec::new() };
    }
}
