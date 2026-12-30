//! Liveness analysis for LinIR temps within a single function.
//!
//! We compute, for each instruction position, the set of temps that are live
//! (will be used again in the future). This is the standard backwards dataflow:
//!
//!   live_in[b]  = use[b] ∪ (live_out[b] − def[b])
//!   live_out[b] = ∪ { live_in[s] | s ∈ successors(b) }
//!
//! We iterate to fixpoint.

use std::collections::HashMap;

use crate::ir::*;

/// A set of the temps of one function, one bit each.
#[derive(Clone, Default, PartialEq)]
pub struct TempSet(Vec<u64>);

impl TempSet {
    fn with_room(temps: usize) -> Self {
        TempSet(vec![0; temps.div_ceil(64)])
    }

    fn insert(&mut self, t: Temp) {
        self.0[t.0 as usize / 64] |= 1 << (t.0 % 64);
    }

    fn remove(&mut self, t: Temp) {
        self.0[t.0 as usize / 64] &= !(1 << (t.0 % 64));
    }

    pub fn contains(&self, t: &Temp) -> bool {
        self.0.get(t.0 as usize / 64).is_some_and(|word| word & (1 << (t.0 % 64)) != 0)
    }

    pub fn iter(&self) -> impl Iterator<Item = Temp> + '_ {
        self.0.iter().enumerate().flat_map(|(at, &word)| {
            std::iter::successors((word != 0).then_some(word), |w| Some(w & (w - 1)).filter(|w| *w != 0))
                .map(move |w| Temp((at * 64) as u32 + w.trailing_zeros()))
        })
    }
}

/// Liveness information for a function.
pub struct Liveness {
    /// Maps BlockId → set of temps live at the start of the block.
    pub live_in: HashMap<BlockId, TempSet>,
    /// Maps BlockId → set of temps live at the end of the block.
    pub live_out: HashMap<BlockId, TempSet>,
    blocks: HashMap<BlockId, BlockEvents>,
}

/// What answers whether a temp is live before an instruction of one block, without a set for each.
struct BlockEvents {
    len: usize,
    /// Live after the last instruction: `live_out` and what the terminator uses.
    at_end: TempSet,
    /// For each temp an instruction of the block mentions, in order: the instruction, and whether the
    /// temp is live before it (it is used there) or not (it is only defined there).
    events: HashMap<Temp, Vec<(u32, bool)>>,
}

