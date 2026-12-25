//! Which writes leave a value borrowed out of a list alive: stores into a container the function
//! allocated and never lets go of, so it is no other name for the list.

use std::collections::{HashMap, HashSet};

use lin_check::types::Type;

use crate::ir::*;
use crate::liveness::{instr_use_def, terminator_uses};
use crate::rc_elide::Writes;

/// Whether no instruction of `modules` overwrites or removes an element of a list some other code may hold.
/// A thread that reads such a program's lists can rely on an element it borrowed staying in its list.
pub fn elements_kept(modules: &[&LinModule]) -> bool {
    modules.iter().all(|m| {
        let writes = Writes::build(m);
        m.functions.iter().all(|f| {
            let private = Containers::of(f, &writes);
            f.blocks.iter().flat_map(|b| &b.instructions).all(|i| match i {
                Instruction::IndexSet { object, obj_ty, .. } => matches!(obj_ty, Type::Map { .. } | Type::Object { .. }) || private.never_shared(*object),
                Instruction::CallIntrinsic { intrinsic: Intrinsic::ArraySetDyn | Intrinsic::ListRemoveAt, args, .. } => args.first().is_some_and(|a| private.never_shared(*a)),
                Instruction::Call { callee: CallTarget::Named(n), .. } => !(n.starts_with("lin_") && n.contains("array") && n.contains("_set")),
                _ => true,
            })
        })
    })
}

/// The lists and objects `func` allocates, and where each may first be given another holder.
pub(crate) struct Containers<'a> {
    func: &'a LinFunction,
    /// each temp that names one -> the temp its allocation defined
    root: HashMap<Temp, Temp>,
    /// allocation -> the instructions that may give it another holder, as (block index, instruction index)
    escapes: HashMap<Temp, Vec<(usize, usize)>>,
    defs: HashMap<Temp, (usize, usize)>,
}

impl<'a> Containers<'a> {
    pub(crate) fn of(func: &'a LinFunction, writes: &Writes) -> Containers<'a> {
        let instrs = || func.blocks.iter().flat_map(|b| b.instructions.iter());
        let mut root: HashMap<Temp, Temp> = instrs()
            .filter_map(|i| match i {
                Instruction::MakeArray { dst, .. } | Instruction::MakeObject { dst, .. } | Instruction::CallIntrinsic { dst, intrinsic: Intrinsic::ArrayAlloc, .. } => Some((*dst, *dst)),
                _ => None,
            })
            .collect();
        loop {
            let before = root.len();
            for i in instrs() {
                if let Instruction::Copy { dst, src, .. } | Instruction::Bind { dst, src, .. } = i {
                    if let Some(&r) = root.get(src) {
                        root.entry(*dst).or_insert(r);
                    }
                }
            }
            if root.len() == before {
                break;
            }
        }
        let mut escapes: HashMap<Temp, Vec<(usize, usize)>> = HashMap::new();
        let mut defs: HashMap<Temp, (usize, usize)> = HashMap::new();
        for (b, block) in func.blocks.iter().enumerate() {
            for (at, i) in block.instructions.iter().enumerate() {
                let (used, defined) = instr_use_def(i);
                for d in &defined {
                    defs.insert(*d, (b, at));
                }
                for t in &used {
                    let Some(&r) = root.get(t) else { continue };
                    let kept = match i {
                        Instruction::Release { .. } | Instruction::Retain { .. } | Instruction::DebugDeclare { .. } => true,
                        Instruction::Copy { dst, .. } | Instruction::Bind { dst, .. } => root.get(dst) == Some(&r),
                        Instruction::Index { object, key, .. } => object == t && key != t,
                        Instruction::FieldGet { object, .. } => object == t,
                        Instruction::CallIntrinsic { intrinsic: Intrinsic::Length, .. } => true,
                        _ => {
                            let into = writes.stored_containers(i).iter().filter(|c| *c == t).count();
                            into > 0 && into == used.iter().filter(|u| *u == t).count() && defined.iter().all(|d| func.temp_types.get(d).is_none_or(crate::rc_insert::scalar_only_slot))
                        }
                    };
                    if !kept {
                        escapes.entry(r).or_default().push((b, at));
                    }
                }
            }
            if !matches!(block.terminator, Terminator::Return(_)) {
                for t in terminator_uses(&block.terminator) {
                    if let Some(&r) = root.get(&t) {
                        escapes.entry(r).or_default().push((b, block.instructions.len()));
                    }
                }
            }
        }
        Containers { func, root, escapes, defs }
    }

    /// Whether `t` names an allocation of this function that no other code can ever hold.
    pub(crate) fn never_shared(&self, t: Temp) -> bool {
        self.root.get(&t).is_some_and(|r| !self.escapes.contains_key(r))
    }

    pub(crate) fn allocated(&self, t: Temp) -> bool {
        self.root.contains_key(&t)
    }

    /// Whether `container` is one of these allocations and `list`, and whatever `list` was read out of, is
    /// another value: none of them is the allocation, and each was obtained before it had another holder.
    pub(crate) fn apart(&self, container: Temp, list: Temp) -> bool {
        let Some(&r) = self.root.get(&container) else { return false };
        let escapes = self.escapes.get(&r).map_or(&[][..], Vec::as_slice);
        let mut seen = HashSet::new();
        let mut work = vec![list];
        while let Some(t) = work.pop() {
            if !seen.insert(t) {
                continue;
            }
            if self.root.get(&t) == Some(&r) {
                return false;
            }
            let Some(&(db, di)) = self.defs.get(&t) else { continue };
            if escapes.iter().any(|&e| self.reaches(e, (db, di))) {
                return false;
            }
            match &self.func.blocks[db].instructions[di] {
                Instruction::Index { object, .. } | Instruction::FieldGet { object, .. } => work.push(*object),
                Instruction::Copy { src, .. } | Instruction::Bind { src, .. } | Instruction::Coerce { src, .. } => work.push(*src),
                Instruction::Phi { incomings, .. } => work.extend(incomings.iter().map(|(t, _)| *t)),
                _ => {}
            }
        }
        true
    }

    fn reaches(&self, (from, at): (usize, usize), (to, def): (usize, usize)) -> bool {
        if from == to && at < def {
            return true;
        }
        let ids: HashMap<BlockId, usize> = self.func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
        let mut seen = HashSet::new();
        let mut work: Vec<BlockId> = crate::rc_exact::successors(&self.func.blocks[from].terminator);
        while let Some(id) = work.pop() {
            if seen.insert(id) {
                let b = ids[&id];
                if b == to {
                    return true;
                }
                work.extend(crate::rc_exact::successors(&self.func.blocks[b].terminator));
            }
        }
        false
    }

    /// The containers `instr` stores into when that is all it does to the heap and each of them is an
    /// allocation of this function.
    pub(crate) fn stored_into(&self, writes: &Writes, instr: &Instruction) -> Option<Vec<Temp>> {
        let stored = match instr {
            Instruction::IndexSet { .. } | Instruction::Call { .. } => writes.stored_containers(instr),
            Instruction::CallIntrinsic { intrinsic: Intrinsic::Push | Intrinsic::ArraySetDyn | Intrinsic::ObjectSet | Intrinsic::ObjectSetDyn, .. } => writes.stored_containers(instr),
            _ => return None,
        };
        (!stored.is_empty() && stored.iter().all(|t| self.allocated(*t))).then_some(stored)
    }
}

/// The writes past which an element borrowed out of a list is still in it, besides those that touch no heap.
pub(crate) struct Keeps<'a> {
    func: &'a LinFunction,
    writes: &'a Writes,
    containers: Containers<'a>,
    local_cells: HashSet<Temp>,
    /// element read -> the list it was read from
    lists: HashMap<Temp, Temp>,
}

