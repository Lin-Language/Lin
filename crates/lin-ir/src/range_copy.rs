//! A second copy of a counted loop without its bounds checks (PERFORMANCE.md § Loop range checks).
//!
//! An innermost loop whose counter steps by one up to a bound, and whose list indexes are the counter
//! plus something fixed in the loop, can have its whole range checked before it is entered. Where
//! every list holds the range, and every list written takes writes, a copy of the loop runs with no
//! checks; otherwise the loop as written runs, and faults where and when it always did. Without the
//! checks the copy has a single way out, which the vectoriser needs for a vector epilogue.
//!
//! The loop may do nothing which could change a list's length, storage or read-only mark: it holds
//! only scalar work, reads of fixed values and element reads and writes of flat number lists.

use std::collections::{HashMap, HashSet};

use lin_check::types::Type;
use lin_parse::ast::BinOp;

use crate::ir::*;
use crate::unroll_hint::Loop;

/// Loops with more instructions than this are not copied.
const BODY_CAP: usize = 80;
/// Loops copied per function.
const FUNCTION_CAP: usize = 16;

pub fn run(module: &mut LinModule) {
    if std::env::var_os("LIN_NO_RANGE_COPY").is_some() {
        return;
    }
    for func in &mut module.functions {
        let mut done = HashSet::new();
        while done.len() < FUNCTION_CAP * 2 {
            let loops = crate::unroll_hint::natural_loops(func);
            let next = loops
                .iter()
                .filter(|l| !done.contains(&l.header))
                .filter(|l| loops.iter().all(|other| other.header == l.header || !l.body.contains(&other.header)))
                .filter(|l| loops.iter().filter(|other| other.header == l.header).count() == 1)
                .find_map(|l| plan(func, l).map(|plan| (l.header, plan)));
            let Some((header, plan)) = next else { break };
            done.insert(header);
            done.insert(copy_loop(func, plan));
        }
    }
}

/// A sum: the values added and subtracted, with the counter once or not at all.
#[derive(Clone, Default)]
struct Sum {
    counter: bool,
    add: Vec<Temp>,
    sub: Vec<Temp>,
}

/// One list access to check before the loop: `list[first + add - sub ..< bound + add - sub]`.
struct Check {
    list: Temp,
    elem: Type,
    add: Vec<Temp>,
    sub: Vec<Temp>,
    write: bool,
}

struct Plan {
    header: BlockId,
    latch: BlockId,
    /// The one block which enters the loop, and the one it leaves to.
    entry: BlockId,
    exit: BlockId,
    /// The loop's blocks, in function order.
    body: Vec<BlockId>,
    first: Temp,
    bound: Temp,
    checks: Vec<Check>,
}

fn successors(t: &Terminator) -> Vec<BlockId> {
    match t {
        Terminator::Jump(b) => vec![*b],
        Terminator::CondJump { then_block, else_block, .. } => vec![*then_block, *else_block],
        Terminator::Switch { cases, default, .. } => cases.iter().map(|c| c.1).chain([*default]).collect(),
        Terminator::Return(_) | Terminator::TailCall { .. } | Terminator::Unreachable => vec![],
    }
}

fn retarget(t: &mut Terminator, to: impl Fn(BlockId) -> BlockId) {
    match t {
        Terminator::Jump(b) => *b = to(*b),
        Terminator::CondJump { then_block, else_block, .. } => {
            *then_block = to(*then_block);
            *else_block = to(*else_block);
        }
        Terminator::Switch { cases, default, .. } => {
            cases.iter_mut().for_each(|c| c.1 = to(c.1));
            *default = to(*default);
        }
        _ => {}
    }
}

fn terminator_use(t: &mut Terminator) -> Vec<&mut Temp> {
    match t {
        Terminator::Return(Some(v)) => vec![v],
        Terminator::CondJump { cond, .. } => vec![cond],
        Terminator::Switch { val, .. } => vec![val],
        Terminator::TailCall { args, .. } => args.iter_mut().collect(),
        _ => vec![],
    }
}

fn is_number(ty: &Type) -> bool {
    ty.is_numeric()
}

fn is_scalar(ty: &Type) -> bool {
    ty.is_numeric() || matches!(ty, Type::Bool | Type::Null)
}

