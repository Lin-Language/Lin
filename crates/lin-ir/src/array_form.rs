//! Which sum-array element reads may skip their form checks (issue #883, scoped A5).
//!
//! An `S[]` over a sum type usually holds packed nodes of `S`, but not always: an array that came
//! from `fromJson`, a checked `AnyVal` unbox, a thread transfer, a `Shared`, `groupBy` or `entries`
//! holds its elements as maps, and a write through a dynamically typed alias can put a map into any
//! array. A read therefore tests the element's form and falls back to a general runtime read.
//!
//! This pass finds the reads whose array is known to hold only packed nodes, from what the module
//! itself shows. A module-level `val` qualifies when
//!
//! - it is assigned exactly once, an immutable slot, from an array literal with no spread, every
//!   element of which the literal stores as a packed node of the array's sum type, and
//! - every use of that literal, and of every read of the slot anywhere in the module, is one of:
//!   the object of an element read, a refcount instruction, a copy to another temp under the same
//!   rule, or the slot's one store.
//!
//! The array then never reaches code that could store into it or alias it under another type: it is
//! not passed, returned, captured, stored in a container, coerced or written. A module's slots are
//! reached only by its own `GlobalValGet` / `GlobalValSet` (an exported value is handed out by a
//! wrapper function, whose `Return` is a disqualifying use), so the module's IR is the whole story.
//!
//! `LIN_VERIFY_ARRAY_FORM=1` compiles the checks back in and aborts if a trusted read misses.

use std::collections::{HashMap, HashSet};

use lin_check::types::Type;

use crate::ir::*;
use crate::liveness::{instr_use_def, terminator_uses};

fn sum_array_elem(ty: &Type) -> Option<&Type> {
    match ty {
        Type::Array(elem) if crate::repr::sum_type_eligible(elem) => Some(elem),
        _ => None,
    }
}

/// The array-literal elements stored keep-packed. A packed sum node coerced to a box solely to be an
/// element of an array literal of that sum type is stored as the node itself (`TAG_SUMNODE`) instead of
/// being materialised to a map: the box is consumed only by the `MakeArray` move and its shell free.
/// Codegen stores exactly these elements keep-packed, and every other boxed element as it arrives.
pub fn keep_packed_literal_elems(func: &LinFunction) -> HashSet<Temp> {
    let mut uses: HashMap<Temp, usize> = HashMap::new();
    let mut arr_elem_uses: HashMap<Temp, usize> = HashMap::new();
    let mut shell_frees: HashMap<Temp, usize> = HashMap::new();
    for blk in &func.blocks {
        for ins in &blk.instructions {
            for t in crate::substr_map_fuse::temps_used(ins) {
                *uses.entry(t).or_insert(0) += 1;
            }
            match ins {
                Instruction::MakeArray { dst, elements, .. } => {
                    if matches!(func.temp_types.get(dst), Some(Type::Array(_))) {
                        for e in elements {
                            *arr_elem_uses.entry(*e).or_insert(0) += 1;
                        }
                    }
                }
                Instruction::FreeBoxShell { val } => {
                    *shell_frees.entry(*val).or_insert(0) += 1;
                }
                _ => {}
            }
        }
        for t in terminator_uses(&blk.terminator) {
            *uses.entry(t).or_insert(0) += 1;
        }
    }
    let mut set = HashSet::new();
    for blk in &func.blocks {
        for ins in &blk.instructions {
            if let Instruction::MakeArray { dst, elements, .. } = ins {
                let Some(Type::Array(arr_elem)) = func.temp_types.get(dst) else { continue };
                for e in elements {
                    let used = uses.get(e).copied().unwrap_or(0);
                    if arr_elem_uses.get(e).copied() != Some(1) || used != 1 + shell_frees.get(e).copied().unwrap_or(0) {
                        continue;
                    }
                    if let Some(Instruction::Coerce { src, from_ty, .. }) =
                        blk.instructions.iter().find(|i| matches!(i, Instruction::Coerce { dst: d, .. } if d == e))
                    {
                        if func.repr_of(*src).sumnode_sum_ty().is_some()
                            && func.repr_of(*e).sumnode_sum_ty().is_none()
                            && Type::sum_type_eligible(from_ty)
                            && Type::same_sum_tags(arr_elem, from_ty)
                        {
                            set.insert(*e);
                        }
                    }
                }
            }
        }
    }
    set
}

