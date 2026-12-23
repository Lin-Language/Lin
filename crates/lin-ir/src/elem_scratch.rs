//! List element reads of a union type whose box never leaves the function, so codegen can read the
//! element into stack storage instead of allocating a box for it.

use std::collections::{HashMap, HashSet};

use lin_check::types::Type;

use crate::ir::*;
use crate::liveness::{instr_use_def, terminator_uses};
use crate::repr::Repr;

/// The destinations of the union-typed list and tuple `Index` instructions, `at` reads and map walk reads of `func` whose box is only read, then
/// released on every path. The box holds its own reference either way, so whether the list changes in
/// between does not matter.
pub fn elem_scratch_temps(func: &LinFunction) -> HashSet<Temp> {
    let mut defs: HashMap<Temp, (usize, usize)> = HashMap::new();
    for (b, block) in func.blocks.iter().enumerate() {
        for (i, instr) in block.instructions.iter().enumerate() {
            let read = match instr {
                Instruction::Index { dst, obj_ty: Type::Array(_) | Type::FixedArray(_), result_ty, .. } => Some((dst, result_ty)),
                Instruction::Call { dst, callee: CallTarget::Named(name), ret_ty, .. } if in_registers(name).is_some() => {
                    Some((dst, ret_ty))
                }
                _ => None,
            };
            if let Some((dst, ty)) = read {
                if is_union(ty) && matches!(func.repr_of(*dst), Repr::Boxed(_) | Repr::Unknown) {
                    defs.insert(*dst, (b, i));
                }
            }
        }
    }
    if defs.is_empty() {
        return HashSet::new();
    }
    for block in &func.blocks {
        for instr in &block.instructions {
            for used in instr_use_def(instr).0 {
                if defs.contains_key(&used) && !only_reads(instr, used) {
                    defs.remove(&used);
                }
            }
        }
        if !matches!(block.terminator, Terminator::Switch { .. }) {
            for used in terminator_uses(&block.terminator) {
                defs.remove(&used);
            }
        }
    }
    let at: HashMap<BlockId, usize> = func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
    defs.retain(|&temp, &mut def| released_on_every_path(func, &at, temp, def));
    defs.into_keys().collect()
}

/// The reader that returns in registers what the runtime call `name` returns in a box.
pub fn in_registers(name: &str) -> Option<&'static str> {
    match name {
        "lin_map_raw_value_at" => Some("lin_map_raw_value_words"),
        "lin_array_at" => Some("lin_array_at_value"),
        _ => None,
    }
}

fn is_union(ty: &Type) -> bool {
    matches!(ty, Type::Union(_)) || ty.is_any_val()
}

/// Whether `instr` leaves the box `t` where it is: it reads it, copies out of it, or ends its life.
fn only_reads(instr: &Instruction, t: Temp) -> bool {
    match instr {
        Instruction::IsType { .. }
        | Instruction::HasPattern { .. }
        | Instruction::MatchesSchema { .. }
        | Instruction::Unary { .. }
        | Instruction::Binary { .. }
        | Instruction::CloneBox { .. }
        | Instruction::Release { .. }
        | Instruction::FreeBoxShell { .. }
        | Instruction::CallIntrinsic { .. } => true,
        Instruction::Call { callee, .. } => !matches!(callee, CallTarget::Indirect(c) if *c == t),
        Instruction::Unbox { result_ty, .. } => !is_union(result_ty),
        Instruction::Coerce { to_ty, .. } => !is_union(to_ty),
        Instruction::FieldGet { object, .. } => *object == t,
        Instruction::Index { object, key, .. } => *object == t && *key != t,
        _ => false,
    }
}

/// Every path from the read reaches `Release`/`FreeBoxShell` of `temp` before it leaves the function or
/// runs the read again. A faulting path (`Unreachable`) is covered by the unwind cleanup.
fn released_on_every_path(func: &LinFunction, at: &HashMap<BlockId, usize>, temp: Temp, def: (usize, usize)) -> bool {
    let mut seen: HashSet<usize> = HashSet::new();
    let mut work = vec![(def.0, def.1 + 1)];
    while let Some((b, from)) = work.pop() {
        let block = &func.blocks[b];
        let mut released = false;
        for (i, instr) in block.instructions.iter().enumerate().skip(from) {
            if (b, i) == def {
                return false;
            }
            if matches!(instr, Instruction::Release { val, .. } | Instruction::FreeBoxShell { val } if *val == temp) {
                released = true;
                break;
            }
        }
        if released {
            continue;
        }
        let next: Vec<BlockId> = match &block.terminator {
            Terminator::Jump(t) => vec![*t],
            Terminator::CondJump { then_block, else_block, .. } => vec![*then_block, *else_block],
            Terminator::Switch { cases, default, .. } => cases.iter().map(|c| c.1).chain([*default]).collect(),
            Terminator::Unreachable => Vec::new(),
            Terminator::Return(_) | Terminator::TailCall { .. } => return false,
        };
        for n in next {
            let n = at[&n];
            if seen.insert(n) {
                work.push((n, 0));
            }
        }
    }
    true
}