impl<'a> Keeps<'a> {
    pub(crate) fn new(func: &'a LinFunction, writes: &'a Writes) -> Keeps<'a> {
        let instrs = || func.blocks.iter().flat_map(|b| b.instructions.iter());
        Keeps {
            func,
            writes,
            containers: Containers::of(func, writes),
            local_cells: instrs().filter_map(|i| match i {
                Instruction::MakeCell { dst, .. } => Some(*dst),
                _ => None,
            }).collect(),
            lists: instrs().filter_map(|i| match i {
                Instruction::Index { dst, object, obj_ty: Type::Array(_), .. } => Some((*dst, *object)),
                _ => None,
            }).collect(),
        }
    }

    /// Whether `list` is a parameter, an immutable module value or an allocation of this function: something
    /// holds it other than a local variable.
    fn held_apart_from_cells(&self, mut list: Temp) -> bool {
        loop {
            if self.containers.allocated(list) || self.func.params.iter().any(|(p, _)| *p == list) {
                return true;
            }
            let def = self.func.blocks.iter().flat_map(|b| &b.instructions).find(|i| instr_use_def(i).1.contains(&list));
            match def {
                Some(Instruction::Copy { src, .. } | Instruction::Bind { src, .. }) => list = *src,
                Some(Instruction::GlobalValGet { immutable, .. }) => return *immutable,
                _ => return false,
            }
        }
    }

    pub(crate) fn keeps(&self, element: Temp, instr: &Instruction) -> bool {
        let Some(&list) = self.lists.get(&element) else { return false };
        if !self.writes.elements_kept() {
            return false;
        }
        match instr {
            Instruction::CellSet { ty, .. } | Instruction::GlobalValSet { ty, .. } if crate::rc_insert::scalar_only_slot(ty) => true,
            // a list the caller or this function holds stays held whatever a local variable lets go of
            Instruction::CellSet { cell, .. } => {
                self.local_cells.contains(cell) && self.held_apart_from_cells(list)
            }
            _ => self.containers.stored_into(self.writes, instr).is_some_and(|stored| stored.iter().all(|c| self.containers.apart(*c, list))),
        }
    }
}
