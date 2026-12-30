//! The references to sum nodes (`*SumNode`, nullable or not) a frame still holds when an instruction unwinds (#1016).
//!
//! The exact model (`rc_exact`) gives a sum node no count, and gives none to a value converted out of one (the box
//! or map a node is materialised into), so its unwind sets never name either. This pass counts them on the final IR
//! instead, from the ownership insertion pass's own tables (`rc_insert::defs_of` / `uses_of`), which are what placed
//! every `Retain` / `Release` of them: an owned definition and a `Retain` add a reference, a `Release` and a
//! consuming use take one, a phi takes one from each incoming edge and holds one.
//!
//! A cleanup that releases a reference the frame does not hold is a double free, so a class is only named when its
//! counts are consistent everywhere: never negative, equal on every path into a block, zero at every exit, and every
//! definition and use of it is in the tables. Any other class is left out (it leaks on unwind, as all of them did).
//! Every temp of a class this pass covers is this pass's alone: [`crate::rc_exact::unwind_cleanup_sets`] drops
//! what the exact model says about it (the model counts a nullable sum it sees made, and no other).

use std::collections::{HashMap, HashSet, VecDeque};

use crate::ir::*;
use crate::liveness::{instr_use_def, Liveness};
use crate::rc_exact::UnwindRelease;
use crate::rc_insert::{Def, Use};

fn sum_class(ty: &lin_check::types::Type) -> bool {
    return matches!(lin_check::classify::classify(ty), lin_check::classify::TypeClass::Sum | lin_check::classify::TypeClass::NullableSum);
}

/// A temp that is a `*SumNode` (or a nullable one), by its representation.
fn is_node(func: &LinFunction, t: Temp) -> bool {
    return !func.is_copy_temp(t)
        && matches!(func.repr_of(t), crate::repr::Repr::Packed(crate::repr::Layout::SumNode { .. } | crate::repr::Layout::NullableSumNode { .. }))
        && func.temp_types.get(&t).is_some_and(sum_class);
}

/// A boxed union the exact model would count if it knew where it came from.
fn is_box(func: &LinFunction, t: Temp) -> bool {
    return !is_node(func, t) && func.temp_types.get(&t).is_some_and(|ty| !crate::rc_exact::counted_rc_ty(ty)) && crate::rc_exact::is_tracked_temp(func, t);
}

/// The definition of a box this pass counts: a node converted into a boxed union, which the exact model leaves
/// uncounted (`rc_exact::conv_result`).
fn boxes_a_node(func: &LinFunction, instr: &Instruction) -> Option<Temp> {
    return match instr {
        Instruction::Coerce { dst, src, from_ty, .. } if sum_class(from_ty) && is_node(func, *src) && is_box(func, *dst) => Some(*dst),
        _ => None,
    };
}

/// Two temps that are one value to the insertion pass or to the exact model (the coarser of the two relations, so a
/// class here is never part of a larger class of either).
fn same_value(func: &LinFunction, instr: &Instruction) -> Option<(Temp, Temp)> {
    if let Some(pair) = crate::rc_exact::alias_pair(func, instr) {
        return Some(pair);
    }
    return match instr {
        Instruction::Coerce { dst, src, from_ty, to_ty }
            if crate::rc_insert::is_alias_coerce(func, *src, from_ty, to_ty)
                || (crate::lower::plan(from_ty, to_ty).is_none() && is_box(func, *dst) && is_box(func, *src)) =>
        {
            Some((*dst, *src))
        }
        _ => None,
    };
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Node,
    Box,
}

struct Uf {
    parent: HashMap<Temp, Temp>,
}

impl Uf {
    fn find(&mut self, t: Temp) -> Temp {
        let p = *self.parent.get(&t).unwrap_or(&t);
        if p == t {
            return t;
        }
        let r = self.find(p);
        self.parent.insert(t, r);
        r
    }
    fn union(&mut self, a: Temp, b: Temp) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            self.parent.insert(rb, ra);
        }
    }
}

fn successors(term: &Terminator) -> Vec<BlockId> {
    let v = match term {
        Terminator::Jump(b) => vec![*b],
        Terminator::CondJump { then_block, else_block, .. } => vec![*then_block, *else_block],
        Terminator::Switch { cases, default, .. } => {
            let mut v: Vec<BlockId> = cases.iter().map(|(_, b)| *b).collect();
            v.push(*default);
            v
        }
        Terminator::Return(_) | Terminator::TailCall { .. } | Terminator::Unreachable => vec![],
    };
    let mut seen = HashSet::new();
    v.into_iter().filter(|b| seen.insert(*b)).collect()
}