/// The element type of a list whose elements are stored unboxed.
fn flat_element(ty: &Type) -> Option<&Type> {
    match ty {
        Type::Array(elem) if is_number(elem) => Some(elem),
        _ => None,
    }
}

struct Body<'a> {
    defs: HashMap<Temp, &'a Instruction>,
    /// Cells assigned in the loop.
    set_cells: HashSet<Temp>,
    types: &'a HashMap<Temp, Type>,
    /// What the loop defines in blocks which every turn runs.
    every_turn: HashSet<Temp>,
}

impl Body<'_> {
    /// Whether `t` has the same value on every turn and can be worked out before the first.
    fn fixed(&self, t: Temp, depth: u8) -> bool {
        let Some(instr) = self.defs.get(&t) else { return true };
        if depth > 16 {
            return false;
        }
        let pure = match instr {
            Instruction::Const { .. } | Instruction::Copy { .. } | Instruction::Bind { .. }
            | Instruction::EnvCapture { .. } | Instruction::GlobalValGet { .. } => true,
            Instruction::Coerce { from_ty, to_ty, .. } => is_number(from_ty) && is_number(to_ty),
            Instruction::Binary { op: BinOp::Add | BinOp::Sub | BinOp::Mul, operand_ty, .. } => is_number(operand_ty),
            Instruction::CellGet { cell, .. } => !self.set_cells.contains(cell),
            // A record read on every turn, by its own type and not one the loop has narrowed it to. The
            // checks are only reached when the loop has a turn, so this read happens either way, even
            // of a record still null because its module `val` is not yet initialised.
            Instruction::FieldGet { object, obj_ty, .. } => {
                self.every_turn.contains(&t)
                    && Type::sealed_fields(obj_ty).is_some()
                    && self.types.get(object).is_some_and(|t| Type::sealed_fields(t).is_some())
            }
            _ => false,
        };
        pure && crate::liveness::instr_use_def(instr).0.iter().all(|&u| self.fixed(u, depth + 1))
    }

    /// `t` without the copies of it.
    fn origin(&self, mut t: Temp) -> Temp {
        for _ in 0..16 {
            match self.defs.get(&t) {
                Some(Instruction::Copy { src, .. } | Instruction::Bind { src, .. }) => t = *src,
                _ => break,
            }
        }
        t
    }

    /// `t` as a sum, the counter being `counter`. Integer addition wraps, so a key which is such a
    /// sum equals the exact sum wherever that is within its type.
    fn sum(&self, t: Temp, counter: Temp, depth: u8) -> Option<Sum> {
        if t == counter {
            return Some(Sum { counter: true, ..Sum::default() });
        }
        if self.fixed(t, 0) {
            return Some(Sum { add: vec![t], ..Sum::default() });
        }
        if depth > 8 {
            return None;
        }
        match self.defs.get(&t)? {
            Instruction::Copy { src, .. } | Instruction::Bind { src, .. } => self.sum(*src, counter, depth + 1),
            // Only the counter itself may change width, as a widened sum may have wrapped first, and
            // not to a type too narrow to hold an index, or to an unsigned one.
            Instruction::Coerce { src, from_ty, to_ty: Type::Int32 | Type::Int64, .. } if from_ty.is_integer() => {
                (self.origin(*src) == counter).then(|| Sum { counter: true, ..Sum::default() })
            }
            Instruction::Binary { op: op @ (BinOp::Add | BinOp::Sub), lhs, rhs, ty, .. }
                if matches!(ty, Type::Int32 | Type::Int64) =>
            {
                let (mut l, r) = (self.sum(*lhs, counter, depth + 1)?, self.sum(*rhs, counter, depth + 1)?);
                let negated = *op == BinOp::Sub;
                if (l.counter && r.counter) || (r.counter && negated) {
                    return None;
                }
                l.counter |= r.counter;
                let (add, sub) = if negated { (r.sub, r.add) } else { (r.add, r.sub) };
                l.add.extend(add);
                l.sub.extend(sub);
                Some(l)
            }
            _ => None,
        }
    }

    /// Whether `instr` can leave every list as it was.
    fn harmless(&self, instr: &Instruction) -> bool {
        match instr {
            Instruction::Const { val, .. } => !matches!(val, Const::Str(_)),
            Instruction::Copy { .. } | Instruction::Bind { .. } | Instruction::EnvCapture { .. }
            | Instruction::GlobalValGet { .. } | Instruction::CellGet { .. } | Instruction::DebugDeclare { .. } => true,
            Instruction::Coerce { from_ty, to_ty, .. } => is_scalar(from_ty) && is_scalar(to_ty),
            Instruction::Unary { ty, .. } => is_scalar(ty),
            Instruction::Binary { operand_ty, .. } => is_scalar(operand_ty),
            Instruction::Phi { ty, .. } => is_scalar(ty),
            Instruction::CellSet { ty, .. } => is_scalar(ty),
            Instruction::FieldGet { obj_ty, .. } => Type::sealed_fields(obj_ty).is_some(),
            Instruction::Index { obj_ty, key_ty, .. } => flat_element(obj_ty).is_some() && key_ty.is_integer(),
            Instruction::IndexSet { obj_ty, key_ty, val_ty, value, .. } => {
                flat_element(obj_ty) == Some(val_ty)
                    && key_ty.is_integer()
                    && self.types.get(value).is_none_or(|t| t == val_ty)
            }
            _ => false,
        }
    }
}

