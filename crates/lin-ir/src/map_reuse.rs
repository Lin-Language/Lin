//! Reuse of a map lookup, run before ownership insertion.
//!
//! A forward dataflow pass over one function keeps, for a map and a key, the temp that holds what a
//! read of that entry yields. It is used three ways:
//!   1. A later read of the entry is a copy of that temp.
//!   2. Where some paths to a later read know the value and the others have just written the entry,
//!      the read moves onto the writing paths and the results meet in a phi.
//!   3. A write of the value the entry already holds (`m[k] = m[k] ?? []` on a present key) is
//!      skipped, unless the runtime says the map may not be written or checks what it stores
//!      (`lin_map_plain`), so that a fault or a conversion is still the write's.
//!
//! Only maps whose values are lists, maps and strings (with or without `Null`) take part: reading
//! such an entry hands back the stored object itself, where reading a record may copy it. A later
//! read is replaced only where it is typed as one of those alone.
//!
//! Two maps and keys are the same when their temps have the same value number. A fact dies at
//! anything that could change the map: a store into a map that may be the same one, a call that is
//! not proven to leave maps alone, or an instruction not listed in [`Pass::kill`]. Nothing is kept
//! into a block reached by a back edge.
//!
//! Gate: `LIN_NO_MAP_REUSE=1` disables the pass.

use crate::ir::*;
use crate::rc_elide::Writes;
use lin_check::types::Type;
use lin_parse::ast::BinOp;
use std::collections::{HashMap, HashSet};

/// The runtime test that storing an entry's own value into a map does nothing.
pub(crate) const MAP_PLAIN: &str = "lin_map_plain";

pub fn run(module: &mut LinModule, imported: &HashMap<String, bool>) {
    if std::env::var("LIN_NO_MAP_REUSE").is_ok() {
        return;
    }
    let candidates: Vec<usize> = (0..module.functions.len()).filter(|&i| is_candidate(&module.functions[i])).collect();
    if candidates.is_empty() {
        return;
    }
    let writes = Writes::build_with(module, imported, true);
    for i in candidates {
        Pass::new(&mut module.functions[i], &writes).run();
    }
}

/// At least two accesses of maps that take part, one of them a read.
fn is_candidate(func: &LinFunction) -> bool {
    let (mut reads, mut writes) = (0, 0);
    for instr in func.blocks.iter().flat_map(|b| b.instructions.iter()) {
        match instr {
            Instruction::Index { obj_ty, .. } if map_value(obj_ty).is_some_and(eligible) => reads += 1,
            Instruction::IndexSet { obj_ty, .. } if map_value(obj_ty).is_some_and(eligible) => writes += 1,
            _ => {}
        }
    }
    reads > 0 && reads + writes > 1
}

/// The value type of a map type, `Null` allowed beside the map.
fn map_value(ty: &Type) -> Option<&Type> {
    match ty {
        Type::Map { value, .. } => Some(value),
        Type::Union(members) => {
            let mut found = None;
            for member in members {
                match member {
                    Type::Null => {}
                    Type::Map { value, .. } if found.is_none() => found = Some(&**value),
                    _ => return None,
                }
            }
            found
        }
        _ => None,
    }
}

const NULL: u8 = 1;
const ARRAY: u8 = 2;
const MAP: u8 = 4;
const STRING: u8 = 8;
const NUMBER: u8 = 16;
const BOOL: u8 = 32;

/// The runtime kinds a value of `ty` may have, or `None` when they are not all listed here.
fn kinds(ty: &Type) -> Option<u8> {
    match ty {
        Type::Null => Some(NULL),
        Type::Array(_) => Some(ARRAY),
        Type::Map { .. } => Some(MAP),
        Type::Str | Type::StrLit(_) => Some(STRING),
        Type::Bool => Some(BOOL),
        Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::UInt8 | Type::UInt16 | Type::UInt32
        | Type::UInt64 | Type::Float32 | Type::Float64 | Type::IntLit(_) => Some(NUMBER),
        Type::Union(members) => members.iter().try_fold(0, |all, m| Some(all | kinds(m)?)),
        _ => None,
    }
}