struct Model<'a> {
    func: &'a LinFunction,
    cx: crate::rc_insert::Cx<'a>,
    cls_of: HashMap<Temp, usize>,
    kind: Vec<Kind>,
    /// Classes whose count cannot be trusted.
    bad: std::cell::RefCell<Vec<bool>>,
}

type State = Vec<i32>;

impl Model<'_> {
    fn cls(&self, t: Temp) -> Option<usize> {
        self.cls_of.get(&t).copied()
    }

    fn poison(&self, c: usize) {
        self.bad.borrow_mut()[c] = true;
    }

    fn take(&self, st: &mut State, t: Temp) {
        if let Some(c) = self.cls(t) {
            st[c] -= 1;
            if st[c] < 0 {
                st[c] = 0;
                self.poison(c);
            }
        }
    }

    fn define(&self, st: &mut State, t: Temp, held: i32) {
        if let Some(c) = self.cls(t) {
            if st[c] != 0 {
                self.poison(c);
            }
            st[c] = held;
        }
    }

    fn step(&self, st: &mut State, instr: &Instruction) {
        let func = self.func;
        match instr {
            Instruction::Phi { .. } | Instruction::Copy { .. } | Instruction::Bind { .. } | Instruction::DebugDeclare { .. } => return,
            Instruction::Retain { val, .. } => {
                if let Some(c) = self.cls(*val) {
                    // a retain of a box takes a second payload reference, not a second box
                    if self.kind[c] == Kind::Box {
                        self.poison(c);
                    }
                    st[c] += 1;
                }
                return;
            }
            Instruction::Release { val, .. } => {
                self.take(st, *val);
                return;
            }
            Instruction::FreeBoxShell { .. }
            | Instruction::FreeBoxShellIfDistinct { .. }
            | Instruction::ReleaseIfDistinct { .. }
            | Instruction::ReleaseRawIfDistinct { .. }
            | Instruction::CloneBox { .. } => {
                let (uses, defs) = instr_use_def(instr);
                for t in uses.into_iter().chain(defs) {
                    if let Some(c) = self.cls(t) {
                        self.poison(c);
                    }
                }
                return;
            }
            _ => {}
        }
        for (t, u) in crate::rc_insert::uses_of(func, instr, &self.cx) {
            match u {
                Use::Borrow => {}
                Use::Consume => self.take(st, t),
                Use::ConsumeP | Use::Unknown(_) => {
                    if let Some(c) = self.cls(t) {
                        self.poison(c);
                    }
                }
            }
        }
        let table = crate::rc_insert::defs_of(func, instr, &self.cx);
        for d in instr_use_def(instr).1 {
            if self.cls(d).is_none() {
                continue;
            }
            let c = self.cls(d).unwrap();
            if self.kind[c] == Kind::Box && boxes_a_node(func, instr) != Some(d) && !matches!(table.iter().find(|(t, _)| *t == d), Some((_, Def::Alias))) {
                self.poison(c);
                continue;
            }
            match table.iter().find(|(t, _)| *t == d).map(|(_, k)| *k) {
                Some(Def::Owned) => self.define(st, d, 1),
                Some(Def::View(_) | Def::Stable | Def::RetainAtDef | Def::Root | Def::Immortal) => self.define(st, d, 0),
                Some(Def::Alias) => {}
                Some(Def::Phi | Def::AliasBox | Def::Unknown(_)) | None => self.poison(c),
            }
        }
    }

    /// The state after `block`'s terminator hands its operands on, with every class it must have let go of checked.
    fn exit(&self, st: &mut State, block: &BasicBlock) {
        let func = self.func;
        match &block.terminator {
            Terminator::Return(Some(t)) if !crate::rc_insert::returns_borrowed(func) => self.take(st, *t),
            Terminator::TailCall { args, .. } => {
                for (i, a) in args.iter().enumerate() {
                    let pass_through = self.cls(*a).is_some() && func.user_params().get(i).and_then(|(p, _)| self.cls(*p)) == self.cls(*a);
                    if !pass_through {
                        self.take(st, *a);
                    }
                }
            }
            _ => {}
        }
        if matches!(block.terminator, Terminator::Return(_) | Terminator::TailCall { .. }) {
            for (c, n) in st.iter().enumerate() {
                if *n != 0 {
                    self.poison(c);
                }
            }
        }
    }

    /// The state on the edge `pred -> succ`: each phi of `succ` takes a reference from its incoming and holds one.
    fn edge(&self, st: &State, pred: BlockId, succ: BlockId) -> State {
        let mut out = st.clone();
        let Some(sb) = self.func.block(succ) else { return out };
        let phis: Vec<(Temp, Temp)> = sb
            .instructions
            .iter()
            .take_while(|i| matches!(i, Instruction::Phi { .. }))
            .filter_map(|i| match i {
                Instruction::Phi { dst, incomings, .. } => incomings.iter().find(|(_, p)| *p == pred).map(|(t, _)| (*dst, *t)),
                _ => None,
            })
            .collect();
        for (dst, t) in &phis {
            match (self.cls(*dst), self.cls(*t)) {
                (Some(d), _) if self.kind[d] == Kind::Node => self.take(&mut out, *t),
                (Some(d), tc) => {
                    self.poison(d);
                    if let Some(c) = tc {
                        self.poison(c);
                    }
                }
                (None, Some(c)) => self.poison(c),
                (None, None) => {}
            }
        }
        for (dst, _) in &phis {
            self.define(&mut out, *dst, 1);
        }
        out
    }
}

