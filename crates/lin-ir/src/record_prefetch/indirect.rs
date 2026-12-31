//! Cache hints for reads whose address is loaded: `ys[f(xs[i])]` in a loop over `i`, and longer
//! chains of the same kind. The hardware prefetcher follows `xs` but cannot guess where `ys` is read,
//! so the address is computed for a later turn of the loop and that line fetched ahead. What such a
//! turn reads first in a loop of its own (the edges of the vertex `i` names) is fetched the same way.
//!
//! Hints go only in a loop which holds another loop. A turn of such a loop is long, so the processor
//! does not reach the next turn's reads by itself. A loop without one is left alone: the reads of
//! later turns are already in the processor's window when its turns are short, and when it is an
//! inner loop of few turns a hint ahead of the current turn lies past its end.

use crate::ir::{BlockId, HintNode, Instruction, LinFunction, Temp, Const};
use crate::liveness::instr_use_def;
use crate::rc_exact::successors;
use crate::unroll_hint::natural_loops;
use lin_check::types::Type;
use lin_parse::ast::BinOp;
use std::collections::{HashMap, HashSet};

/// How many turns ahead the first load of a chain is fetched; a chain of `n` spreads its loads over
/// this distance, so that each finds what it is computed from already fetched.
const DISTANCE: i64 = 16;
/// The hints of one loop: more streams than this crowd each other out.
const MOST_HINTS: usize = 8;

pub(super) fn run_function(func: &mut LinFunction) {
    let loops = merged_loops(func);
    if loops.is_empty() {
        return;
    }
    let mut definitions: HashMap<Temp, (BlockId, usize)> = HashMap::new();
    let mut at: HashMap<BlockId, usize> = HashMap::new();
    for (b, block) in func.blocks.iter().enumerate() {
        at.insert(block.id, b);
        for (k, instr) in block.instructions.iter().enumerate() {
            for t in instr_use_def(instr).1 {
                definitions.insert(t, (block.id, k));
            }
        }
    }
    let mut hints: Vec<(usize, Vec<Instruction>)> = Vec::new();
    for (header, body) in &loops {
        let header = *header;
        let inner: Vec<(BlockId, &HashSet<BlockId>)> =
            loops.iter().filter(|(h, _)| *h != header && body.contains(h)).map(|(h, b)| (*h, b)).collect();
        if inner.is_empty() {
            continue;
        }
        let shape = Shape::new(func, &at, &definitions, header, body, &inner);
        let found = shape.hints();
        if !found.is_empty() {
            let mut entries = func.blocks.iter().filter(|b| !body.contains(&b.id) && successors(&b.terminator).contains(&header));
            let entry = entries.next().map(|b| b.id).filter(|_| entries.next().is_none());
            let mut blocks: Vec<BlockId> = body.iter().copied().collect();
            blocks.sort_unstable_by_key(|b| at[b]);
            let found = found.into_iter().map(|(nodes, list, index)| Instruction::PrefetchChain {
                nodes,
                list,
                index,
                entry,
                body: blocks.clone(),
            });
            hints.push((at[&header], found.collect::<Vec<_>>()));
        }
    }
    for (b, found) in hints {
        let block = &mut func.blocks[b];
        let k = block.instructions.iter().take_while(|i| matches!(i, Instruction::Phi { .. })).count();
        let spans = block.instr_spans.len() == block.instructions.len();
        for hint in found.into_iter().rev() {
            if spans {
                let span = block.instr_spans.get(k).copied().unwrap_or_default();
                block.instr_spans.insert(k, span);
            }
            block.instructions.insert(k, hint);
        }
    }
}

/// The loops of `func`, those sharing a header taken together.
fn merged_loops(func: &LinFunction) -> Vec<(BlockId, HashSet<BlockId>)> {
    let mut merged: Vec<(BlockId, HashSet<BlockId>)> = Vec::new();
    for l in natural_loops(func) {
        match merged.iter_mut().find(|(h, _)| *h == l.header) {
            Some((_, body)) => body.extend(l.body),
            None => merged.push((l.header, l.body)),
        }
    }
    merged
}

struct Shape<'a> {
    func: &'a LinFunction,
    at: &'a HashMap<BlockId, usize>,
    definitions: &'a HashMap<Temp, (BlockId, usize)>,
    header: BlockId,
    body: &'a HashSet<BlockId>,
    inner: &'a [(BlockId, &'a HashSet<BlockId>)],
    /// Phis of the header, and cells written outside the inner loops, which step by one a turn.
    phi_counters: HashSet<Temp>,
    cell_counters: HashSet<Temp>,
}