/// Whether no path around `l`, from its header to its latch, misses `block`.
fn runs_every_turn(func: &LinFunction, l: &Loop, block: BlockId) -> bool {
    if block == l.header {
        return true;
    }
    let mut seen = HashSet::from([block]);
    let mut work = vec![l.header];
    while let Some(at) = work.pop() {
        if !l.body.contains(&at) || !seen.insert(at) {
            continue;
        }
        if at == l.latch {
            return false;
        }
        if let Some(b) = func.blocks.iter().find(|b| b.id == at) {
            work.extend(successors(&b.terminator));
        }
    }
    true
}

fn plan(func: &LinFunction, l: &Loop) -> Option<Plan> {
    let body: Vec<BlockId> = func.blocks.iter().map(|b| b.id).filter(|id| l.body.contains(id)).collect();
    let block = |id: BlockId| func.blocks.iter().find(|b| b.id == id);
    let mut entries = Vec::new();
    let mut exits = HashSet::new();
    let mut exit_predecessors = Vec::new();
    for b in &func.blocks {
        for next in successors(&b.terminator) {
            let inside = l.body.contains(&b.id);
            if next == l.header && !inside {
                entries.push(b.id);
            }
            if inside && !l.body.contains(&next) {
                exits.insert(next);
            }
        }
    }
    let ([entry], 1) = (entries.as_slice(), exits.len()) else { return None };
    let exit = *exits.iter().next()?;
    for b in &func.blocks {
        if successors(&b.terminator).contains(&exit) {
            exit_predecessors.push(b.id);
        }
    }
    if exit_predecessors.iter().any(|p| !l.body.contains(p)) || func.blocks.first()?.id == l.header {
        return None;
    }

    let instructions = || body.iter().filter_map(|&id| block(id)).flat_map(|b| &b.instructions);
    if instructions().count() > BODY_CAP {
        return None;
    }
    let every_turn = body
        .iter()
        .filter(|&&id| runs_every_turn(func, l, id))
        .filter_map(|&id| block(id))
        .flat_map(|b| &b.instructions)
        .flat_map(|i| crate::liveness::instr_use_def(i).1)
        .collect();
    let mut inside = Body { defs: HashMap::new(), set_cells: HashSet::new(), types: &func.temp_types, every_turn };
    for instr in instructions() {
        for def in crate::liveness::instr_use_def(instr).1 {
            inside.defs.insert(def, instr);
        }
        if let Instruction::CellSet { cell, .. } = instr {
            inside.set_cells.insert(*cell);
        }
    }
    if !instructions().all(|i| inside.harmless(i)) {
        return None;
    }
    // Side tables keyed by a temp the copy would have to repeat.
    if inside.defs.keys().any(|t| {
        func.substr_fuse.contains_key(t) || func.getset_fuse.contains_key(t) || func.alias_boxes.contains_key(t)
            || func.borrowed_record_lists.contains(t) || func.read_parent.contains_key(t)
    }) {
        return None;
    }

    // `while counter < bound`, the counter starting at `first` and stepping by one.
    let header = block(l.header)?;
    let Terminator::CondJump { cond, then_block, else_block } = header.terminator else { return None };
    if !l.body.contains(&then_block) || else_block != exit {
        return None;
    }
    let Some(Instruction::Binary { op: BinOp::Lt, lhs: counter, rhs: bound, operand_ty: Type::Int32 | Type::Int64, .. }) =
        inside.defs.get(&cond)
    else {
        return None;
    };
    let (counter, bound) = (*counter, *bound);
    if !inside.fixed(bound, 0) {
        return None;
    }
    let first = header.instructions.iter().find_map(|i| {
        let Instruction::Phi { dst, incomings, .. } = i else { return None };
        if *dst != counter || incomings.len() != 2 {
            return None;
        }
        let (_, first) = incomings.iter().find(|(_, b)| b == entry).map(|&(t, b)| (b, t))?;
        let (step, _) = incomings.iter().find(|(_, b)| *b == l.latch)?;
        let Some(Instruction::Binary { op: BinOp::Add, lhs, rhs, .. }) = inside.defs.get(&inside.origin(*step)) else { return None };
        let one = |t: Temp| matches!(inside.defs.get(&inside.origin(t)), Some(Instruction::Const { val: Const::Int(1, _), .. }));
        let steps = (inside.origin(*lhs) == counter && one(*rhs)) || (inside.origin(*rhs) == counter && one(*lhs));
        steps.then_some(first)
    })?;

    let mut checks: Vec<Check> = Vec::new();
    let mut unproven = false;
    for instr in instructions() {
        let (object, key, obj_ty, write, proven) = match instr {
            Instruction::Index { object, key, obj_ty, proven_inbounds, .. } => (*object, *key, obj_ty, false, *proven_inbounds),
            Instruction::IndexSet { object, key, obj_ty, proven_inbounds, .. } => (*object, *key, obj_ty, true, *proven_inbounds),
            _ => continue,
        };
        if !inside.fixed(object, 0) || inside.types.get(&object).and_then(flat_element).is_none() {
            return None;
        }
        let sum = inside.sum(key, counter, 0)?;
        if !sum.counter {
            return None;
        }
        unproven |= !proven;
        let list = inside.origin(object);
        let elem = flat_element(obj_ty)?.clone();
        let origins = |ts: &[Temp]| ts.iter().map(|&t| inside.origin(t)).collect::<Vec<_>>();
        let (add, sub) = (origins(&sum.add), origins(&sum.sub));
        match checks.iter_mut().find(|c| c.list == list && c.add == add && c.sub == sub) {
            Some(check) => check.write |= write,
            None => checks.push(Check { list, elem, add, sub, write }),
        }
    }
    if !unproven {
        return None;
    }
    Some(Plan { header: l.header, latch: l.latch, entry: *entry, exit, body, first, bound, checks })
}