impl Liveness {
    /// Compute liveness for a function.
    pub fn compute(func: &LinFunction) -> Self {
        let temps = temps_of(func);
        let index: HashMap<BlockId, usize> = func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
        let successors: Vec<Vec<usize>> = func
            .blocks
            .iter()
            .map(|b| terminator_successors(&b.terminator).iter().filter_map(|s| index.get(s).copied()).collect())
            .collect();
        let empty = TempSet::with_room(temps);
        let (uses, defs): (Vec<TempSet>, Vec<TempSet>) = func.blocks.iter().map(|b| block_use_def(b, &empty)).unzip();

        // A phi operand is used on the edge from its predecessor, so it is live out of that
        // predecessor only. Counting it as used by the phi's block would keep every operand of a
        // many-way join (an exit shared by many `return`s) live through every block before it.
        let mut edge_uses = vec![empty.clone(); func.blocks.len()];
        for block in &func.blocks {
            for instr in &block.instructions {
                if let Instruction::Phi { incomings, .. } = instr {
                    for (t, pred) in incomings {
                        if let Some(&p) = index.get(pred) {
                            edge_uses[p].insert(*t);
                        }
                    }
                }
            }
        }

        // Iterate to fixpoint.
        let mut live_in = vec![empty.clone(); func.blocks.len()];
        let mut live_out = vec![empty.clone(); func.blocks.len()];
        let mut out = empty.clone();
        let mut changed = true;
        while changed {
            changed = false;
            // Process blocks in reverse order for faster convergence.
            for b in (0..func.blocks.len()).rev() {
                // live_out[b] = union of live_in[s] for all successors s.
                out.0.copy_from_slice(&edge_uses[b].0);
                for &s in &successors[b] {
                    for (word, from) in out.0.iter_mut().zip(&live_in[s].0) {
                        *word |= from;
                    }
                }
                if out != live_out[b] {
                    changed = true;
                    live_out[b].0.copy_from_slice(&out.0);
                }
                // live_in[b] = use[b] ∪ (live_out[b] − def[b])
                for (at, word) in out.0.iter().enumerate() {
                    let new = uses[b].0[at] | (word & !defs[b].0[at]);
                    if new != live_in[b].0[at] {
                        changed = true;
                        live_in[b].0[at] = new;
                    }
                }
            }
        }

        let blocks = func
            .blocks
            .iter()
            .zip(&live_out)
            .map(|(block, out)| {
                let mut at_end = out.clone();
                for t in terminator_uses(&block.terminator) {
                    at_end.insert(t);
                }
                let mut events: HashMap<Temp, Vec<(u32, bool)>> = HashMap::new();
                for (i, instr) in block.instructions.iter().enumerate() {
                    let (uses, defs) = instr_use_def(instr);
                    let uses = if matches!(instr, Instruction::Phi { .. }) { Vec::new() } else { uses };
                    for (temp, used) in defs.iter().map(|d| (*d, false)).chain(uses.iter().map(|u| (*u, true))) {
                        let of = events.entry(temp).or_default();
                        match of.last_mut() {
                            Some(last) if last.0 == i as u32 => last.1 |= used,
                            _ => of.push((i as u32, used)),
                        }
                    }
                }
                (block.id, BlockEvents { len: block.instructions.len(), at_end, events })
            })
            .collect();

        let by_id = |sets: Vec<TempSet>| func.blocks.iter().map(|b| b.id).zip(sets).collect();
        Liveness { live_in: by_id(live_in), live_out: by_id(live_out), blocks }
    }

    /// Returns true if `temp` is live immediately before instruction `idx` in `block`.
    pub fn is_live_before(&self, block: BlockId, idx: usize, temp: Temp) -> bool {
        let Some(block) = self.blocks.get(&block).filter(|b| idx < b.len) else { return false };
        let of = block.events.get(&temp).map_or(&[][..], Vec::as_slice);
        match of.get(of.partition_point(|&(at, _)| (at as usize) < idx)) {
            Some(&(_, live)) => live,
            None => block.at_end.contains(&temp),
        }
    }

    /// The temps live immediately before instruction `idx` in `block`.
    pub fn live_before(&self, block: BlockId, idx: usize) -> TempSet {
        let Some(block) = self.blocks.get(&block).filter(|b| idx < b.len) else { return TempSet::default() };
        let mut live = block.at_end.clone();
        for (&temp, of) in &block.events {
            match of.get(of.partition_point(|&(at, _)| (at as usize) < idx)) {
                Some(&(_, true)) => live.insert(temp),
                Some(&(_, false)) => live.remove(temp),
                None => {}
            }
        }
        live
    }

    /// Returns true if `temp` is live immediately AFTER instruction `idx` in
    /// `block` (i.e. some later instruction in this block, the terminator, or a
    /// successor block still uses it).
    ///
    /// `block_len` is the number of instructions in the block. When `idx` is the
    /// final instruction, "live after" means "live at the block exit", which is
    /// `live_out[block]`. Otherwise it is `live_before[idx + 1]`.
    ///
    /// NOTE: for the final instruction this checks `live_out` only; a temp used
    /// directly by the terminator (e.g. `Return(temp)`) is NOT folded into
    /// `live_out`, so callers that care about that case must check the terminator
    /// separately (see `rc_elide::release_is_last_use`).
    pub fn is_live_after(&self, block: BlockId, idx: usize, block_len: usize, temp: Temp) -> bool {
        if idx + 1 < block_len {
            self.is_live_before(block, idx + 1, temp)
        } else {
            self.live_out
                .get(&block)
                .map(|s| s.contains(&temp))
                .unwrap_or(false)
        }
    }
}

// -------------------------------------------------------------------------
// Helpers
// -------------------------------------------------------------------------