/// What [`unwind_sets`] found for one function.
#[derive(Default)]
pub(crate) struct Sets {
    /// By block and instruction index, as [`crate::rc_exact::unwind_cleanup_sets`] reports the exact model's.
    pub releases: HashMap<(BlockId, usize), Vec<UnwindRelease>>,
    /// Every temp of a class this pass covers: the exact model's word on them is dropped. (A class it does not
    /// cover keeps whatever the exact model releases for it, as before this pass existed.)
    pub owned: HashSet<Temp>,
}

/// For every instruction of `func` that may fault, the references to sum nodes (and to boxes made from them) the
/// function holds there.
pub(crate) fn unwind_sets(func: &LinFunction, writes: &crate::rc_elide::Writes) -> Sets {
    let mut sets = Sets::default();
    let all = || func.blocks.iter().flat_map(|b| b.instructions.iter());
    if func.blocks.is_empty() || !func.temp_types.keys().any(|t| is_node(func, *t)) {
        return sets;
    }
    let env = crate::rc_insert::Env::default();
    let cx = crate::rc_insert::build_cx(func, &env, writes);

    let mut uf = Uf { parent: HashMap::new() };
    for i in all() {
        if let Some((a, b)) = same_value(func, i) {
            uf.union(a, b);
        }
    }
    let mut named: HashSet<Temp> = func.params.iter().map(|(t, _)| *t).collect();
    for i in all() {
        let (uses, defs) = instr_use_def(i);
        named.extend(uses);
        named.extend(defs);
    }
    let made_boxes: HashSet<Temp> = all().filter_map(|i| boxes_a_node(func, i)).collect();
    // A cell pointer carries the type of the value it holds, but it is not a value of that type.
    let cells: HashSet<Temp> = all()
        .filter_map(|i| match i {
            Instruction::MakeCell { dst, .. } => Some(*dst),
            Instruction::CellGet { cell, .. } | Instruction::CellSet { cell, .. } | Instruction::FreeCell { cell, .. } => Some(*cell),
            _ => None,
        })
        .collect();
    let mut temps: Vec<Temp> = named.into_iter().collect();
    temps.sort_unstable_by_key(|t| t.0);
    let mut root_id: HashMap<Temp, usize> = HashMap::new();
    let mut kind: Vec<Kind> = Vec::new();
    for &t in &temps {
        let k = if cells.contains(&t) {
            continue;
        } else if is_node(func, t) {
            Kind::Node
        } else if made_boxes.contains(&t) {
            Kind::Box
        } else {
            continue;
        };
        let r = uf.find(t);
        if !root_id.contains_key(&r) {
            root_id.insert(r, kind.len());
            kind.push(k);
        }
    }
    let n = root_id.len();
    let mut cls_of: HashMap<Temp, usize> = HashMap::new();
    let mut members: Vec<Vec<Temp>> = vec![Vec::new(); n];
    let mut bad = vec![false; n];
    for &t in &temps {
        let r = uf.find(t);
        if let Some(&c) = root_id.get(&r) {
            cls_of.insert(t, c);
            let fits = !cells.contains(&t)
                && match kind[c] {
                    Kind::Node => is_node(func, t),
                    Kind::Box => is_box(func, t),
                };
            if fits {
                members[c].push(t);
            } else {
                bad[c] = true;
            }
        }
    }
    let m = Model { func, cx, cls_of, kind, bad: std::cell::RefCell::new(bad) };

    let entry = func.blocks[0].id;
    let nphi = |b: &BasicBlock| b.instructions.iter().take_while(|i| matches!(i, Instruction::Phi { .. })).count();
    let mut entry_state: HashMap<BlockId, State> = HashMap::new();
    entry_state.insert(entry, vec![0; n]);
    let mut work: VecDeque<BlockId> = VecDeque::new();
    work.push_back(entry);
    while let Some(bid) = work.pop_front() {
        let Some(block) = func.block(bid) else { continue };
        let mut st = entry_state[&bid].clone();
        for instr in &block.instructions[nphi(block)..] {
            m.step(&mut st, instr);
        }
        m.exit(&mut st, block);
        for s in successors(&block.terminator) {
            let e = m.edge(&st, bid, s);
            match entry_state.get(&s) {
                None => {
                    entry_state.insert(s, e);
                    work.push_back(s);
                }
                Some(cur) => {
                    for c in 0..n {
                        if cur[c] != e[c] {
                            m.poison(c);
                        }
                    }
                }
            }
        }
    }

    let bad = m.bad.borrow().clone();
    if bad.iter().all(|b| *b) {
        return sets;
    }
    sets.owned = m.cls_of.iter().filter(|(_, c)| !bad[**c]).map(|(t, _)| *t).collect();

    // A phi operand is a use on the edge out of its predecessor, so a value read only by a later merge stays live
    // through every block on the way there.
    let live = Liveness::compute(func);
    let released: HashSet<Temp> = func
        .blocks
        .iter()
        .flat_map(|b| b.instructions.iter())
        .filter_map(|i| match i {
            Instruction::Release { val, .. } => Some(*val),
            _ => None,
        })
        .collect();
    for block in &func.blocks {
        let Some(mut st) = entry_state.get(&block.id).cloned() else { continue };
        let np = nphi(block);
        for (k, instr) in block.instructions[np..].iter().enumerate() {
            let pre = st.clone();
            m.step(&mut st, instr);
            if crate::rc_exact::never_faults(instr) {
                continue;
            }
            let mut out = Vec::new();
            for c in 0..n {
                let held = pre[c].min(st[c]);
                if bad[c] || held < 1 {
                    continue;
                }
                let cands: Vec<Temp> = members[c].iter().copied().filter(|t| live.is_live_before(block.id, np + k, *t)).collect();
                let pick = cands.iter().copied().find(|t| released.contains(t)).or_else(|| cands.first().copied());
                if let Some(t) = pick {
                    let ty = func.temp_types.get(&t).cloned().unwrap_or(lin_check::types::Type::Null);
                    out.push(UnwindRelease { temp: t, ty, count: held as u32, shell: false, cell: None, before_consume: false, strbuf: false });
                }
            }
            if let Instruction::IndexSet { value, .. } = instr {
                if let Some(c) = m.cls(*value).filter(|c| !bad[*c] && pre[*c] > st[*c]) {
                    let ty = func.temp_types.get(value).cloned().unwrap_or(lin_check::types::Type::Null);
                    out.push(UnwindRelease { temp: *value, ty, count: (pre[c] - st[c]) as u32, shell: false, cell: None, before_consume: true, strbuf: false });
                }
            }
            if !out.is_empty() {
                sets.releases.insert((block.id, np + k), out);
            }
        }
    }
    sets
}

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;
    use lin_check::types::Type;

    fn sum_ty() -> Type {
        let variant = |tag: &str, field: (&str, Type)| {
            let mut fields = IndexMap::new();
            fields.insert("k".to_string(), Type::StrLit(tag.to_string()));
            fields.insert(field.0.to_string(), field.1);
            Type::Object { fields: fields.into(), sealed: true, name: None }
        };
        Type::Union(vec![variant("a", ("v", Type::Int32)), variant("b", ("s", Type::Str))])
    }

    fn func(blocks: Vec<BasicBlock>, nodes: &[u32], ints: &[u32]) -> LinFunction {
        let s = sum_ty();
        assert!(crate::repr::sum_type_eligible(&s));
        let temps: Vec<(Temp, Type)> = nodes.iter().map(|t| (Temp(*t), s.clone())).chain(ints.iter().map(|t| (Temp(*t), Type::Int32))).collect();
        let max = nodes.iter().chain(ints).copied().max().unwrap_or(0) as usize;
        let mut f = crate::rc_exact::tests::func(blocks, vec![], temps, Type::Int32);
        f.repr = vec![crate::repr::Repr::Unknown; max + 1];
        for t in nodes {
            f.repr[*t as usize] = crate::repr::Repr::Packed(crate::repr::Layout::SumNode { sum_ty: s.clone() });
        }
        return f;
    }

    fn block(id: u32, instructions: Vec<Instruction>, terminator: Terminator) -> BasicBlock {
        return crate::rc_exact::tests::blk(id, instructions, terminator);
    }

    fn node(dst: u32) -> Instruction {
        Instruction::Call { dst: Temp(dst), callee: CallTarget::Named("make".into()), args: vec![], ret_ty: sum_ty() }
    }

    fn fault(dst: u32) -> Instruction {
        Instruction::Call { dst: Temp(dst), callee: CallTarget::Named("may_fault".into()), args: vec![], ret_ty: Type::Int32 }
    }

    fn sets(f: &LinFunction) -> (HashMap<(BlockId, usize), Vec<UnwindRelease>>, HashSet<Temp>) {
        let m = LinModule { functions: vec![f.clone()], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
        let writes = crate::rc_elide::Writes::build(&m);
        let sets = unwind_sets(f, &writes);
        return (sets.releases, sets.owned);
    }

    #[test]
    fn a_node_held_across_a_faulting_call_is_released_once() {
        let f = func(
            vec![block(0, vec![node(0), fault(1), Instruction::Release { val: Temp(0), ty: sum_ty() }], Terminator::Return(Some(Temp(1))))],
            &[0],
            &[1],
        );
        let (s, owned) = sets(&f);
        let at = s.get(&(BlockId(0), 1)).expect("the call unwinds with the node held");
        assert_eq!(at.len(), 1);
        assert_eq!((at[0].temp, at[0].count, at[0].shell), (Temp(0), 1, false));
        assert!(!s.contains_key(&(BlockId(0), 0)), "the faulting call that makes the node defines nothing");
        assert!(owned.contains(&Temp(0)));
    }

    #[test]
    fn a_node_released_before_the_fault_or_returned_after_it_is_handled_by_its_count() {
        let released_first = func(
            vec![block(0, vec![node(0), Instruction::Release { val: Temp(0), ty: sum_ty() }, fault(1)], Terminator::Return(Some(Temp(1))))],
            &[0],
            &[1],
        );
        assert!(sets(&released_first).0.is_empty());
        let mut returned = func(vec![block(0, vec![node(0), fault(1)], Terminator::Return(Some(Temp(0))))], &[0], &[1]);
        returned.ret_ty = sum_ty();
        let (s, _) = sets(&returned);
        assert_eq!(s.get(&(BlockId(0), 1)).map(|v| v.len()), Some(1), "a node the function goes on to return is still its own at the fault");
    }

    #[test]
    fn a_class_whose_count_is_inconsistent_gets_no_cleanup() {
        let leaked = func(vec![block(0, vec![node(0), fault(1)], Terminator::Return(Some(Temp(1))))], &[0], &[1]);
        let (s, owned) = sets(&leaked);
        assert!(s.is_empty());
        assert!(owned.is_empty(), "a class that is never released is left to the exact model");
        let twice = func(
            vec![block(
                0,
                vec![node(0), fault(1), Instruction::Release { val: Temp(0), ty: sum_ty() }, Instruction::Release { val: Temp(0), ty: sum_ty() }],
                Terminator::Return(Some(Temp(1))),
            )],
            &[0],
            &[1],
        );
        assert!(sets(&twice).0.is_empty());
    }

    #[test]
    fn a_node_released_on_one_arm_only_is_not_released_after_the_merge() {
        let f = func(
            vec![
                block(0, vec![node(0), fault(1)], Terminator::CondJump { cond: Temp(1), then_block: BlockId(1), else_block: BlockId(2) }),
                block(1, vec![Instruction::Release { val: Temp(0), ty: sum_ty() }], Terminator::Jump(BlockId(3))),
                block(2, vec![], Terminator::Jump(BlockId(3))),
                block(3, vec![fault(2)], Terminator::Return(Some(Temp(2)))),
            ],
            &[0],
            &[1, 2],
        );
        assert!(sets(&f).0.is_empty(), "a count that differs between the arms names nothing anywhere");
    }

    #[test]
    fn a_function_with_no_node_is_not_analysed() {
        let f = func(vec![block(0, vec![fault(1)], Terminator::Return(Some(Temp(1))))], &[], &[1]);
        let (s, owned) = sets(&f);
        assert!(s.is_empty() && owned.is_empty());
    }
}