fn eligible(value: &Type) -> bool {
    kinds(value).is_some_and(|k| k & (ARRAY | MAP | STRING) != 0 && k & (NUMBER | BOOL) == 0)
}

fn has_null(ty: &Type) -> bool {
    matches!(ty, Type::Null) || matches!(ty, Type::Union(m) if m.contains(&Type::Null))
}

fn without_null(ty: &Type) -> Vec<&Type> {
    match ty {
        Type::Union(members) => members.iter().filter(|m| **m != Type::Null).collect(),
        _ => vec![ty],
    }
}

/// Whether two types differ at most by `Null`, so a conversion between them keeps the value itself.
fn same_but_null(a: &Type, b: &Type) -> bool {
    let (a, b) = (without_null(a), without_null(b));
    a.len() == b.len() && a.iter().all(|m| b.contains(m))
}

/// Whether a value of `ty` is a bare pointer. A union (with `Null` included) may be held in a box,
/// and keeping one for a later use would allocate where the read it replaces did not.
fn is_pointer(ty: &Type) -> bool {
    matches!(ty, Type::Array(_) | Type::Map { .. } | Type::Str | Type::StrLit(_))
}

/// A structural value number.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Expr {
    Int(i64),
    Str(String),
    Null,
    Capture(u32, u32),
    Binary(std::mem::Discriminant<BinOp>, u32, u32),
}

/// A memory read whose result stands until something writes where it was read from.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Load {
    Global(usize),
    Cell(u32),
    Field(u32, String),
}

/// What is known of one entry.
#[derive(Clone)]
enum Fact {
    /// A read yields this temp.
    Val(Temp),
    /// The entry was written here and not read since: a read must be made.
    Written { object: Temp, key: Temp, obj_ty: Type, key_ty: Type },
    /// What each predecessor of `block` knows.
    Join { block: usize, incoming: Vec<(usize, usize)> },
}

#[derive(Clone)]
struct Entry {
    fact: usize,
    value: Type,
}

#[derive(Clone, Default)]
struct State {
    entries: HashMap<(u32, u32), Entry>,
    loads: HashMap<Load, u32>,
    /// Read results known not to be `Null`.
    nonnull: HashSet<Temp>,
}

/// An incoming value of a phi: the temp it is a copy of, its predecessor, and whether it is known
/// not to be `Null` there.
struct Incoming {
    origin: Temp,
    pred: usize,
    nonnull: bool,
}

struct Pass<'a> {
    func: &'a mut LinFunction,
    writes: &'a Writes,
    preds: Vec<Vec<usize>>,
    out: Vec<Option<State>>,
    facts: Vec<Fact>,
    exprs: HashMap<Expr, u32>,
    next_number: u32,
    numbers: HashMap<Temp, u32>,
    /// A temp that is a copy of another, to the one it copies.
    origins: HashMap<Temp, Temp>,
    phis: HashMap<Temp, (usize, Vec<Incoming>)>,
    /// `x == null` / `x != null` tests: the tested temp and whether true means not null.
    null_tests: HashMap<Temp, (Temp, bool)>,
    consts_null: HashSet<Temp>,
    /// Edges on which a temp is not null because of the branches this pass made.
    edge_nonnull: HashMap<(usize, usize), Temp>,
    changed: bool,
    /// The blocks holding a write a split made conditional.
    split_writes: HashSet<usize>,
}

impl<'a> Pass<'a> {
    fn new(func: &'a mut LinFunction, writes: &'a Writes) -> Self {
        let n = func.blocks.len();
        let mut preds = vec![Vec::new(); n];
        for (b, block) in func.blocks.iter().enumerate() {
            for s in successors(&block.terminator) {
                preds[s].push(b);
            }
        }
        Pass {
            func,
            writes,
            preds,
            out: (0..n).map(|_| None).collect(),
            facts: Vec::new(),
            exprs: HashMap::new(),
            next_number: 0,
            numbers: HashMap::new(),
            origins: HashMap::new(),
            phis: HashMap::new(),
            null_tests: HashMap::new(),
            consts_null: HashSet::new(),
            edge_nonnull: HashMap::new(),
            changed: false,
            split_writes: HashSet::new(),
        }
    }

