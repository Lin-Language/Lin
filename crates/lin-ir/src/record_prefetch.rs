//! Cache hints for walks of record lists. A `R[]` holds pointers to separately allocated records, and
//! a list whose order differs from the allocation order (after `sortBy`, a shuffle, churn) takes a
//! cache miss per element that the hardware cannot predict. Where an element is read at a counter
//! that steps by one, a `PrefetchElem` in front of the read fetches a later element's record early,
//! and the strings, lists, maps and records its fields point at that the loop reads.
//!
//! A map lookup keyed by a field of that element is a chain of dependent misses (element, table,
//! value, the value's fields), which the processor cannot overlap across iterations. The element's
//! hint starts the chain for later elements. It lies behind the same test of the list's length as the
//! record's, so a short list runs nothing more.
//!
//! The hints are bounds checked, write nothing and cannot fault, so a counter recognised wrongly
//! costs a few instructions and nothing else.
//!
//! [`indirect`] does the same for reads at addresses loaded from lists of numbers.

mod indirect;

use crate::ir::{BlockId, Const, HintMap, Instruction, LinFunction, LinModule, LookupHint, Temp};
use lin_check::types::Type;
use std::collections::{HashMap, HashSet};

pub fn run(module: &mut LinModule) {
    for func in &mut module.functions {
        indirect::run_function(func);
        run_function(func);
    }
}

fn run_function(func: &mut LinFunction) {
    if !func.blocks.iter().any(|b| b.instructions.iter().any(|i| element_read(i).is_some())) {
        return;
    }
    let counters = counters(func);
    let successors: HashMap<BlockId, Vec<BlockId>> =
        func.blocks.iter().map(|b| (b.id, crate::rc_exact::successors(&b.terminator))).collect();
    let reads = Reads::of(func, &counters);
    let mut hinted: HashSet<(Temp, Temp)> = HashSet::new();
    let mut hints: Vec<(usize, usize, Instruction)> = Vec::new();
    for (b, block) in func.blocks.iter().enumerate() {
        for (k, instr) in block.instructions.iter().enumerate() {
            let Some((array, index, arr_ty)) = element_read(instr) else { continue };
            if counters.contains(&index)
                && walks_one_list(func, &successors, block.id, array)
                && hinted.insert((array, index))
            {
                let fields = reads.element_fields.get(&(array, index)).cloned().unwrap_or_default();
                let lookups = reads.lookups_of(func, &successors, (array, index), (b, k));
                hints.push((b, k, Instruction::PrefetchElem { array, index, arr_ty: arr_ty.clone(), fields, lookups }));
            }
        }
    }
    // From the back, so that the positions still to be filled stay where they are.
    for (b, k, hint) in hints.into_iter().rev() {
        let block = &mut func.blocks[b];
        if block.instr_spans.len() == block.instructions.len() {
            let span = block.instr_spans[k];
            block.instr_spans.insert(k, span);
        }
        block.instructions.insert(k, hint);
    }
}

/// What the loops read from the elements they walk, and from the values looked up by them.
struct Reads<'a> {
    source: HashMap<Temp, Temp>,
    /// The `(list, index)` an element temp was read from.
    element_of: HashMap<Temp, (Temp, Temp)>,
    /// The `(list, index, list type, field)` a field value was read from.
    field_of: HashMap<Temp, (Temp, Temp, &'a Type, &'a str)>,
    element_fields: HashMap<(Temp, Temp), Vec<String>>,
    /// The pointer fields read from a lookup's result, by that result.
    value_fields: HashMap<Temp, Vec<String>>,
}

impl<'a> Reads<'a> {
    fn of(func: &'a LinFunction, counters: &HashSet<Temp>) -> Self {
        let instructions = || func.blocks.iter().flat_map(|b| &b.instructions);
        let mut reads = Reads {
            source: HashMap::new(),
            element_of: HashMap::new(),
            field_of: HashMap::new(),
            element_fields: HashMap::new(),
            value_fields: HashMap::new(),
        };
        let mut lookups: HashSet<Temp> = HashSet::new();
        let mut list_types: HashMap<(Temp, Temp), &Type> = HashMap::new();
        for instr in instructions() {
            match instr {
                Instruction::Copy { dst, src }
                | Instruction::Bind { dst, src, .. }
                | Instruction::Coerce { dst, src, .. } => {
                    reads.source.insert(*dst, *src);
                }
                Instruction::Index { dst, object, key, obj_ty, .. } => {
                    if Type::sealed_array_elem(obj_ty).is_some() && counters.contains(key) {
                        reads.element_of.insert(*dst, (*object, *key));
                        list_types.insert((*object, *key), obj_ty);
                    } else if matches!(obj_ty, Type::Map { .. }) {
                        lookups.insert(*dst);
                    }
                }
                _ => {}
            }
        }
        for instr in instructions() {
            match instr {
                Instruction::SealedArrayFieldGet { dst, array, index, field, arr_ty, result_ty, .. }
                    if counters.contains(index) =>
                {
                    reads.field_of.insert(*dst, (*array, *index, arr_ty, field));
                    if is_pointer(result_ty) {
                        add(reads.element_fields.entry((*array, *index)).or_default(), field);
                    }
                }
                Instruction::FieldGet { dst, object, field, result_ty, .. } => {
                    let object = reads.origin(*object);
                    if let Some(&(array, index)) = reads.element_of.get(&object) {
                        reads.field_of.insert(*dst, (array, index, list_types[&(array, index)], field));
                        if is_pointer(result_ty) {
                            add(reads.element_fields.entry((array, index)).or_default(), field);
                        }
                    } else if lookups.contains(&object) && is_pointer(result_ty) {
                        add(reads.value_fields.entry(object).or_default(), field);
                    }
                }
                _ => {}
            }
        }
        reads
    }