/// One past the highest temp the function mentions.
fn temps_of(func: &LinFunction) -> usize {
    let mut temps = 0;
    let mut see = |t: Temp| temps = temps.max(t.0 as usize + 1);
    for block in &func.blocks {
        for instr in &block.instructions {
            let (uses, defs) = instr_use_def(instr);
            uses.into_iter().chain(defs).for_each(&mut see);
        }
        terminator_uses(&block.terminator).into_iter().for_each(&mut see);
    }
    temps
}

fn terminator_successors(term: &Terminator) -> Vec<BlockId> {
    match term {
        Terminator::Jump(b) => vec![*b],
        Terminator::CondJump { then_block, else_block, .. } => vec![*then_block, *else_block],
        Terminator::Switch { cases, default, .. } => {
            let mut v: Vec<BlockId> = cases.iter().map(|(_, b)| *b).collect();
            v.push(*default);
            v
        }
        Terminator::Return(_) | Terminator::TailCall { .. } | Terminator::Unreachable => vec![],
    }
}

pub fn terminator_uses(term: &Terminator) -> Vec<Temp> {
    match term {
        Terminator::Return(Some(t)) => vec![*t],
        Terminator::CondJump { cond, .. } => vec![*cond],
        Terminator::Switch { val, .. } => vec![*val],
        Terminator::TailCall { args, .. } => args.clone(),
        _ => vec![],
    }
}

/// Returns (uses, defs) for a block (not per-instruction, for fixpoint).
fn block_use_def(block: &BasicBlock, empty: &TempSet) -> (TempSet, TempSet) {
    let mut uses = empty.clone();
    let mut defs = empty.clone();

    for instr in &block.instructions {
        let (u, d) = instr_use_def(instr);
        let u = if matches!(instr, Instruction::Phi { .. }) { vec![] } else { u };
        // use set: temps used before being defined in this block.
        for t in u {
            if !defs.contains(&t) {
                uses.insert(t);
            }
        }
        for t in d {
            defs.insert(t);
        }
    }

    // Terminator uses.
    for t in terminator_uses(&block.terminator) {
        if !defs.contains(&t) {
            uses.insert(t);
        }
    }

    (uses, defs)
}