struct Fresh<'a> {
    func: &'a mut LinFunction,
    next_block: u32,
}

impl Fresh<'_> {
    fn temp(&mut self, like: Option<Temp>, ty: Option<Type>) -> Temp {
        let t = Temp(self.func.temp_count);
        self.func.temp_count += 1;
        if let Some(ty) = ty.or_else(|| like.and_then(|l| self.func.temp_types.get(&l).cloned())) {
            self.func.temp_types.insert(t, ty);
        }
        if let Some(like) = like {
            if let Some(repr) = self.func.repr.get(like.0 as usize).cloned() {
                self.func.repr.resize(t.0 as usize + 1, crate::repr::Repr::boxed_opaque());
                self.func.repr[t.0 as usize] = repr;
            }
            if self.func.never_frozen.contains(&like) {
                self.func.never_frozen.insert(t);
            }
            if self.func.rc_taken.contains(&like) {
                self.func.rc_taken.insert(t);
            }
        }
        t
    }

    fn block(&mut self) -> BlockId {
        self.next_block += 1;
        BlockId(self.next_block - 1)
    }
}

/// A copy of `instr` with its operands renamed and `dst` in place of what it defines.
fn renamed(instr: &Instruction, names: &HashMap<Temp, Temp>) -> Instruction {
    let mut copy = instr.clone();
    let (mut uses, defs) = crate::liveness::instr_use_def(instr);
    uses.sort_by_key(|t| t.0);
    uses.dedup();
    for t in uses {
        if let Some(&new) = names.get(&t) {
            crate::rc_elide::substitute_temp_in_instr(&mut copy, t, new);
        }
    }
    if let Some(&new) = defs.first().and_then(|d| names.get(d)) {
        match &mut copy {
            Instruction::Const { dst, .. } | Instruction::Copy { dst, .. } | Instruction::Bind { dst, .. }
            | Instruction::EnvCapture { dst, .. } | Instruction::GlobalValGet { dst, .. } | Instruction::CellGet { dst, .. }
            | Instruction::Coerce { dst, .. } | Instruction::Unary { dst, .. } | Instruction::Binary { dst, .. }
            | Instruction::Phi { dst, .. } | Instruction::FieldGet { dst, .. } | Instruction::Index { dst, .. } => *dst = new,
            other => unreachable!("not an instruction of a copied loop: {other:?}"),
        }
    }
    copy
}