    fn run(mut self) {
        // A split puts the three new blocks next in line.
        let mut order = self.reverse_post_order();
        let mut at = 0;
        while at < order.len() {
            let block = order[at];
            let added = self.block(block);
            order.splice(at + 1..at + 1, added);
            at += 1;
        }
        self.renumber();
    }

    fn reverse_post_order(&self) -> Vec<usize> {
        let n = self.func.blocks.len();
        let mut seen = vec![false; n];
        let mut order = Vec::with_capacity(n);
        let mut stack: Vec<(usize, usize)> = vec![(0, 0)];
        seen[0] = true;
        while let Some(top) = stack.last_mut() {
            let (b, i) = *top;
            let succs = successors(&self.func.blocks[b].terminator);
            if i < succs.len() {
                top.1 += 1;
                let s = succs[succs.len() - 1 - i];
                if !seen[s] {
                    seen[s] = true;
                    stack.push((s, 0));
                }
            } else {
                order.push(b);
                stack.pop();
            }
        }
        order.reverse();
        order.extend((0..n).filter(|&b| !seen[b]));
        order
    }

    /// Put the blocks in reverse post-order, so that a block comes before those it dominates:
    /// codegen takes them in vector order, and a temp may now be used in a block made before the
    /// one that defines it. A block's id is its index.
    fn renumber(&mut self) {
        if !self.changed {
            return;
        }
        let layout = self.reverse_post_order();
        let mut id = vec![0u32; layout.len()];
        for (new, &old) in layout.iter().enumerate() {
            id[old] = new as u32;
        }
        let map = |b: &mut BlockId| *b = BlockId(id[b.0 as usize]);
        let mut blocks: Vec<Option<BasicBlock>> = std::mem::take(&mut self.func.blocks).into_iter().map(Some).collect();
        self.func.blocks = layout
            .iter()
            .map(|&old| {
                let mut block = blocks[old].take().expect("each block once");
                map(&mut block.id);
                match &mut block.terminator {
                    Terminator::Jump(t) => map(t),
                    Terminator::CondJump { then_block, else_block, .. } => {
                        map(then_block);
                        map(else_block);
                    }
                    Terminator::Switch { cases, default, .. } => {
                        cases.iter_mut().for_each(|(_, t)| map(t));
                        map(default);
                    }
                    _ => {}
                }
                for instr in &mut block.instructions {
                    if let Instruction::Phi { incomings, .. } = instr {
                        incomings.iter_mut().for_each(|(_, p)| map(p));
                    }
                }
                block
            })
            .collect();
    }

    fn fresh_temp(&mut self, ty: Type) -> Temp {
        let temp = Temp(self.func.temp_count);
        self.func.temp_count += 1;
        self.func.temp_types.insert(temp, ty);
        temp
    }

    fn fresh_number(&mut self) -> u32 {
        self.next_number += 1;
        self.next_number
    }

    fn number(&mut self, temp: Temp) -> u32 {
        if let Some(&n) = self.numbers.get(&temp) {
            return n;
        }
        let n = self.fresh_number();
        self.numbers.insert(temp, n);
        n
    }

    fn expr(&mut self, temp: Temp, expr: Expr) {
        let n = match self.exprs.get(&expr) {
            Some(&n) => n,
            None => {
                let n = self.fresh_number();
                self.exprs.insert(expr, n);
                n
            }
        };
        self.numbers.insert(temp, n);
    }