/// Returns (uses, defs) for a single instruction.
pub fn instr_use_def(instr: &Instruction) -> (Vec<Temp>, Vec<Temp>) {
    match instr {
        Instruction::Const { dst, .. } => (vec![], vec![*dst]),
        Instruction::Copy { dst, src } => (vec![*src], vec![*dst]),
        // Phi operands are conceptually used along the predecessor edges, not at the phi
        // itself; treating them as used here is a safe over-approximation for RC elision.
        Instruction::Phi { dst, incomings, .. } => {
            (incomings.iter().map(|(t, _)| *t).collect(), vec![*dst])
        }
        Instruction::Unary { dst, operand, .. } => (vec![*operand], vec![*dst]),
        Instruction::Binary { dst, lhs, rhs, .. } => (vec![*lhs, *rhs], vec![*dst]),
        Instruction::Coerce { dst, src, .. } => (vec![*src], vec![*dst]),
        Instruction::Call { dst, callee, args, .. } => {
            let mut uses = args.clone();
            if let CallTarget::Indirect(t) = callee {
                uses.push(*t);
            }
            (uses, vec![*dst])
        }
        Instruction::CallIntrinsic { dst, args, .. } => (args.clone(), vec![*dst]),
        Instruction::MakeClosure { dst, captures, .. } => (captures.clone(), vec![*dst]),
        Instruction::MakeNamedClosure { dst, .. } => (vec![], vec![*dst]),
        Instruction::MakeObject { dst, fields, spreads, computed_fields, .. } => {
            let mut uses: Vec<Temp> = fields.iter().map(|(_, t)| *t).collect();
            uses.extend(spreads.iter().copied());
            for (k, v) in computed_fields { uses.push(*k); uses.push(*v); }
            (uses, vec![*dst])
        }
        Instruction::MakeArray { dst, elements, spreads, .. } => {
            let mut uses = elements.clone();
            uses.extend(spreads.iter().map(|(_, t)| *t));
            (uses, vec![*dst])
        }
        Instruction::Index { dst, object, key, .. } => (vec![*object, *key], vec![*dst]),
        Instruction::IndexSet { object, key, value, .. } => (vec![*object, *key, *value], vec![]),
        Instruction::FieldGet { dst, object, .. } => (vec![*object], vec![*dst]),
        Instruction::FieldSet { object, value, .. } => (vec![*object, *value], vec![]),
        Instruction::SealedElemBase { dst, array, index, .. } => (vec![*array, *index], vec![*dst]),
        Instruction::SealedArrayFieldGet { dst, array, index, base, .. } => ([*array, *index].into_iter().chain(*base).collect(), vec![*dst]),
        Instruction::RangeInBounds { dst, list, first, bound, add, sub, .. } => {
            let mut uses = vec![*list, *first, *bound];
            uses.extend(add.iter().chain(sub.iter()).copied());
            (uses, vec![*dst])
        }
        Instruction::PrefetchElem { array, index, lookups, .. } => {
            ([*array, *index].into_iter().chain(lookups.iter().filter_map(|l| l.map_temp())).collect(), vec![])
        }
        Instruction::PrefetchChain { nodes, .. } => (nodes.iter().filter_map(|n| n.temp()).collect(), vec![]),
        Instruction::BoxedArrayFieldGet { dst, array, index, .. } => (vec![*array, *index], vec![*dst]),
        Instruction::EnvCapture { dst, env, .. } => (vec![*env], vec![*dst]),
        Instruction::ArrayLenCheck { dst, val, .. } => (vec![*val], vec![*dst]),
        Instruction::ObjectRest { dst, src, .. } => (vec![*src], vec![*dst]),
        Instruction::GlobalValSet { value, .. } => (vec![*value], vec![]),
        Instruction::GlobalValGet { dst, .. } => (vec![], vec![*dst]),
        Instruction::MakeCell { dst, init, .. } => (vec![*init], vec![*dst]),
        Instruction::CellGet { dst, cell, .. } => (vec![*cell], vec![*dst]),
        Instruction::CellSet { cell, value, .. } => (vec![*cell, *value], vec![]),
        Instruction::FreeCell { cell, .. } => (vec![*cell], vec![]),
        Instruction::Retain { val, .. } => (vec![*val], vec![]),
        Instruction::Release { val, .. } => (vec![*val], vec![]),
        Instruction::CloneBox { dst, src, .. } => (vec![*src], vec![*dst]),
        Instruction::FreeBoxShell { val } => (vec![*val], vec![]),
        Instruction::FreeBoxShellIfDistinct { val, other } => (vec![*val, *other], vec![]),
        Instruction::ReleaseIfDistinct { val, other } => (vec![*val, *other], vec![]),
        Instruction::ReleaseRawIfDistinct { val, other, .. } => (vec![*val, *other], vec![]),
        Instruction::IsType { dst, val, .. } => (vec![*val], vec![*dst]),
        Instruction::SumTagEq { dst, val, .. } => (vec![*val], vec![*dst]),
        Instruction::HasPattern { dst, val, .. } => (vec![*val], vec![*dst]),
        Instruction::MatchesSchema { dst, val, .. } => (vec![*val], vec![*dst]),
        Instruction::Box { dst, val, .. } => (vec![*val], vec![*dst]),
        Instruction::Unbox { dst, val, .. } => (vec![*val], vec![*dst]),
        Instruction::Bind { dst, src, .. } => (vec![*src], vec![*dst]),
        Instruction::CopyOut { dst, src, .. } => (vec![*src], vec![*dst]),
        Instruction::CopyInto { dest, src, .. } => (vec![*dest, *src], vec![]),
        Instruction::Panic { msg } => (vec![*msg], vec![]),
        // DEBUG-ONLY metadata marker: it neither uses nor defines a temp for ownership/liveness
        // purposes (`temp` is already defined by the preceding binding instruction; this only
        // RECORDS its name for DWARF). Reporting no uses/defs keeps RC elision and liveness — and
        // therefore non-debug semantics — completely unaffected. See `Instruction::DebugDeclare`.
        Instruction::DebugDeclare { .. } => (vec![], vec![]),
    }
}