/// An address computed ahead: the steps, and which of them loads what.
#[derive(Default)]
struct Chain {
    nodes: Vec<HintNode>,
    /// For each step, the number of loads in a row, each at an address from the one before, which
    /// depend on the counter.
    depth: Vec<u32>,
    /// Whether the step depends on the counter at all.
    moves: Vec<bool>,
}

impl Chain {
    fn push(&mut self, node: HintNode, depth: u32, moves: bool) -> usize {
        if let Some(k) = self.nodes.iter().position(|n| *n == node) {
            return k;
        }
        self.nodes.push(node);
        self.depth.push(depth);
        self.moves.push(moves);
        self.nodes.len() - 1
    }
}

impl<'a> Shape<'a> {
    fn new(
        func: &'a LinFunction,
        at: &'a HashMap<BlockId, usize>,
        definitions: &'a HashMap<Temp, (BlockId, usize)>,
        header: BlockId,
        body: &'a HashSet<BlockId>,
        inner: &'a [(BlockId, &'a HashSet<BlockId>)],
    ) -> Self {
        let mut shape = Shape {
            func,
            at,
            definitions,
            header,
            body,
            inner,
            phi_counters: HashSet::new(),
            cell_counters: HashSet::new(),
        };
        for instr in shape.instructions(header) {
            if let Instruction::Phi { dst, incomings, .. } = instr {
                if incomings.iter().any(|&(t, from)| body.contains(&from) && shape.steps(t, |x| x == *dst)) {
                    shape.phi_counters.insert(*dst);
                }
            }
        }
        for &b in body {
            if shape.in_inner(b) {
                continue;
            }
            for instr in shape.instructions(b) {
                if let Instruction::CellSet { cell, value, .. } = instr {
                    let reads_cell = |x: Temp| {
                        matches!(shape.definition(x), Some(Instruction::CellGet { cell: c, .. }) if c == cell)
                    };
                    if shape.steps(*value, reads_cell) {
                        shape.cell_counters.insert(*cell);
                    }
                }
            }
        }
        shape
    }

    fn instructions(&self, block: BlockId) -> &'a [Instruction] {
        &self.func.blocks[self.at[&block]].instructions
    }

    fn definition(&self, t: Temp) -> Option<&'a Instruction> {
        self.definitions.get(&t).map(|&(b, k)| &self.instructions(b)[k])
    }

    fn in_inner(&self, block: BlockId) -> bool {
        self.inner.iter().any(|(_, b)| b.contains(&block))
    }

    fn origin(&self, mut t: Temp) -> Temp {
        for _ in 0..16 {
            match self.definition(t) {
                Some(Instruction::Copy { src, .. } | Instruction::Bind { src, .. }) => t = *src,
                _ => break,
            }
        }
        t
    }

    /// Whether an inner loop's turns leave all of `temps` alone.
    fn from_outside_inner(&self, temps: &[Temp]) -> bool {
        temps.iter().all(|t| !self.definitions.get(t).is_some_and(|&(b, _)| self.in_inner(b)))
    }

    /// Whether `next` is one more than a temp `is_counter` accepts.
    fn steps(&self, next: Temp, is_counter: impl Fn(Temp) -> bool) -> bool {
        let one = |t: Temp| matches!(self.definition(self.origin(t)), Some(Instruction::Const { val: Const::Int(1, _), .. }));
        match self.definition(self.origin(next)) {
            Some(Instruction::Binary { op: BinOp::Add, lhs, rhs, .. }) => {
                (is_counter(self.origin(*lhs)) && one(*rhs)) || (is_counter(self.origin(*rhs)) && one(*lhs))
            }
            _ => false,
        }
    }

    /// One hint for each read of the loop at an address loaded from a list.
    fn hints(&self) -> Vec<(Vec<HintNode>, usize, usize)> {
        let mut blocks: Vec<BlockId> = self.body.iter().copied().collect();
        blocks.sort_unstable_by_key(|b| self.at[b]);
        // A first pass to find the longest chain, which sets how the distance is shared out.
        let mut reads = Vec::new();
        let mut longest = 0;
        for &b in &blocks {
            for instr in self.instructions(b) {
                let Instruction::Index { object, key, obj_ty, .. } = instr else { continue };
                if !is_flat_list(obj_ty) {
                    continue;
                }
                let Some((chain, list, index)) = self.chain(*object, *key, self.in_inner(b), 0) else { continue };
                if chain.depth[index] == 0 {
                    continue;
                }
                longest = longest.max(chain.depth[index]);
                reads.push((*object, *key, self.in_inner(b), chain.depth[index], (chain.nodes, list, index)));
            }
        }
        let mut hints = Vec::new();
        let mut seen: Vec<(String, String)> = Vec::new();
        for (object, key, inner, depth, shape) in reads {
            // An element a few along from one already fetched is on the same line or the next.
            let (nodes, list, index) = shape;
            let fetched = (describe(&nodes, list), describe(&nodes, without_offset(&nodes, index)));
            if hints.len() == MOST_HINTS || seen.contains(&fetched) {
                continue;
            }
            seen.push(fetched);
            let ahead = DISTANCE * i64::from(longest - depth + 1) / i64::from(longest);
            if let Some((chain, list, index)) = self.chain(object, key, inner, ahead.max(1)) {
                hints.push((chain.nodes, list, index));
            }
        }
        hints
    }

    fn chain(&self, object: Temp, key: Temp, inner: bool, ahead: i64) -> Option<(Chain, usize, usize)> {
        let mut chain = Chain::default();
        let index = self.evaluate(&mut chain, key, inner, ahead, 0)?;
        let list = self.evaluate(&mut chain, object, inner, ahead, 0)?;
        Some((chain, list, index))
    }

    /// The step computing the value `t` will have `ahead` turns of the loop from now, `None` when it
    /// cannot be had without running the loop. For a read in an inner loop it is the value on that
    /// loop's first turn.
    fn evaluate(&self, chain: &mut Chain, t: Temp, inner: bool, ahead: i64, steps: u32) -> Option<usize> {
        if steps > 24 {
            return None;
        }
        let Some(&(block, _)) = self.definitions.get(&t).filter(|(b, _)| self.body.contains(b)) else {
            return Some(chain.push(HintNode::Value(t), 0, false));
        };
        let go = |chain: &mut Chain, t: Temp| self.evaluate(chain, t, inner, ahead, steps + 1);
        match self.definition(t)? {
            Instruction::Phi { dst, ty, incomings } if block == self.header && self.phi_counters.contains(dst) => {
                let now = chain.push(HintNode::Value(*dst), 0, true);
                Some(self.ahead(chain, now, ty, ahead))
            }
            Instruction::Phi { incomings, .. } => {
                // An inner loop's counter starts from what comes in from outside it.
                let (_, loop_body) = self.inner.iter().find(|(h, _)| *h == block)?;
                let mut outside = incomings.iter().filter(|(_, from)| !loop_body.contains(from));
                let (start, _) = outside.next()?;
                outside.next().is_none().then_some(())?;
                go(chain, *start)
            }
            Instruction::CellGet { cell, ty, .. } => {
                if self.cell_counters.contains(cell) {
                    let now = chain.push(HintNode::Cell(*cell, ty.clone()), 0, true);
                    return Some(self.ahead(chain, now, ty, ahead));
                }
                // The value a turn gives the variable before any loop in it changes it.
                let mut given = Vec::new();
                let (mut written, mut declared) = (false, false);
                for &b in self.body {
                    for instr in self.instructions(b) {
                        match instr {
                            Instruction::MakeCell { dst, init: value, .. } | Instruction::CellSet { cell: dst, value, .. }
                                if dst == cell =>
                            {
                                written = true;
                                declared |= matches!(instr, Instruction::MakeCell { .. });
                                if !self.in_inner(b) {
                                    given.push(*value);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                let now = |chain: &mut Chain| Some(chain.push(HintNode::Cell(*cell, ty.clone()), 0, false));
                let found = match given[..] {
                    [value] => go(chain, value),
                    [] if !written => return now(chain),
                    _ => None,
                };
                // A list variable from outside which this turn replaces is still likely the same
                // list in a later one.
                found.or_else(|| if !declared && matches!(ty, Type::Array(_)) { now(chain) } else { None })
            }
            Instruction::Const { val: Const::Int(v, ty), .. } => Some(chain.push(HintNode::Int(*v, ty.clone()), 0, false)),
            Instruction::GlobalValGet { slot, ty, immutable: true, .. } => {
                Some(chain.push(HintNode::Global(*slot, ty.clone()), 0, false))
            }
            Instruction::Copy { src, .. } | Instruction::Bind { src, .. } => go(chain, *src),
            Instruction::Coerce { src, from_ty, to_ty, .. } if from_ty.is_integer() && to_ty.is_integer() => {
                let src = go(chain, *src)?;
                let node = HintNode::Coerce { src, from: from_ty.clone(), to: to_ty.clone() };
                Some(chain.push(node, chain.depth[src], chain.moves[src]))
            }
            Instruction::Binary { op, lhs, rhs, ty, .. } if ty.is_integer() && is_address_op(op) => {
                let before = chain.nodes.len();
                let l = go(chain, *lhs);
                let r = go(chain, *rhs);
                match (l, r) {
                    (Some(l), Some(r)) => {
                        let node = HintNode::Binary { op: op.clone(), lhs: l, rhs: r, ty: ty.clone() };
                        let depth = chain.depth[l].max(chain.depth[r]);
                        let moves = chain.moves[l] || chain.moves[r];
                        Some(chain.push(node, depth, moves))
                    }
                    // A small offset chosen on the way (a column of a row) is left out: the hint is
                    // for where the rest of the address points.
                    (Some(known), None) | (None, Some(known)) if matches!(op, BinOp::Add) && chain.depth[known] > 0 => {
                        Some(known)
                    }
                    _ => {
                        chain.nodes.truncate(before);
                        chain.depth.truncate(before);
                        chain.moves.truncate(before);
                        None
                    }
                }
            }
            Instruction::Index { object, key, obj_ty, .. } if is_flat_list(obj_ty) => {
                // What an inner loop loads as it goes is not known before it runs.
                if inner && self.in_inner(block) && !self.from_outside_inner(&[*object, *key]) {
                    return None;
                }
                let index = go(chain, *key)?;
                let list = go(chain, *object)?;
                let node = HintNode::Load { list, index, list_ty: obj_ty.clone() };
                let (depth, moves) = (chain.depth[list].max(chain.depth[index]), chain.moves[list] || chain.moves[index]);
                // The first load at a counter reads a list in order, which the hardware does well
                // by itself; it counts so that the load made from it is one deeper.
                Some(chain.push(node, depth + u32::from(chain.moves[index]), moves))
            }
            Instruction::SealedArrayFieldGet { array, index, field, arr_ty, result_ty, .. } => {
                if inner && self.in_inner(block) && !self.from_outside_inner(&[*array, *index]) {
                    return None;
                }
                self.element_field(chain, *array, *index, field, arr_ty, result_ty, inner, ahead, steps)
            }
            Instruction::FieldGet { object, field, obj_ty, result_ty, .. } => {
                match self.definition(self.origin(*object)) {
                    Some(Instruction::Index { object, key, obj_ty, .. }) if Type::sealed_array_elem(obj_ty).is_some() => {
                        self.element_field(chain, *object, *key, field, obj_ty, result_ty, inner, ahead, steps)
                    }
                    _ if Type::sealed_fields(obj_ty).is_some() => {
                        let object = go(chain, *object)?;
                        let node = HintNode::Field {
                            object,
                            field: field.clone(),
                            obj_ty: obj_ty.clone(),
                            result_ty: result_ty.clone(),
                        };
                        Some(chain.push(node, chain.depth[object], chain.moves[object]))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn element_field(
        &self,
        chain: &mut Chain,
        list: Temp,
        index: Temp,
        field: &str,
        list_ty: &Type,
        result_ty: &Type,
        inner: bool,
        ahead: i64,
        steps: u32,
    ) -> Option<usize> {
        let index = self.evaluate(chain, index, inner, ahead, steps + 1)?;
        let list = self.evaluate(chain, list, inner, ahead, steps + 1)?;
        let node = HintNode::ElemField {
            list,
            index,
            field: field.to_string(),
            list_ty: list_ty.clone(),
            result_ty: result_ty.clone(),
        };
        let (depth, moves) = (chain.depth[list].max(chain.depth[index]), chain.moves[list] || chain.moves[index]);
        Some(chain.push(node, depth, moves))
    }

    fn ahead(&self, chain: &mut Chain, now: usize, ty: &Type, ahead: i64) -> usize {
        let by = chain.push(HintNode::Int(ahead, ty.clone()), 0, false);
        chain.push(HintNode::Binary { op: BinOp::Add, lhs: now, rhs: by, ty: ty.clone() }, 0, true)
    }
}

/// `nodes[node]` written out, to compare steps of different chains.
fn describe(nodes: &[HintNode], node: usize) -> String {
    let of = |k: usize| describe(nodes, k);
    match &nodes[node] {
        HintNode::Binary { op, lhs, rhs, .. } => format!("({} {op:?} {})", of(*lhs), of(*rhs)),
        HintNode::Coerce { src, .. } => of(*src),
        HintNode::Field { object, field, .. } => format!("{}.{field}", of(*object)),
        HintNode::Load { list, index, .. } => format!("{}[{}]", of(*list), of(*index)),
        HintNode::ElemField { list, index, field, .. } => format!("{}[{}].{field}", of(*list), of(*index)),
        leaf => format!("{leaf:?}"),
    }
}

/// `node` without a small constant added to it.
fn without_offset(nodes: &[HintNode], node: usize) -> usize {
    match &nodes[node] {
        HintNode::Binary { op: BinOp::Add, lhs, rhs, .. } if matches!(nodes[*rhs], HintNode::Int(v, _) if v.abs() < 8) => *lhs,
        _ => node,
    }
}

fn is_address_op(op: &BinOp) -> bool {
    matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul)
}

fn is_flat_list(ty: &Type) -> bool {
    matches!(ty, Type::Array(e) if e.is_integer() || matches!(**e, Type::Float32 | Type::Float64))
}