    fn load(&mut self, state: &mut State, temp: Temp, load: Load) {
        let n = match state.loads.get(&load) {
            Some(&n) => n,
            None => {
                let n = self.number(temp);
                state.loads.insert(load, n);
                n
            }
        };
        self.numbers.insert(temp, n);
    }

    fn origin(&self, temp: Temp) -> Temp {
        self.origins.get(&temp).copied().unwrap_or(temp)
    }

    fn copy_of(&mut self, dst: Temp, src: Temp) {
        let origin = self.origin(src);
        self.origins.insert(dst, origin);
        let n = self.number(src);
        self.numbers.insert(dst, n);
    }

    fn edge_state(&self, from: usize, to: usize) -> Option<State> {
        let mut state = self.out[from].clone()?;
        if let Terminator::CondJump { cond, then_block, else_block } = self.func.blocks[from].terminator {
            if then_block != else_block {
                if let Some(&(tested, when_true)) = self.null_tests.get(&cond) {
                    if (then_block.0 as usize == to) == when_true {
                        state.nonnull.insert(tested);
                    }
                }
            }
        }
        if let Some(&temp) = self.edge_nonnull.get(&(from, to)) {
            state.nonnull.insert(temp);
        }
        Some(state)
    }

    /// What holds at the start of `block`: nothing when a predecessor has not been walked.
    fn entry_state(&mut self, block: usize) -> State {
        let preds = self.preds[block].clone();
        let mut states = Vec::with_capacity(preds.len());
        for &p in &preds {
            match self.edge_state(p, block) {
                Some(s) => states.push(s),
                None => return State::default(),
            }
        }
        let Some(mut state) = states.first().cloned() else { return State::default() };
        for other in &states[1..] {
            state.loads.retain(|k, v| other.loads.get(k) == Some(v));
            state.nonnull.retain(|t| other.nonnull.contains(t));
            state.entries.retain(|k, _| other.entries.contains_key(k));
        }
        let joined: Vec<(u32, u32)> = state
            .entries
            .iter()
            .filter(|(k, e)| states[1..].iter().any(|s| s.entries[k].fact != e.fact))
            .map(|(k, _)| *k)
            .collect();
        for key in joined {
            let incoming = preds.iter().zip(&states).map(|(&p, s)| (p, s.entries[&key].fact)).collect();
            self.facts.push(Fact::Join { block, incoming });
            let fact = self.facts.len() - 1;
            state.entries.get_mut(&key).expect("kept").fact = fact;
        }
        state
    }

    /// Walk one block, returning the blocks a split of it made.
    fn block(&mut self, block: usize) -> Vec<usize> {
        let mut state = self.entry_state(block);
        let mut i = 0;
        while i < self.func.blocks[block].instructions.len() {
            let instr = self.func.blocks[block].instructions[i].clone();
            match &instr {
                Instruction::Index { dst, object, key, obj_ty, key_ty, result_ty, .. }
                    if map_value(obj_ty).is_some_and(eligible) =>
                {
                    let value = map_value(obj_ty).expect("guarded").clone();
                    let at = (self.number(*object), self.number(*key));
                    let known = state.entries.get(&at).map(|e| e.fact);
                    let span = self.func.blocks[block].instr_spans.get(i).copied().flatten();
                    let found = known.filter(|&f| is_pointer(result_ty) && self.available(f, result_ty, &state.nonnull));
                    if let Some(fact) = found {
                        self.changed = true;
                        let (source, source_ty, added) = self.materialise(fact, result_ty, block, span);
                        i += added;
                        self.func.blocks[block].instructions[i] = if source_ty == *result_ty {
                            Instruction::Copy { dst: *dst, src: source }
                        } else {
                            Instruction::Coerce { dst: *dst, src: source, from_ty: source_ty, to_ty: result_ty.clone() }
                        };
                        self.copy_of(*dst, source);
                        state.entries.get_mut(&at).expect("known").fact = fact;
                    } else {
                        self.facts.push(Fact::Val(*dst));
                        let entry = Entry { fact: self.facts.len() - 1, value };
                        state.entries.insert(at, entry);
                    }
                }
                Instruction::IndexSet { object, key, value, obj_ty, key_ty, val_ty, .. }
                    if map_value(obj_ty).is_some_and(eligible) =>
                {
                    let stored = map_value(obj_ty).expect("guarded").clone();
                    let at = (self.number(*object), self.number(*key));
                    if matches!(obj_ty, Type::Map { .. })
                        && same_but_null(val_ty, &stored)
                        && !self.split_writes.contains(&block)
                    {
                        if let Some((held, flags)) = self.already_stored(&state, at, *value) {
                            return self.split(block, i, state, held, flags);
                        }
                    }
                    self.kill_maps(&mut state, &stored);
                    self.facts.push(Fact::Written {
                        object: *object,
                        key: *key,
                        obj_ty: obj_ty.clone(),
                        key_ty: key_ty.clone(),
                    });
                    let entry = Entry { fact: self.facts.len() - 1, value: stored };
                    state.entries.insert(at, entry);
                }
                _ => {
                    self.record(&mut state, block, &instr);
                    self.kill(&mut state, &instr);
                }
            }
            i += 1;
        }
        self.out[block] = Some(state);
        Vec::new()
    }