fn new_block(id: BlockId, instructions: Vec<Instruction>, terminator: Terminator) -> BasicBlock {
    let instr_spans = vec![None; instructions.len()];
    BasicBlock { id, label: None, instructions, terminator, span: None, instr_spans }
}

/// Put the checks of `plan` and the unchecked copy of its loop in front of it. Returns the copy's header.
fn copy_loop(func: &mut LinFunction, plan: Plan) -> BlockId {
    let original: Vec<BasicBlock> =
        plan.body.iter().filter_map(|&id| func.blocks.iter().find(|b| b.id == id)).cloned().collect();
    let mut defs: HashMap<Temp, Instruction> = HashMap::new();
    for instr in original.iter().flat_map(|b| &b.instructions) {
        for def in crate::liveness::instr_use_def(instr).1 {
            defs.insert(def, instr.clone());
        }
    }
    let next_block = func.blocks.iter().map(|b| b.id.0).max().unwrap_or(0) + 1;
    let mut fresh = Fresh { func, next_block };

    // The unchecked copy.
    let blocks: HashMap<BlockId, BlockId> = plan.body.iter().map(|&b| (b, fresh.block())).collect();
    let mut names: HashMap<Temp, Temp> = HashMap::new();
    for instr in original.iter().flat_map(|b| &b.instructions) {
        if matches!(instr, Instruction::DebugDeclare { .. }) {
            continue;
        }
        for def in crate::liveness::instr_use_def(instr).1 {
            let new = fresh.temp(Some(def), None);
            names.insert(def, new);
        }
    }
    let fast_entry = fresh.block();
    let slow_entry = fresh.block();
    let mut copies = Vec::new();
    let mut narrow = false;
    for b in &original {
        let mut instructions = Vec::new();
        let mut spans = Vec::new();
        for (at, instr) in b.instructions.iter().enumerate() {
            if matches!(instr, Instruction::DebugDeclare { .. }) {
                continue;
            }
            let mut copy = renamed(instr, &names);
            match &mut copy {
                Instruction::Phi { incomings, .. } => {
                    for (_, from) in incomings.iter_mut() {
                        *from = blocks.get(from).copied().unwrap_or(fast_entry);
                    }
                }
                Instruction::Index { proven_inbounds, .. } => *proven_inbounds = true,
                Instruction::IndexSet { object, key, val_ty, proven_inbounds, .. } => {
                    *proven_inbounds = true;
                    narrow |= matches!(val_ty, Type::Int8 | Type::UInt8);
                    fresh.func.checked_writes.insert((*object, *key));
                }
                _ => {}
            }
            instructions.push(copy);
            spans.push(b.instr_spans.get(at).copied().flatten());
        }
        let mut terminator = b.terminator.clone();
        retarget(&mut terminator, |t| blocks.get(&t).copied().unwrap_or(t));
        for t in terminator_use(&mut terminator) {
            *t = names.get(t).copied().unwrap_or(*t);
        }
        copies.push(BasicBlock {
            id: blocks[&b.id],
            label: None,
            instructions,
            terminator,
            span: b.span,
            instr_spans: spans,
        });
    }
    if narrow {
        fresh.func.interleaved_loops.insert(blocks[&plan.latch]);
    }

    // The checks, each in a block which gives up as soon as one fails.
    let mut ahead: HashMap<Temp, Temp> = HashMap::new();
    let turns = fresh.block();
    let guards: Vec<BlockId> = plan.checks.iter().map(|_| fresh.block()).collect();
    let mut guard_blocks = Vec::new();
    // A loop with no turns reads nothing, so neither may the checks.
    let mut instructions = Vec::new();
    let first = hoisted(plan.first, &defs, &mut ahead, &mut fresh, &mut instructions);
    let bound = hoisted(plan.bound, &defs, &mut ahead, &mut fresh, &mut instructions);
    let has_turns = fresh.temp(None, Some(Type::Bool));
    let operand_ty = fresh.func.temp_types.get(&plan.bound).cloned().unwrap_or(Type::Int32);
    instructions.push(Instruction::Binary { dst: has_turns, op: BinOp::Lt, lhs: first, rhs: bound, operand_ty, ty: Type::Bool });
    guard_blocks.push(new_block(turns, instructions, Terminator::CondJump { cond: has_turns, then_block: guards[0], else_block: slow_entry }));
    for (i, check) in plan.checks.iter().enumerate() {
        let mut instructions = Vec::new();
        let mut hoist = |t: Temp, fresh: &mut Fresh, out: &mut Vec<Instruction>| {
            hoisted(t, &defs, &mut ahead, fresh, out)
        };
        let list = hoist(check.list, &mut fresh, &mut instructions);
        let first = hoist(plan.first, &mut fresh, &mut instructions);
        let bound = hoist(plan.bound, &mut fresh, &mut instructions);
        let add = check.add.iter().map(|&t| hoist(t, &mut fresh, &mut instructions)).collect();
        let sub = check.sub.iter().map(|&t| hoist(t, &mut fresh, &mut instructions)).collect();
        let dst = fresh.temp(None, Some(Type::Bool));
        instructions.push(Instruction::RangeInBounds {
            dst,
            list,
            elem_ty: check.elem.clone(),
            first,
            bound,
            add,
            sub,
            write: check.write,
        });
        let then_block = guards.get(i + 1).copied().unwrap_or(fast_entry);
        guard_blocks.push(new_block(guards[i], instructions, Terminator::CondJump { cond: dst, then_block, else_block: slow_entry }));
    }
    // A value worked out ahead of one check is only there for later ones along the same path, which
    // the chain of checks gives.
    let header = blocks[&plan.header];
    guard_blocks.push(new_block(fast_entry, vec![], Terminator::Jump(header)));
    guard_blocks.push(new_block(slow_entry, vec![], Terminator::Jump(plan.header)));

    // The values of the loop used after it now come from either copy.
    let func = fresh.func;
    let body: HashSet<BlockId> = plan.body.iter().copied().collect();
    let exit_predecessors: Vec<BlockId> =
        func.blocks.iter().filter(|b| body.contains(&b.id) && successors(&b.terminator).contains(&plan.exit)).map(|b| b.id).collect();
    let mut used_after: Vec<Temp> = Vec::new();
    for b in func.blocks.iter_mut().filter(|b| !body.contains(&b.id)) {
        for instr in &b.instructions {
            let from_loop = |t: &Temp| names.contains_key(t);
            match instr {
                Instruction::Phi { incomings, .. } if b.id == plan.exit => {
                    used_after.extend(incomings.iter().filter(|(t, from)| !body.contains(from) && from_loop(t)).map(|i| i.0));
                }
                _ => used_after.extend(crate::liveness::instr_use_def(instr).0.into_iter().filter(from_loop)),
            }
        }
        used_after.extend(terminator_use(&mut b.terminator).into_iter().map(|t| *t).filter(|t| names.contains_key(t)));
    }
    used_after.sort_by_key(|t| t.0);
    used_after.dedup();

    let mut joins: HashMap<Temp, Temp> = HashMap::new();
    let mut fresh = Fresh { func, next_block: 0 };
    let mut join_phis = Vec::new();
    for &t in &used_after {
        let joined = fresh.temp(Some(t), None);
        let ty = fresh.func.temp_types.get(&t).cloned().unwrap_or(Type::Null);
        let incomings = exit_predecessors
            .iter()
            .flat_map(|&p| [(t, p), (names[&t], blocks[&p])])
            .collect();
        join_phis.push(Instruction::Phi { dst: joined, ty, incomings });
        joins.insert(t, joined);
    }
    let func = fresh.func;
    for b in func.blocks.iter_mut() {
        if body.contains(&b.id) {
            continue;
        }
        let at_exit = b.id == plan.exit;
        for instr in &mut b.instructions {
            match instr {
                Instruction::Phi { incomings, .. } if at_exit => {
                    let copied: Vec<(Temp, BlockId)> = incomings
                        .iter()
                        .filter(|(_, from)| body.contains(from))
                        .map(|&(t, from)| (names.get(&t).copied().unwrap_or(t), blocks[&from]))
                        .collect();
                    for (t, from) in incomings.iter_mut() {
                        if !body.contains(from) {
                            *t = joins.get(t).copied().unwrap_or(*t);
                        }
                    }
                    incomings.extend(copied);
                }
                _ => {
                    for (&old, &new) in &joins {
                        crate::rc_elide::substitute_temp_in_instr(instr, old, new);
                    }
                }
            }
        }
        for t in terminator_use(&mut b.terminator) {
            *t = joins.get(t).copied().unwrap_or(*t);
        }
    }
    if let Some(exit) = func.blocks.iter_mut().find(|b| b.id == plan.exit) {
        for phi in join_phis.into_iter().rev() {
            exit.instructions.insert(0, phi);
            if !exit.instr_spans.is_empty() {
                exit.instr_spans.insert(0, None);
            }
        }
    }

    // Enter through the checks.
    if let Some(entry) = func.blocks.iter_mut().find(|b| b.id == plan.entry) {
        retarget(&mut entry.terminator, |t| if t == plan.header { turns } else { t });
    }
    if let Some(b) = func.blocks.iter_mut().find(|b| b.id == plan.header) {
        for instr in &mut b.instructions {
            if let Instruction::Phi { incomings, .. } = instr {
                for (_, from) in incomings.iter_mut() {
                    if *from == plan.entry {
                        *from = slow_entry;
                    }
                }
            }
        }
    }
    let at = func.blocks.iter().position(|b| b.id == plan.header).unwrap_or(func.blocks.len());
    guard_blocks.extend(copies);
    func.blocks.splice(at..at, guard_blocks);
    header
}

