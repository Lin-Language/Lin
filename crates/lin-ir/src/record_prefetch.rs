//! Cache hints for walks of record lists. A `R[]` holds pointers to separately allocated records, and
//! a list whose order differs from the allocation order (after `sortBy`, a shuffle, churn) takes a
//! cache miss per element that the hardware cannot predict. Where an element is read at a counter
//! that steps by one, a `PrefetchElem` in front of the read fetches a later element's record early.
//!
//! The hint is bounds checked, writes nothing and cannot fault, so a counter recognised wrongly costs
//! a few instructions and nothing else.

use crate::ir::{BlockId, Const, Instruction, LinFunction, LinModule, Temp};
use lin_check::types::Type;
use std::collections::{HashMap, HashSet};

pub fn run(module: &mut LinModule) {
    for func in &mut module.functions {
        run_function(func);
    }
}

fn run_function(func: &mut LinFunction) {
    if !func.blocks.iter().any(|b| b.instructions.iter().any(|i| element_read(i).is_some())) {
        return;
    }
    let counters = counters(func);
    let mut hinted: HashSet<(Temp, Temp)> = HashSet::new();
    let mut hints: Vec<(usize, usize)> = Vec::new();
    for (b, block) in func.blocks.iter().enumerate() {
        for (k, instr) in block.instructions.iter().enumerate() {
            let Some((array, index, _)) = element_read(instr) else { continue };
            if counters.contains(&index) && walks_one_list(func, block.id, array) && hinted.insert((array, index)) {
                hints.push((b, k));
            }
        }
    }
    // From the back, so that the positions still to be filled stay where they are.
    for &(b, k) in hints.iter().rev() {
        let block = &mut func.blocks[b];
        let Some((array, index, arr_ty)) = element_read(&block.instructions[k]) else { continue };
        let hint = Instruction::PrefetchElem { array, index, arr_ty: arr_ty.clone() };
        if block.instr_spans.len() == block.instructions.len() {
            let span = block.instr_spans[k];
            block.instr_spans.insert(k, span);
        }
        block.instructions.insert(k, hint);
    }
}

/// Whether some cycle through `block` avoids the block that defines `array`, so the loop around the
/// read holds one list throughout. A list read again on every iteration (`rows[i]` where `rows` is a
/// top-level binding) keeps the hint's checks in the loop, where a short list pays for them.
fn walks_one_list(func: &LinFunction, block: BlockId, array: Temp) -> bool {
    let defined_in = func
        .blocks
        .iter()
        .find(|b| b.instructions.iter().any(|i| defines_list(i) == Some(array)))
        .map(|b| b.id);
    let successors: HashMap<BlockId, Vec<BlockId>> =
        func.blocks.iter().map(|b| (b.id, crate::rc_exact::successors(&b.terminator))).collect();
    let mut seen: HashSet<BlockId> = defined_in.into_iter().collect();
    let mut work = successors.get(&block).cloned().unwrap_or_default();
    while let Some(next) = work.pop() {
        if seen.contains(&next) {
            continue;
        }
        if next == block {
            return true;
        }
        seen.insert(next);
        work.extend(successors.get(&next).into_iter().flatten().copied());
    }
    false
}

fn defines_list(instr: &Instruction) -> Option<Temp> {
    match instr {
        Instruction::GlobalValGet { dst, .. } | Instruction::CellGet { dst, .. } => Some(*dst),
        _ => None,
    }
}

/// `(list, index, list type)` of a read of an element of a record list.
fn element_read(instr: &Instruction) -> Option<(Temp, Temp, &Type)> {
    let (array, index, arr_ty) = match instr {
        Instruction::SealedArrayFieldGet { array, index, arr_ty, .. } => (*array, *index, arr_ty),
        Instruction::Index { object, key, obj_ty, .. } => (*object, *key, obj_ty),
        _ => return None,
    };
    Type::sealed_array_elem(arr_ty).map(|_| (array, index, arr_ty))
}

/// The temps that follow a counter stepping by one: a loop phi or a `var` read whose next value is
/// itself plus one, and what is computed from it by copies, conversions and additions.
fn counters(func: &LinFunction) -> HashSet<Temp> {
    let instructions = || func.blocks.iter().flat_map(|b| &b.instructions);
    let mut source: HashMap<Temp, Temp> = HashMap::new();
    let mut ones: HashSet<Temp> = HashSet::new();
    let mut added: HashMap<Temp, (Temp, Temp)> = HashMap::new();
    let mut cell_of: HashMap<Temp, Temp> = HashMap::new();
    for instr in instructions() {
        match instr {
            Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } | Instruction::Coerce { dst, src, .. } => {
                source.insert(*dst, *src);
            }
            Instruction::Const { dst, val: Const::Int(1, _) } => {
                ones.insert(*dst);
            }
            Instruction::Binary { dst, op: lin_parse::ast::BinOp::Add, lhs, rhs, .. } => {
                added.insert(*dst, (*lhs, *rhs));
            }
            Instruction::CellGet { dst, cell, .. } => {
                cell_of.insert(*dst, *cell);
            }
            _ => {}
        }
    }
    let origin = |mut t: Temp| {
        let mut steps = 0;
        while let Some(&s) = source.get(&t) {
            t = s;
            steps += 1;
            if steps > source.len() {
                break;
            }
        }
        t
    };
    // Whether `next` is `is_counter + 1`.
    let steps_from = |next: Temp, is_counter: &dyn Fn(Temp) -> bool| {
        added.get(&origin(next)).is_some_and(|&(l, r)| {
            (is_counter(origin(l)) && ones.contains(&origin(r))) || (is_counter(origin(r)) && ones.contains(&origin(l)))
        })
    };
    let mut roots: HashSet<Temp> = HashSet::new();
    let mut stepped_cells: HashSet<Temp> = HashSet::new();
    for instr in instructions() {
        match instr {
            Instruction::Phi { dst, incomings, .. } => {
                if incomings.iter().any(|&(t, _)| steps_from(t, &|x| x == *dst)) {
                    roots.insert(*dst);
                }
            }
            Instruction::CellSet { cell, value, .. } => {
                if steps_from(*value, &|x| cell_of.get(&x) == Some(cell)) {
                    stepped_cells.insert(*cell);
                }
            }
            _ => {}
        }
    }
    roots.extend(cell_of.iter().filter(|(_, cell)| stepped_cells.contains(cell)).map(|(t, _)| *t));
    // An index is often a counter plus an offset (`range(a, b)` counts from zero and adds `a`), so
    // copies, conversions and sums of a counter count too.
    loop {
        let derived: Vec<Temp> = source
            .iter()
            .filter(|(_, src)| roots.contains(src))
            .map(|(dst, _)| *dst)
            .chain(added.iter().filter(|(_, (l, r))| roots.contains(l) || roots.contains(r)).map(|(dst, _)| *dst))
            .filter(|t| !roots.contains(t))
            .collect();
        if derived.is_empty() {
            return roots;
        }
        roots.extend(derived);
    }
}