    /// Note what a plain instruction computes.
    fn record(&mut self, state: &mut State, block: usize, instr: &Instruction) {
        match instr {
            Instruction::Const { dst, val } => match val {
                Const::Int(v, _) => self.expr(*dst, Expr::Int(*v)),
                Const::Str(s) => self.expr(*dst, Expr::Str(s.clone())),
                Const::Null => {
                    self.consts_null.insert(*dst);
                    self.expr(*dst, Expr::Null);
                }
                _ => {}
            },
            Instruction::Copy { dst, src } => self.copy_of(*dst, *src),
            Instruction::Coerce { dst, src, from_ty, to_ty } if same_but_null(from_ty, to_ty) => {
                self.copy_of(*dst, *src)
            }
            Instruction::Binary { dst, op, lhs, rhs, operand_ty, .. } => {
                if matches!(op, BinOp::Eq | BinOp::NotEq) {
                    let not = matches!(op, BinOp::NotEq);
                    if self.consts_null.contains(rhs) {
                        self.null_tests.insert(*dst, (self.origin(*lhs), not));
                    } else if self.consts_null.contains(lhs) {
                        self.null_tests.insert(*dst, (self.origin(*rhs), not));
                    }
                }
                if kinds(operand_ty) == Some(NUMBER) {
                    let (l, r) = (self.number(*lhs), self.number(*rhs));
                    self.expr(*dst, Expr::Binary(std::mem::discriminant(op), l, r));
                }
            }
            Instruction::EnvCapture { dst, env, index, .. } => {
                let env = self.number(*env);
                self.expr(*dst, Expr::Capture(env, *index));
            }
            Instruction::GlobalValGet { dst, slot, .. } => self.load(state, *dst, Load::Global(*slot)),
            Instruction::CellGet { dst, cell, .. } => {
                let cell = self.number(*cell);
                self.load(state, *dst, Load::Cell(cell));
            }
            // A field of a record. A map's entry read by name is not a load: stores into maps do not end it.
            Instruction::FieldGet { dst, object, field, obj_ty: Type::Object { .. }, .. } => {
                let object = self.number(*object);
                self.load(state, *dst, Load::Field(object, field.clone()));
            }
            Instruction::Phi { dst, incomings, .. } => {
                let incoming = incomings
                    .iter()
                    .map(|&(t, p)| {
                        let pred = p.0 as usize;
                        let origin = self.origin(t);
                        let nonnull = self.edge_state(pred, block).is_some_and(|s| s.nonnull.contains(&origin));
                        Incoming { origin, pred, nonnull }
                    })
                    .collect();
                self.phis.insert(*dst, (block, incoming));
            }
            _ => {}
        }
    }