    fn origin(&self, mut t: Temp) -> Temp {
        let mut steps = 0;
        while let Some(&s) = self.source.get(&t) {
            t = s;
            steps += 1;
            if steps > 8 {
                break;
            }
        }
        t
    }

    /// The lookups keyed by a field of the element at `(list, index)`, whose hint goes at `at`
    /// (block and instruction position).
    fn lookups_of(
        &self,
        func: &LinFunction,
        successors: &HashMap<BlockId, Vec<BlockId>>,
        element: (Temp, Temp),
        at: (usize, usize),
    ) -> Vec<LookupHint> {
        let mut hints: Vec<LookupHint> = Vec::new();
        for instr in func.blocks.iter().flat_map(|b| &b.instructions) {
            let Instruction::Index { dst, object, key, obj_ty, .. } = instr else { continue };
            if !matches!(obj_ty, Type::Map { .. }) {
                continue;
            }
            let Some(&(array, index, _, key_field)) = self.field_of.get(&self.origin(*key)) else { continue };
            if (array, index) != element {
                continue;
            }
            let Some(map) = map_at(func, successors, *object, at) else { continue };
            if !hints.iter().any(|h| h.map == map && h.key_field == key_field) {
                hints.push(LookupHint {
                    map,
                    map_ty: obj_ty.clone(),
                    key_field: key_field.to_string(),
                    value_fields: self.value_fields.get(dst).cloned().unwrap_or_default(),
                });
            }
        }
        hints
    }
}

/// How `map` can be had in front of the instruction at `at`: the temp itself where its definition
/// dominates it, and otherwise the global it is read from, if it is a top-level binding.
fn map_at(
    func: &LinFunction,
    successors: &HashMap<BlockId, Vec<BlockId>>,
    map: Temp,
    at: (usize, usize),
) -> Option<HintMap> {
    let definition = func.blocks.iter().enumerate().find_map(|(b, block)| {
        let k = block.instructions.iter().position(|i| crate::liveness::instr_use_def(i).1.contains(&map))?;
        Some((b, k))
    });
    // A temp no instruction defines is a parameter.
    let Some((def_block, def_at)) = definition else { return Some(HintMap::Temp(map)) };
    if def_block == at.0 {
        if def_at < at.1 {
            return Some(HintMap::Temp(map));
        }
    } else if !reachable_avoiding(func, successors, func.blocks[at.0].id, func.blocks[def_block].id) {
        return Some(HintMap::Temp(map));
    }
    match func.blocks[def_block].instructions[def_at] {
        Instruction::GlobalValGet { slot, .. } => Some(HintMap::Global(slot)),
        _ => None,
    }
}

/// Whether a path from the entry reaches `target` without passing through `avoided`.
fn reachable_avoiding(
    func: &LinFunction,
    successors: &HashMap<BlockId, Vec<BlockId>>,
    target: BlockId,
    avoided: BlockId,
) -> bool {
    let mut seen: HashSet<BlockId> = HashSet::from([avoided]);
    let mut work: Vec<BlockId> = func.blocks.first().map(|b| b.id).into_iter().collect();
    while let Some(next) = work.pop() {
        if !seen.insert(next) {
            continue;
        }
        if next == target {
            return true;
        }
        work.extend(successors.get(&next).into_iter().flatten().copied());
    }
    false
}

fn add(fields: &mut Vec<String>, field: &str) {
    if !fields.iter().any(|f| f == field) {
        fields.push(field.to_string());
    }
}

/// Whether a field of this type holds a pointer to a separate block.
fn is_pointer(ty: &Type) -> bool {
    matches!(ty, Type::Str | Type::Array(_) | Type::Map { .. } | Type::Object { sealed: true, .. })
}

/// Whether some cycle through `block` avoids the block that defines `array`, so the loop around the
/// read holds one list throughout. A list read again on every iteration (`rows[i]` where `rows` is a
/// top-level binding) keeps the hint's checks in the loop, where a short list pays for them.
fn walks_one_list(func: &LinFunction, successors: &HashMap<BlockId, Vec<BlockId>>, block: BlockId, array: Temp) -> bool {
    let defined_in = func
        .blocks
        .iter()
        .find(|b| b.instructions.iter().any(|i| defines_list(i) == Some(array)))
        .map(|b| b.id);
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
pub(crate) fn counters(func: &LinFunction) -> HashSet<Temp> {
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