/// `t` as it is before the loop: itself where it is defined outside, or else worked out again.
fn hoisted(t: Temp, defs: &HashMap<Temp, Instruction>, done: &mut HashMap<Temp, Temp>, fresh: &mut Fresh, out: &mut Vec<Instruction>) -> Temp {
    let Some(instr) = defs.get(&t) else { return t };
    if let Some(&new) = done.get(&t) {
        return new;
    }
    for u in crate::liveness::instr_use_def(instr).0 {
        hoisted(u, defs, done, fresh, out);
    }
    let new = fresh.temp(Some(t), None);
    done.insert(t, new);
    out.push(renamed(instr, done));
    new
}

#[cfg(test)]
mod tests {
    use super::*;

    // A key narrower than an index is not the counter: 200 as an `Int8` is -56, where a check of the
    // counter's range would pass.
    #[test]
    fn only_a_coercion_to_a_signed_index_type_keeps_the_counter() {
        let counter = Temp(0);
        for (to_ty, is_counter) in [
            (Type::Int8, false),
            (Type::UInt8, false),
            (Type::Int16, false),
            (Type::UInt16, false),
            (Type::UInt32, false),
            (Type::UInt64, false),
            (Type::Int32, true),
            (Type::Int64, true),
        ] {
            let coerce = Instruction::Coerce { dst: Temp(1), src: counter, from_ty: Type::Int32, to_ty: to_ty.clone() };
            let phi = Instruction::Phi { dst: counter, ty: Type::Int32, incomings: vec![] };
            let body = Body {
                defs: HashMap::from([(counter, &phi), (Temp(1), &coerce)]),
                set_cells: HashSet::new(),
                types: &HashMap::new(),
                every_turn: HashSet::new(),
            };
            assert_eq!(body.sum(Temp(1), counter, 0).is_some_and(|sum| sum.counter), is_counter, "{to_ty:?}");
        }
    }
}