    /// Forget every entry of a map that may be one whose values are `stored`.
    fn kill_maps(&self, state: &mut State, stored: &Type) {
        let stored_kinds = kinds(stored).map(|k| k & !NULL);
        state.entries.retain(|_, e| match (stored_kinds, kinds(&e.value)) {
            (Some(a), Some(b)) => a & b == 0,
            _ => false,
        });
    }

    /// Forget what a store into `container` may change.
    fn kill_store(&self, state: &mut State, container: Option<&Type>) {
        match container {
            Some(Type::Array(_) | Type::FixedArray(_)) => {}
            Some(ty @ (Type::Map { .. } | Type::Union(_))) if map_value(ty).is_some() => {
                match ty {
                    Type::Map { value, .. } => self.kill_maps(state, value),
                    _ => state.entries.clear(),
                }
            }
            Some(Type::Object { .. }) => state.loads.retain(|k, _| !matches!(k, Load::Field(..))),
            _ => {
                state.entries.clear();
                state.loads.clear();
            }
        }
    }

    /// Forget what `instr` may change. An instruction not listed changes everything.
    fn kill(&self, state: &mut State, instr: &Instruction) {
        use Instruction::*;
        match instr {
            Const { .. } | Copy { .. } | Phi { .. } | Unary { .. } | Binary { .. } | Coerce { .. } | IsType { .. }
            | Box { .. } | Unbox { .. } | Bind { .. } | EnvCapture { .. } | GlobalValGet { .. }
            | CellGet { .. } | MakeCell { .. } | MakeArray { .. } | MakeObject { .. } | MakeClosure { .. }
            | MakeNamedClosure { .. } | Index { .. } | FieldGet { .. } | SealedArrayFieldGet { .. }
            | BoxedArrayFieldGet { .. } | CopyOut { .. } | CloneBox { .. } | Retain { .. } | DebugDeclare { .. }
            | SumTagEq { .. } | ArrayLenCheck { .. } | HasPattern { .. } => {}
            IndexSet { obj_ty, .. } => self.kill_store(state, Some(obj_ty)),
            FieldSet { field, .. } => state.loads.retain(|k, _| !matches!(k, Load::Field(_, f) if f == field)),
            GlobalValSet { slot, .. } => {
                state.loads.remove(&Load::Global(*slot));
            }
            CellSet { .. } => state.loads.retain(|k, _| !matches!(k, Load::Cell(_))),
            Call { .. } | CallIntrinsic { .. } => {
                if matches!(instr, Call { .. }) && self.writes.call_leaves_heap(&self.func.temp_types, instr) {
                    return;
                }
                if let CallIntrinsic { args, .. } = instr {
                    if !crate::rc_insert::clobbers(&self.func.temp_types, instr) {
                        return;
                    }
                    let runs_code = |a: &Temp| self.func.temp_types.get(a).is_some_and(crate::rc_insert::can_hold_code);
                    if args.iter().any(runs_code) {
                        return self.kill_store(state, None);
                    }
                }
                let containers = self.writes.stored_containers(instr);
                if containers.is_empty() {
                    self.kill_store(state, None);
                }
                for c in containers {
                    self.kill_store(state, self.func.temp_types.get(&c));
                }
            }
            _ => self.kill_store(state, None),
        }
    }

    /// Whether a read typed `result` can be had from `fact` without reading again on every path.
    fn available(&self, fact: usize, result: &Type, nonnull: &HashSet<Temp>) -> bool {
        match &self.facts[fact] {
            Fact::Val(t) => self.converts(*t, result, nonnull),
            Fact::Written { .. } => false,
            Fact::Join { block, incoming } => {
                let mut known = false;
                incoming.iter().all(|&(pred, f)| match &self.facts[f] {
                    Fact::Written { .. } => matches!(self.func.blocks[pred].terminator, Terminator::Jump(_)),
                    _ => {
                        known = true;
                        self.edge_state(pred, *block).is_some_and(|s| self.available(f, result, &s.nonnull))
                    }
                }) && known
            }
        }
    }