/// Whether codegen stores element `e` of a sum-array literal as a packed node: a keep-packed coerce,
/// a node, or a boxed value, which the literal projects to a node once (a box that holds no variant of
/// the sum faults there). A packed record or a nullable node is stored as it is.
fn literal_elem_becomes_node(func: &LinFunction, e: Temp, keep_packed: &HashSet<Temp>) -> bool {
    let r = func.repr_of(e);
    keep_packed.contains(&e) || r.sumnode_sum_ty().is_some() || matches!(r, crate::repr::Repr::Boxed(_))
}

/// The element reads of `module` that need no form check: `(function, Index dst)`.
pub fn trusted_sum_reads(module: &LinModule) -> HashSet<(FuncId, Temp)> {
    // Candidate slots: one immutable store, of a packed sum-array literal defined in the same function.
    let mut stores: HashMap<usize, u32> = HashMap::new();
    let mut candidates: HashMap<usize, (FuncId, Temp)> = HashMap::new();
    for func in &module.functions {
        let keep_packed = keep_packed_literal_elems(func);
        let mut literals: HashMap<Temp, ()> = HashMap::new();
        for block in &func.blocks {
            for instr in &block.instructions {
                match instr {
                    Instruction::MakeArray { dst, elements, spreads, .. }
                        if spreads.is_empty()
                            && func.temp_types.get(dst).is_some_and(|t| sum_array_elem(t).is_some())
                            && elements.iter().all(|e| literal_elem_becomes_node(func, *e, &keep_packed)) =>
                    {
                        literals.insert(*dst, ());
                    }
                    Instruction::GlobalValSet { slot, value, ty, immutable } => {
                        *stores.entry(*slot).or_insert(0) += 1;
                        if *immutable && sum_array_elem(ty).is_some() && literals.contains_key(value) {
                            candidates.insert(*slot, (func.id, *value));
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    candidates.retain(|slot, _| stores.get(slot) == Some(&1));
    if candidates.is_empty() {
        return HashSet::new();
    }

    // Per function: the temps that hold a candidate's array, and whether each use of them is allowed.
    let mut rejected: HashSet<usize> = HashSet::new();
    let mut reads: Vec<(usize, FuncId, Temp)> = Vec::new();
    for func in &module.functions {
        let mut holds: HashMap<Temp, usize> = HashMap::new();
        for (slot, (fid, lit)) in &candidates {
            if *fid == func.id {
                holds.insert(*lit, *slot);
            }
        }
        // Copies can precede their source in block order only across a back edge; iterate to a fixpoint.
        loop {
            let before = holds.len();
            for block in &func.blocks {
                for instr in &block.instructions {
                    match instr {
                        Instruction::GlobalValGet { dst, slot, .. } if candidates.contains_key(slot) => {
                            holds.insert(*dst, *slot);
                        }
                        Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => {
                            if let Some(slot) = holds.get(src).copied() {
                                holds.insert(*dst, slot);
                            }
                        }
                        _ => {}
                    }
                }
            }
            if holds.len() == before {
                break;
            }
        }
        if holds.is_empty() {
            continue;
        }
        for block in &func.blocks {
            for instr in &block.instructions {
                let (uses, _) = instr_use_def(instr);
                let allowed = |t: &Temp| -> bool {
                    match instr {
                        Instruction::Index { object, key, obj_ty, .. } => object == t && key != t && sum_array_elem(obj_ty).is_some(),
                        Instruction::Retain { .. } | Instruction::Release { .. } => true,
                        Instruction::Copy { src, .. } | Instruction::Bind { src, .. } => src == t,
                        Instruction::GlobalValSet { slot, value, .. } => value == t && holds.get(t) == Some(slot),
                        _ => false,
                    }
                };
                for t in &uses {
                    if let Some(slot) = holds.get(t) {
                        if !allowed(t) {
                            rejected.insert(*slot);
                        }
                    }
                }
                if let Instruction::Index { dst, object, obj_ty, result_ty, .. } = instr {
                    if let (Some(slot), Some(elem)) = (holds.get(object), sum_array_elem(obj_ty)) {
                        if Type::same_sum_tags(elem, result_ty) {
                            reads.push((*slot, func.id, *dst));
                        }
                    }
                }
            }
            for t in terminator_uses(&block.terminator) {
                if let Some(slot) = holds.get(&t) {
                    rejected.insert(*slot);
                }
            }
        }
    }
    reads.into_iter().filter(|(slot, _, _)| !rejected.contains(slot)).map(|(_, f, d)| (f, d)).collect()
}
