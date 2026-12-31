//! Cache hints for reads whose address is loaded: `ys[f(xs[i])]` in a loop over `i`, and longer
//! chains of the same kind. The hardware prefetcher follows `xs` but cannot guess where `ys` is read,
//! so the address is computed for a later turn of the loop and that line fetched ahead. What such a
//! turn reads first in a loop of its own (the edges of the vertex `i` names) is fetched the same way.
//!
//! Hints go only in a loop whose turns are long: at least half of them, taking each way of a branch
//! as equally likely, run a loop. The processor does not reach the next turn's reads of such a loop
//! by itself. Any other loop is left alone: the reads of later turns are already in the processor's
//! window when its turns are short, and when it is an inner loop of few turns a hint ahead of the
//! current turn lies past its end.
//!
//! A loop a turn runs may be written in the loop or in a function it calls (there, one over a range
//! or a list), and the same goes for the reads hinted, so that moving either into a helper leaves
//! the hints as they were.

use crate::ir::{BlockId, CallTarget, Const, FuncId, HintNode, Instruction, LinFunction, LinModule, Temp, Terminator};
use crate::liveness::instr_use_def;
use crate::rc_exact::successors;
use crate::unroll_hint::natural_loops;
use lin_check::types::Type;
use lin_parse::ast::BinOp;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

/// How many turns ahead the first load of a chain is fetched; a chain of `n` spreads its loads over
/// this distance, so that each finds what it is computed from already fetched.
const DISTANCE: i64 = 16;
/// The hints of one loop: more streams than this crowd each other out.
const MOST_HINTS: usize = 8;

/// How deep calls are followed for loops and reads.
const CALL_DEPTH: u32 = 2;
/// The largest function followed.
const LARGEST_CALLEE: usize = 400;

/// Add the hints to every function of `module`.
pub(super) fn run(module: &mut LinModule) {
    let found: Vec<Vec<(BlockId, Vec<Instruction>)>> = {
        let calls = Calls::new(module);
        module.functions.iter().map(|func| hints_of(&calls, func)).collect()
    };
    for (func, found) in module.functions.iter_mut().zip(found) {
        for (header, found) in found {
            let Some(block) = func.blocks.iter_mut().find(|b| b.id == header) else { continue };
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
}

/// The hints of each loop of `func`, to go at its header.
fn hints_of(calls: &Calls, func: &LinFunction) -> Vec<(BlockId, Vec<Instruction>)> {
    let loops = merged_loops(func);
    let mut hints = Vec::new();
    if loops.is_empty() {
        return hints;
    }
    let index = Index::new(func);
    for (header, body) in &loops {
        let header = *header;
        let inner: Vec<(BlockId, &HashSet<BlockId>)> =
            loops.iter().filter(|(h, _)| *h != header && body.contains(h)).map(|(h, b)| (*h, b)).collect();
        let long = Walk {
            calls,
            func,
            at: &index.at,
            loops: inner.iter().map(|(h, _)| *h).collect(),
            header: Some((header, body)),
            depth: 0,
            seen: HashMap::new(),
        }
        .share(header);
        if long < 0.5 {
            continue;
        }
        let shape = Shape::new(func, &index, header, body, &inner);
        let found = shape.hints(calls);
        if !found.is_empty() {
            let mut entries = func.blocks.iter().filter(|b| !body.contains(&b.id) && successors(&b.terminator).contains(&header));
            let entry = entries.next().map(|b| b.id).filter(|_| entries.next().is_none());
            let mut blocks: Vec<BlockId> = body.iter().copied().collect();
            blocks.sort_unstable_by_key(|b| index.at[b]);
            let found = found.into_iter().map(|(nodes, list, index)| Instruction::PrefetchChain {
                nodes,
                list,
                index,
                entry,
                body: blocks.clone(),
            });
            hints.push((header, found.collect::<Vec<_>>()));
        }
    }
    hints
}

/// The headers of the loops of `func` which run a length known on the way in: a counter steps to a
/// bound and nothing else leaves. A loop which stops at what it finds may well take no turn, so one
/// of a called function does not make its caller's turns long.
fn counted_loops(func: &LinFunction, index: &Index) -> HashSet<BlockId> {
    let mut counted = HashSet::new();
    for (header, body) in merged_loops(func) {
        let leaves_elsewhere = body.iter().filter(|b| **b != header).any(|b| {
            successors(&func.blocks[index.at[b]].terminator).iter().any(|next| {
                !body.contains(next) && !matches!(func.blocks[index.at[next]].terminator, Terminator::Unreachable)
            })
        });
        if !leaves_elsewhere && !Shape::new(func, index, header, &body, &[]).phi_counters.is_empty() {
            counted.insert(header);
        }
    }
    counted
}

/// Where the blocks and definitions of a function are.
struct Index {
    at: HashMap<BlockId, usize>,
    definitions: HashMap<Temp, (BlockId, usize)>,
}

impl Index {
    fn new(func: &LinFunction) -> Self {
        let mut definitions = HashMap::new();
        let mut at = HashMap::new();
        for (b, block) in func.blocks.iter().enumerate() {
            at.insert(block.id, b);
            for (k, instr) in block.instructions.iter().enumerate() {
                for t in instr_use_def(instr).1 {
                    definitions.insert(t, (block.id, k));
                }
            }
        }
        Index { at, definitions }
    }
}

/// The functions of a module, as calls name them.
struct Calls<'a> {
    ids: HashMap<FuncId, &'a LinFunction>,
    names: HashMap<&'a str, &'a LinFunction>,
    /// The share of each function's ways which run a loop, by how deep it was reached.
    shares: RefCell<HashMap<(FuncId, u32), f64>>,
}

impl<'a> Calls<'a> {
    fn new(module: &'a LinModule) -> Self {
        let ids = module.functions.iter().map(|f| (f.id, f)).collect();
        let names = module.functions.iter().filter_map(|f| Some((f.name.as_deref()?, f))).collect();
        Calls { ids, names, shares: RefCell::default() }
    }

    /// The function `instr` calls, when it is one of this module's which is small enough to follow.
    fn callee<'i>(&self, instr: &'i Instruction) -> Option<(&'a LinFunction, &'i [Temp])> {
        let Instruction::Call { callee, args, .. } = instr else { return None };
        let func = match callee {
            CallTarget::Direct(id) => *self.ids.get(id)?,
            CallTarget::Named(name) => *self.names.get(name.as_str())?,
            CallTarget::Indirect(_) => return None,
        };
        let small = func.blocks.iter().map(|b| b.instructions.len()).sum::<usize>() <= LARGEST_CALLEE;
        (small && !func.is_closure && args.len() == func.params.len()).then_some((func, args))
    }
}