    /// Whether the value of `temp` is one typed `result`.
    fn converts(&self, temp: Temp, result: &Type, nonnull: &HashSet<Temp>) -> bool {
        self.func.temp_types.get(&temp).is_some_and(|ty| {
            ty == result
                || (same_but_null(ty, result) && (has_null(result) || !has_null(ty) || nonnull.contains(&self.origin(temp))))
        })
    }

    /// A temp holding the entry `fact` describes, its type, and how many instructions were put at
    /// the start of block `current`. Only for a fact [`Pass::available`] accepted.
    fn materialise(
        &mut self,
        fact: usize,
        result: &Type,
        current: usize,
        span: Option<lin_common::Span>,
    ) -> (Temp, Type, usize) {
        match self.facts[fact].clone() {
            Fact::Val(t) => (t, self.func.temp_types[&t].clone(), 0),
            Fact::Written { .. } => unreachable!("a write is read on the edge it arrives by"),
            Fact::Join { block, incoming } => {
                let mut added = 0;
                let mut incomings = Vec::with_capacity(incoming.len());
                for (pred, f) in incoming {
                    let value = match self.facts[f].clone() {
                        Fact::Written { object, key, obj_ty, key_ty } => {
                            let dst = self.fresh_temp(result.clone());
                            let read = Instruction::Index {
                                dst,
                                object,
                                key,
                                obj_ty,
                                key_ty,
                                result_ty: result.clone(),
                                nonneg: false,
                                proven_inbounds: false,
                            };
                            self.append(pred, read, span);
                            dst
                        }
                        _ => {
                            let (t, ty, n) = self.materialise(f, result, current, span);
                            added += n;
                            if ty == *result {
                                t
                            } else {
                                let dst = self.fresh_temp(result.clone());
                                let coerce = Instruction::Coerce { dst, src: t, from_ty: ty, to_ty: result.clone() };
                                self.append(pred, coerce, span);
                                self.copy_of(dst, t);
                                dst
                            }
                        }
                    };
                    incomings.push((value, BlockId(pred as u32)));
                }
                let dst = self.fresh_temp(result.clone());
                let phi = Instruction::Phi { dst, ty: result.clone(), incomings };
                self.func.blocks[block].insert_instruction(0, phi, None);
                self.facts[fact] = Fact::Val(dst);
                (dst, result.clone(), added + usize::from(block == current))
            }
        }
    }

    fn append(&mut self, block: usize, instr: Instruction, span: Option<lin_common::Span>) {
        let at = self.func.blocks[block].instructions.len();
        self.func.blocks[block].insert_instruction(at, instr, span);
    }

    /// Where the value being written is, on some paths, the one the entry holds: the temp the entry
    /// was read into, and those paths (`None`: every path).
    fn already_stored(
        &self,
        state: &State,
        at: (u32, u32),
        value: Temp,
    ) -> Option<(Temp, Option<(usize, Vec<(usize, bool)>)>)> {
        let Fact::Val(held) = self.facts[state.entries.get(&at)?.fact] else { return None };
        let read = self.origin(held);
        let value = self.origin(value);
        if value == read {
            return state.nonnull.contains(&read).then_some((held, None));
        }
        let (block, incoming) = self.phis.get(&value)?;
        let flags: Vec<(usize, bool)> = incoming.iter().map(|i| (i.pred, i.origin == read && i.nonnull)).collect();
        flags.iter().any(|f| f.1).then(|| {
            let all = flags.iter().all(|f| f.1);
            (held, (!all).then_some((*block, flags)))
        })
    }

    /// Make the write at `block[at]` conditional:
    /// `block: br found ? check : write`, `check: br lin_map_plain(m) ? rest : write`,
    /// `write: m[k] = v; br rest`.
    fn split(
        &mut self,
        block: usize,
        at: usize,
        state: State,
        held: Temp,
        flags: Option<(usize, Vec<(usize, bool)>)>,
    ) -> Vec<usize> {
        let n = self.func.blocks.len();
        let (check, write, rest) = (n, n + 1, n + 2);
        let found = match flags {
            None => None,
            Some((phi_block, flags)) => {
                let incomings = flags
                    .into_iter()
                    .map(|(pred, same)| {
                        let t = self.fresh_temp(Type::Bool);
                        self.append(pred, Instruction::Const { dst: t, val: Const::Bool(same) }, None);
                        (t, BlockId(pred as u32))
                    })
                    .collect();
                let dst = self.fresh_temp(Type::Bool);
                let phi = Instruction::Phi { dst, ty: Type::Bool, incomings };
                self.func.blocks[phi_block].insert_instruction(0, phi, None);
                Some((dst, phi_block))
            }
        };
        let at = at + usize::from(found.is_some_and(|(_, b)| b == block));

        let source = &mut self.func.blocks[block];
        source.instr_spans.resize(source.instructions.len(), None);
        let after = source.instructions.split_off(at + 1);
        let after_spans = source.instr_spans.split_off(at + 1);
        let set = source.instructions.pop().expect("the write");
        let span = source.instr_spans.pop().flatten();
        let Instruction::IndexSet { object, .. } = set else { unreachable!("split at a write") };
        let terminator = source.terminator.clone();
        let plain = self.fresh_temp(Type::Bool);
        let probe = Instruction::Call {
            dst: plain,
            callee: CallTarget::Named(MAP_PLAIN.to_string()),
            args: vec![object],
            ret_ty: Type::Bool,
        };
        let jump = |b: usize| BlockId(b as u32);
        self.func.blocks[block].terminator = match found {
            Some((cond, _)) => Terminator::CondJump { cond, then_block: jump(check), else_block: jump(write) },
            None => Terminator::Jump(jump(check)),
        };
        let new_block = |id: usize, label: &str, instructions, instr_spans, terminator| BasicBlock {
            id: BlockId(id as u32),
            label: Some(label.to_string()),
            instructions,
            terminator,
            span: None,
            instr_spans,
        };
        self.func.blocks.push(new_block(
            check,
            "map_same_value",
            vec![probe],
            vec![span],
            Terminator::CondJump { cond: plain, then_block: jump(rest), else_block: jump(write) },
        ));
        self.func.blocks.push(new_block(write, "map_write", vec![set], vec![span], Terminator::Jump(jump(rest))));
        self.func.blocks.push(new_block(rest, "map_rest", after, after_spans, terminator.clone()));

        for succ in successors(&terminator) {
            for p in &mut self.preds[succ] {
                if *p == block {
                    *p = rest;
                }
            }
            for instr in &mut self.func.blocks[succ].instructions {
                if let Instruction::Phi { incomings, .. } = instr {
                    for (_, p) in incomings.iter_mut() {
                        if p.0 as usize == block {
                            *p = jump(rest);
                        }
                    }
                }
            }
        }
        for incoming in self.phis.values_mut() {
            for i in &mut incoming.1 {
                if i.pred == block {
                    i.pred = rest;
                }
            }
        }
        self.preds.push(vec![block]);
        self.preds.push(if found.is_some() { vec![block, check] } else { vec![check] });
        self.preds.push(vec![check, write]);
        self.out.extend([None, None, None]);
        self.changed = true;
        self.split_writes.insert(write);
        self.edge_nonnull.insert((check, rest), self.origin(held));
        self.out[block] = Some(state);
        vec![check, write, rest]
    }
}

fn successors(terminator: &Terminator) -> Vec<usize> {
    match terminator {
        Terminator::Jump(b) => vec![b.0 as usize],
        Terminator::CondJump { then_block, else_block, .. } => vec![then_block.0 as usize, else_block.0 as usize],
        Terminator::Switch { cases, default, .. } => {
            let mut all: Vec<usize> = cases.iter().map(|(_, b)| b.0 as usize).collect();
            all.push(default.0 as usize);
            all
        }
        _ => Vec::new(),
    }
}