/// The share of the ways from a block which run a loop.
struct Walk<'a, 'b> {
    calls: &'b Calls<'a>,
    func: &'b LinFunction,
    at: &'b HashMap<BlockId, usize>,
    /// The headers of the loops counted.
    loops: HashSet<BlockId>,
    /// The loop walked, when it is one turn of a loop and not a call of a function.
    header: Option<(BlockId, &'b HashSet<BlockId>)>,
    depth: u32,
    seen: HashMap<BlockId, f64>,
}

impl Walk<'_, '_> {
    fn share(&mut self, block: BlockId) -> f64 {
        if self.loops.contains(&block) {
            return 1.0;
        }
        if let Some(&share) = self.seen.get(&block) {
            return share;
        }
        self.seen.insert(block, 0.0);
        let at = &self.func.blocks[self.at[&block]];
        let mut called = 0.0f64;
        if self.depth < CALL_DEPTH {
            for instr in &at.instructions {
                let Some((func, _)) = self.calls.callee(instr) else { continue };
                if func.id != self.func.id {
                    called = called.max(share_of_call(self.calls, func, self.depth + 1));
                }
            }
        }
        // A way which leaves the loop or faults is not a turn.
        let ways: Vec<BlockId> = successors(&at.terminator)
            .into_iter()
            .filter(|next| self.header.is_none_or(|(_, body)| body.contains(next)))
            .filter(|next| !matches!(self.func.blocks[self.at[next]].terminator, Terminator::Unreachable))
            .collect();
        let mut rest = 0.0;
        for &next in &ways {
            if self.header.is_none_or(|(header, _)| next != header) {
                rest += self.share(next);
            }
        }
        let rest = rest / ways.len().max(1) as f64;
        let share = called + (1.0 - called) * rest;
        self.seen.insert(block, share);
        share
    }
}

fn share_of_call(calls: &Calls, func: &LinFunction, depth: u32) -> f64 {
    let Some(entry) = func.blocks.first().map(|b| b.id) else { return 0.0 };
    if let Some(&share) = calls.shares.borrow().get(&(func.id, depth)) {
        return share;
    }
    let index = Index::new(func);
    let loops = counted_loops(func, &index);
    let share = Walk { calls, func, at: &index.at, loops, header: None, depth, seen: HashMap::new() }.share(entry);
    calls.shares.borrow_mut().insert((func.id, depth), share);
    share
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

/// A loop, or a function called in one, whose reads are hinted.
struct Shape<'a> {
    func: &'a LinFunction,
    at: &'a HashMap<BlockId, usize>,
    definitions: &'a HashMap<Temp, (BlockId, usize)>,
    header: BlockId,
    body: &'a HashSet<BlockId>,
    inner: &'a [(BlockId, &'a HashSet<BlockId>)],
    /// For a called function, the caller and the argument given for each parameter.
    caller: Option<(&'a Shape<'a>, HashMap<Temp, Temp>)>,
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
        index: &'a Index,
        header: BlockId,
        body: &'a HashSet<BlockId>,
        inner: &'a [(BlockId, &'a HashSet<BlockId>)],
    ) -> Self {
        let mut shape = Shape {
            func,
            at: &index.at,
            definitions: &index.definitions,
            header,
            body,
            inner,
            caller: None,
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

    /// Where `t` was made: in a called function, a parameter is followed to the argument.
    fn source(&self, t: Temp) -> (&Shape<'a>, Temp) {
        let t = self.origin(t);
        match &self.caller {
            Some((caller, params)) if params.contains_key(&t) => caller.source(params[&t]),
            _ => (self, t),
        }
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

    /// Hand `see` each read of a flat list in the loop and in the functions it calls, in order:
    /// the frame it is in, the list, the index and whether it is in an inner loop.
    fn reads(&self, calls: &Calls, depth: u32, in_inner: bool, see: &mut dyn FnMut(&Shape, Temp, Temp, bool)) {
        let mut blocks: Vec<BlockId> = self.body.iter().copied().collect();
        blocks.sort_unstable_by_key(|b| self.at[b]);
        for &b in &blocks {
            let inner = in_inner || self.in_inner(b);
            for instr in self.instructions(b) {
                if let Instruction::Index { object, key, obj_ty, .. } = instr {
                    if is_flat_list(obj_ty) {
                        see(self, *object, *key, self.in_inner(b));
                    }
                }
                // A call in an inner loop takes values which that loop loads as it goes.
                if inner || depth == CALL_DEPTH {
                    continue;
                }
                let Some((func, args)) = calls.callee(instr) else { continue };
                if func.id == self.func.id || func.blocks.is_empty() {
                    continue;
                }
                let index = Index::new(func);
                let body: HashSet<BlockId> = func.blocks.iter().map(|b| b.id).collect();
                let loops = merged_loops(func);
                let inner: Vec<(BlockId, &HashSet<BlockId>)> = loops.iter().map(|(h, b)| (*h, b)).collect();
                let params = func.params.iter().map(|p| p.0).zip(args.iter().copied()).collect();
                let frame = Shape {
                    func,
                    at: &index.at,
                    definitions: &index.definitions,
                    header: func.blocks[0].id,
                    body: &body,
                    inner: &inner,
                    caller: Some((self, params)),
                    phi_counters: HashSet::new(),
                    cell_counters: HashSet::new(),
                };
                frame.reads(calls, depth + 1, false, see);
            }
        }
    }

    /// One hint for each read of the loop at an address loaded from a list.
    fn hints(&self, calls: &Calls) -> Vec<(Vec<HintNode>, usize, usize)> {
        // A first pass to find the longest chain, which sets how the distance is shared out.
        let mut longest = 0;
        self.reads(calls, 0, false, &mut |frame, object, key, inner| {
            if let Some((chain, _, index)) = frame.chain(object, key, inner, 0) {
                longest = longest.max(chain.depth[index]);
            }
        });
        let mut hints = Vec::new();
        let mut seen: Vec<(String, String)> = Vec::new();
        self.reads(calls, 0, false, &mut |frame, object, key, inner| {
            let Some((chain, list, index)) = frame.chain(object, key, inner, 0) else { return };
            let depth = chain.depth[index];
            // An element a few along from one already fetched is on the same line or the next.
            let fetched = (describe(&chain.nodes, list), describe(&chain.nodes, without_offset(&chain.nodes, index)));
            if depth == 0 || hints.len() == MOST_HINTS || seen.contains(&fetched) {
                return;
            }
            seen.push(fetched);
            let ahead = DISTANCE * i64::from(longest - depth + 1) / i64::from(longest);
            if let Some((chain, list, index)) = frame.chain(object, key, inner, ahead.max(1)) {
                hints.push((chain.nodes, list, index));
            }
        });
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
        if let Some((caller, params)) = &self.caller {
            if let Some(&given) = params.get(&t) {
                return caller.evaluate(chain, given, false, ahead, steps + 1);
            }
            if !self.definitions.contains_key(&t) {
                return None;
            }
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
                // A called function's own variables are not there to read.
                let now = |chain: &mut Chain| {
                    self.caller.is_none().then(|| chain.push(HintNode::Cell(*cell, ty.clone()), 0, false))
                };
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
                let (frame, record) = self.source(*object);
                let in_loop = std::ptr::eq(frame, self) && inner;
                match frame.definition(record) {
                    Some(Instruction::Index { object, key, obj_ty, .. }) if Type::sealed_array_elem(obj_ty).is_some() => {
                        frame.element_field(chain, *object, *key, field, obj_ty, result_ty, in_loop, ahead, steps)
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
