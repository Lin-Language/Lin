//! Proves, at an instruction of a function, that an integer is a valid index of a list: non-negative and below its
//! length. What is done with a proof is the caller's business; nothing here depends on what is read.
//!
//! A forward dataflow over the blocks holds, for each value and `var` cell:
//!
//! - a least value (`lo`);
//! - how much can still be added to it without leaving its integer type (`room`);
//! - for each list it is known to be inside, the largest `s` with `value + s < length(list)` (`under`), negative where
//!   the value may equal the length;
//! - the values it is known to be below (`less`).
//!
//! A list only shrinks through a call or another instruction not known to leave lengths alone, and those drop every
//! `under` fact. Growth keeps them: an index below the old length is below the new one.

use std::collections::{BTreeMap, HashMap, HashSet};

use lin_check::types::Type;
use lin_parse::ast::BinOp;

use crate::ir::*;

/// What a fact is about: an SSA value, the current value of a `var` cell, or that of a top-level `var`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
enum Var {
    Temp(Temp),
    Cell(Temp),
    Global(usize),
}

/// `var + off`, computed without wrapping.
type Term = (Var, i64);

#[derive(Clone, PartialEq, Debug, Default)]
struct Facts {
    lo: BTreeMap<Var, i64>,
    room: BTreeMap<Var, i64>,
    under: BTreeMap<(Var, Var), i64>,
    /// `(a, b) -> strict`: `a < b`, or `a <= b`.
    less: BTreeMap<(Var, Var), bool>,
}

#[derive(Clone, PartialEq, Debug)]
enum Holds {
    Term(Var, i64),
    /// A list, named by where it came from.
    List(Var),
    /// `hi - lo`, then half of it: the two ways a middle index is written.
    Difference(Var, Var),
    HalfDifference(Var, Var),
}

/// What is known if a condition is true and if it is false; `None` where it cannot be.
#[derive(Clone, PartialEq, Debug)]
struct Cond {
    yes: Option<Facts>,
    no: Option<Facts>,
}

#[derive(Clone, PartialEq, Debug, Default)]
struct State {
    facts: Facts,
    holds: BTreeMap<Temp, Holds>,
    conds: BTreeMap<Temp, Cond>,
}

/// Visits of a block after which a bound that is still moving is given up.
const WIDEN_AFTER: usize = 8;
/// The most `room` that is told apart. A larger bound would fall by one each time around a loop.
const ROOM: i64 = 2;

fn meet_map<K: Ord + Clone, V: Clone>(a: &BTreeMap<K, V>, b: &BTreeMap<K, V>, f: impl Fn(&V, &V) -> Option<V>) -> BTreeMap<K, V> {
    a.iter().filter_map(|(k, v)| b.get(k).and_then(|w| f(v, w)).map(|m| (k.clone(), m))).collect()
}

impl Facts {
    fn meet(&self, other: &Facts) -> Facts {
        Facts {
            lo: meet_map(&self.lo, &other.lo, |a, b| Some(*a.min(b))),
            room: meet_map(&self.room, &other.room, |a, b| Some(*a.min(b))),
            under: meet_map(&self.under, &other.under, |a, b| Some(*a.min(b))),
            less: meet_map(&self.less, &other.less, |a, b| Some(*a && *b)),
        }
    }

    /// Everything either side knows.
    fn join(&self, other: &Facts) -> Facts {
        let mut out = self.clone();
        for (map, more) in [(&mut out.lo, &other.lo), (&mut out.room, &other.room)] {
            for (k, v) in more {
                let e = map.entry(*k).or_insert(*v);
                *e = (*e).max(*v);
            }
        }
        for (k, v) in &other.under {
            let e = out.under.entry(*k).or_insert(*v);
            *e = (*e).max(*v);
        }
        for (k, v) in &other.less {
            *out.less.entry(*k).or_insert(*v) |= *v;
        }
        out
    }

    /// Drops from `self` the bounds that moved since `before`.
    fn widen(&mut self, before: &Facts) {
        self.lo.retain(|k, v| before.lo.get(k) == Some(v));
        self.room.retain(|k, v| before.room.get(k) == Some(v));
        self.under.retain(|k, v| before.under.get(k) == Some(v));
        self.less.retain(|k, v| before.less.get(k) == Some(v));
    }

    fn forget(&mut self, var: Var) {
        self.lo.remove(&var);
        self.room.remove(&var);
        self.under.retain(|(v, l), _| *v != var && *l != var);
        self.less.retain(|(a, b), _| *a != var && *b != var);
    }

    /// Makes `to` carry what is known of `from + off`.
    fn copy(&mut self, from: Var, off: i64, to: Var) {
        let lo = self.lo.get(&from).map(|v| v.saturating_add(off));
        let room = self.room.get(&from).map(|v| v.saturating_sub(off));
        let under: Vec<(Var, i64)> =
            self.under.iter().filter(|((v, _), _)| *v == from).map(|((_, l), s)| (*l, s.saturating_sub(off))).collect();
        let less: Vec<((Var, Var), bool)> = if off == 0 {
            self.less
                .iter()
                .filter(|((a, b), _)| *a == from || *b == from)
                .map(|(&(a, b), &s)| ((if a == from { to } else { a }, if b == from { to } else { b }), s))
                .collect()
        } else {
            Vec::new()
        };
        self.forget(to);
        if let Some(lo) = lo {
            self.lo.insert(to, lo);
        }
        if let Some(room) = room.filter(|r| *r >= 0) {
            self.room.insert(to, room);
        }
        for (list, s) in under {
            self.under.insert((to, list), s);
        }
        self.less.extend(less);
    }

    fn raise_lo(&mut self, var: Var, lo: i64) {
        let e = self.lo.entry(var).or_insert(lo);
        *e = (*e).max(lo);
    }

    fn raise_under(&mut self, var: Var, list: Var, s: i64) {
        let e = self.under.entry((var, list)).or_insert(s);
        *e = (*e).max(s);
    }
}

impl State {
    fn meet(&self, other: &State) -> State {
        State {
            facts: self.facts.meet(&other.facts),
            holds: meet_map(&self.holds, &other.holds, |a, b| (a == b).then(|| a.clone())),
            conds: meet_map(&self.conds, &other.conds, |a, b| {
                Some(Cond { yes: meet_opt(&a.yes, &b.yes), no: meet_opt(&a.no, &b.no) })
            }),
        }
    }

    fn term(&self, t: Temp) -> Term {
        match self.holds.get(&t) {
            Some(Holds::Term(v, off)) => (*v, *off),
            _ => (Var::Temp(t), 0),
        }
    }

    fn list(&self, t: Temp) -> Var {
        match self.holds.get(&t) {
            Some(Holds::List(v)) => *v,
            _ => Var::Temp(t),
        }
    }

    fn lo(&self, (v, off): Term) -> Option<i64> {
        self.facts.lo.get(&v).map(|lo| lo.saturating_add(off))
    }

    fn room(&self, (v, off): Term) -> Option<i64> {
        self.facts.room.get(&v).map(|r| r.saturating_sub(off))
    }

    /// Whether `0 <= t < length(list)` holds here.
    fn in_bounds(&self, list: Temp, t: Temp) -> bool {
        let (v, off) = self.term(t);
        self.lo((v, off)).is_some_and(|lo| lo >= 0)
            && self.facts.under.get(&(v, self.list(list))).is_some_and(|s| *s >= off)
    }

    /// `var` is about to be written: values read from it keep their facts under their own names.
    fn detach(&mut self, var: Var) {
        let readers: Vec<(Temp, i64)> = self
            .holds
            .iter()
            .filter_map(|(t, h)| match h {
                Holds::Term(v, off) if *v == var => Some((*t, *off)),
                _ => None,
            })
            .collect();
        for (t, off) in readers {
            self.facts.forget(Var::Temp(t));
            self.facts.copy(var, off, Var::Temp(t));
            self.holds.remove(&t);
        }
        // A list read from the variable is no longer the variable's, but keeps the facts about it.
        let lists: Vec<Temp> = self.holds.iter().filter(|(_, h)| **h == Holds::List(var)).map(|(t, _)| *t).collect();
        for t in &lists {
            let under: Vec<((Var, Var), i64)> =
                self.facts.under.iter().filter(|((_, l), _)| *l == var).map(|((v, _), s)| ((*v, Var::Temp(*t)), *s)).collect();
            self.facts.under.extend(under);
            self.holds.remove(t);
        }
        self.holds.retain(|_, h| !mentions(h, var));
        self.conds.clear();
    }

    /// Redefinition of `t`.
    fn kill_temp(&mut self, t: Temp) {
        let var = Var::Temp(t);
        self.facts.forget(var);
        self.holds.remove(&t);
        self.holds.retain(|_, h| !mentions(h, var));
        self.conds.remove(&t);
        let used = |f: &Option<Facts>| {
            f.as_ref().is_some_and(|f| {
                f.lo.contains_key(&var)
                    || f.room.contains_key(&var)
                    || f.under.keys().any(|(a, b)| *a == var || *b == var)
                    || f.less.keys().any(|(a, b)| *a == var || *b == var)
            })
        };
        self.conds.retain(|_, c| !used(&c.yes) && !used(&c.no));
    }

    /// Something may have shortened a list, and written any variable of `shared`.
    fn unknown_effect(&mut self, shared: &HashSet<Var>) {
        for &var in shared {
            self.detach(var);
            self.facts.forget(var);
        }
        self.facts.under.clear();
        self.conds.clear();
    }
}

fn mentions(h: &Holds, var: Var) -> bool {
    match h {
        Holds::Term(v, _) | Holds::List(v) => *v == var,
        Holds::Difference(a, b) | Holds::HalfDifference(a, b) => *a == var || *b == var,
    }
}

fn meet_opt(a: &Option<Facts>, b: &Option<Facts>) -> Option<Facts> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.meet(b)),
        (Some(a), None) => Some(a.clone()),
        (None, b) => b.clone(),
    }
}

fn type_max(ty: &Type) -> Option<i64> {
    match ty {
        Type::Int32 => Some(i32::MAX as i64),
        Type::UInt32 => Some(u32::MAX as i64),
        Type::Int64 | Type::UInt64 => Some(i64::MAX),
        _ => None,
    }
}

struct Proof<'a> {
    func: &'a LinFunction,
    /// The largest value of each variable's own integer type.
    var_max: HashMap<Var, i64>,
    /// The temps holding the length of a list.
    lengths: HashSet<Temp>,
    /// The functions a call to which changes nothing this analysis reads.
    quiet: &'a HashSet<FuncId>,
    consts: HashMap<Temp, i64>,
    /// Variables something other than this function's own instructions can write.
    shared: HashSet<Var>,
}

impl Proof<'_> {
    fn constant(&self, t: Temp) -> Option<i64> {
        self.consts.get(&t).copied()
    }

    fn define(&self, s: &mut State, dst: Temp, term: Term) {
        s.holds.insert(dst, Holds::Term(term.0, term.1));
    }

    /// `dst` is a new value of type `ty` with nothing else known about it.
    fn fresh(&self, s: &mut State, dst: Temp, ty: &Type) {
        if matches!(ty, Type::UInt32 | Type::UInt64) {
            s.facts.lo.insert(Var::Temp(dst), 0);
        }
    }

    /// Writes the value `value` into the variable `var`.
    fn store(&self, s: &mut State, var: Var, value: Temp) {
        let (from, off) = s.term(value);
        let mut kept = Facts::default();
        kept.copy_from(&s.facts, from, off, var);
        if let Some(c) = self.constant(value) {
            kept.lo.insert(var, c);
        }
        s.detach(var);
        s.facts.forget(var);
        s.facts = s.facts.join(&kept);
    }

    fn read_var(&self, s: &mut State, dst: Temp, var: Var, ty: &Type) {
        if type_max(ty).is_some() {
            if matches!(ty, Type::UInt32 | Type::UInt64) {
                s.facts.raise_lo(var, 0);
            }
            self.define(s, dst, (var, 0));
        } else {
            s.holds.insert(dst, Holds::List(var));
        }
    }

    fn compare(&self, s: &State, op: BinOp, lhs: Temp, rhs: Temp, ty: &Type) -> Option<Cond> {
        let max = type_max(ty)?;
        let lt = |strict: bool, a: Temp, b: Temp| self.below(s, a, b, strict, max);
        let (yes, no) = match op {
            BinOp::Lt => (lt(true, lhs, rhs), lt(false, rhs, lhs)),
            BinOp::LtEq => (lt(false, lhs, rhs), lt(true, rhs, lhs)),
            BinOp::Gt => (lt(true, rhs, lhs), lt(false, lhs, rhs)),
            BinOp::GtEq => (lt(false, rhs, lhs), lt(true, lhs, rhs)),
            _ => return None,
        };
        Some(Cond { yes: Some(yes), no: Some(no) })
    }

    /// The facts `a < b` (or `a <= b`) adds.
    fn below(&self, s: &State, a: Temp, b: Temp, strict: bool, max: i64) -> Facts {
        let mut out = Facts::default();
        let step = strict as i64;
        let ((av, ao), (bv, bo)) = (s.term(a), s.term(b));
        for (&(_, list), &n) in s.facts.under.iter().filter(|((v, _), _)| *v == bv) {
            out.raise_under(av, list, n - bo + ao + step);
        }
        if ao == 0 && bo == 0 {
            out.less.insert((av, bv), strict);
        }
        // The other side's least value.
        if let Some(lo) = self.constant(a).or_else(|| s.lo((av, ao))) {
            out.raise_lo(bv, lo.saturating_add(step).saturating_sub(bo));
        }
        // `a` is at most `b`, which its type holds, so a value compared in its own type has this much room left.
        let room = step + ao - bo.min(0);
        if room > 0 && self.var_max.get(&av) == Some(&max) {
            out.room.insert(av, room.min(ROOM));
        }
        out
    }

    fn add(&self, s: &mut State, dst: Temp, lhs: Temp, rhs: Temp, ty: &Type) {
        let constant = |t: Temp| self.constant(t).filter(|c| c.unsigned_abs() <= i32::MAX as u64);
        let (base, c) = match (constant(lhs), constant(rhs)) {
            (_, Some(c)) => (lhs, c),
            (Some(c), _) => (rhs, c),
            _ => return self.middle(s, dst, lhs, rhs, ty),
        };
        self.offset(s, dst, base, c, ty);
    }

    /// `dst = base + c`, where that cannot wrap.
    fn offset(&self, s: &mut State, dst: Temp, base: Temp, c: i64, ty: &Type) {
        let (v, off) = s.term(base);
        let exact = if c >= 0 {
            s.room((v, off)).is_some_and(|r| r >= c)
        } else {
            let unsigned = matches!(ty, Type::UInt32 | Type::UInt64);
            s.lo((v, off)).is_some_and(|lo| if unsigned { lo >= -c } else { lo >= 0 })
        };
        if exact {
            // A value that went down has that much more room.
            if c < 0 {
                let have = s.facts.room.get(&v).copied().unwrap_or(off).max(off);
                s.facts.room.insert(v, have.min(ROOM));
            }
            self.define(s, dst, (v, off + c));
        }
    }

    /// `lo + half(hi - lo)` with `lo < hi` is in `[lo, hi)`; with `lo <= hi` it is in `[lo, hi]`.
    fn middle(&self, s: &mut State, dst: Temp, lhs: Temp, rhs: Temp, ty: &Type) {
        for (low, half) in [(lhs, rhs), (rhs, lhs)] {
            let Some(Holds::HalfDifference(hi, lo)) = s.holds.get(&half).cloned() else { continue };
            if s.term(low) != (lo, 0) {
                continue;
            }
            let Some(&strict) = s.facts.less.get(&(lo, hi)) else { continue };
            if !s.facts.lo.get(&lo).is_some_and(|v| *v >= 0) || type_max(ty).is_none() {
                continue;
            }
            let var = Var::Temp(dst);
            let step = strict as i64;
            s.facts.lo.insert(var, s.facts.lo[&lo]);
            let under: Vec<(Var, i64)> =
                s.facts.under.iter().filter(|((v, _), _)| *v == hi).map(|((_, l), n)| (*l, *n + step)).collect();
            for (list, n) in under {
                s.facts.under.insert((var, list), n);
            }
            if strict {
                s.facts.less.insert((var, hi), true);
                s.facts.room.insert(var, 1);
            }
            s.facts.less.insert((lo, var), false);
        }
    }

    fn step(&self, s: &mut State, instr: &Instruction) {
        for dst in crate::liveness::instr_use_def(instr).1 {
            s.kill_temp(dst);
        }
        match instr {
            Instruction::Const { dst, val: Const::Int(v, ty) } => {
                let var = Var::Temp(*dst);
                s.facts.lo.insert(var, *v);
                if let Some(max) = type_max(ty) {
                    s.facts.room.insert(var, max.saturating_sub(*v).min(ROOM));
                }
            }
            Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => self.alias(s, *dst, *src),
            Instruction::Coerce { dst, src, from_ty, to_ty } => {
                let unsigned = |t: &Type| matches!(t, Type::UInt32 | Type::UInt64);
                let widens = match (type_max(from_ty), type_max(to_ty)) {
                    (Some(a), Some(b)) => a <= b && (unsigned(to_ty) == unsigned(from_ty) || (unsigned(from_ty) && a < b)),
                    _ => false,
                };
                if widens || from_ty == to_ty {
                    self.alias(s, *dst, *src);
                } else if self.lengths.contains(src) && type_max(to_ty).is_some() {
                    // Narrowed, a length is at most what it was, though not known to be non-negative.
                    let (from, off) = s.term(*src);
                    let under: Vec<(Var, i64)> =
                        s.facts.under.iter().filter(|((v, _), _)| *v == from).map(|((_, l), n)| (*l, *n - off)).collect();
                    for (list, n) in under {
                        s.facts.under.insert((Var::Temp(*dst), list), n);
                    }
                }
            }
            Instruction::Unary { dst, op: UnaryOp::Not, operand, .. } => {
                if let Some(c) = s.conds.get(operand).cloned() {
                    s.conds.insert(*dst, Cond { yes: c.no, no: c.yes });
                }
            }
            Instruction::CellGet { dst, cell, ty } => self.read_var(s, *dst, Var::Cell(*cell), ty),
            Instruction::GlobalValGet { dst, slot, ty, immutable } => {
                if *immutable {
                    if type_max(ty).is_none() {
                        s.holds.insert(*dst, Holds::List(Var::Global(*slot)));
                    }
                } else {
                    self.read_var(s, *dst, Var::Global(*slot), ty);
                }
            }
            Instruction::MakeCell { dst, init, .. } => self.store(s, Var::Cell(*dst), *init),
            Instruction::CellSet { cell, value, .. } => self.store(s, Var::Cell(*cell), *value),
            Instruction::GlobalValSet { slot, value, .. } => self.store(s, Var::Global(*slot), *value),
            Instruction::Binary { dst, op, lhs, rhs, operand_ty, ty } => match op {
                BinOp::Add => self.add(s, *dst, *lhs, *rhs, ty),
                BinOp::Sub => {
                    if let Some(c) = self.constant(*rhs).filter(|c| c.unsigned_abs() <= i32::MAX as u64) {
                        self.offset(s, *dst, *lhs, -c, ty);
                    } else {
                        let ((a, ao), (b, bo)) = (s.term(*lhs), s.term(*rhs));
                        if ao == 0 && bo == 0 {
                            s.holds.insert(*dst, Holds::Difference(a, b));
                        }
                    }
                }
                BinOp::Div if self.constant(*rhs) == Some(2) => {
                    if let Some(Holds::Difference(a, b)) = s.holds.get(lhs).cloned() {
                        s.holds.insert(*dst, Holds::HalfDifference(a, b));
                    }
                }
                _ => {
                    if let Some(cond) = self.compare(s, *op, *lhs, *rhs, operand_ty) {
                        s.conds.insert(*dst, cond);
                    }
                }
            },
            Instruction::CallIntrinsic { dst, intrinsic: Intrinsic::Length | Intrinsic::ArrayLength, args, .. } => {
                if let Some(&list) = args.first() {
                    let var = Var::Temp(*dst);
                    let list = s.list(list);
                    s.facts.lo.insert(var, 0);
                    s.facts.under.insert((var, list), -1);
                }
            }
            Instruction::Call { callee: CallTarget::Direct(callee), .. } if self.quiet.contains(callee) => {}
            other => {
                if !leaves_lengths(other) {
                    s.unknown_effect(&self.shared);
                }
            }
        }
        if let Instruction::Index { dst, result_ty: ty, .. }
        | Instruction::FieldGet { dst, result_ty: ty, .. }
        | Instruction::SealedArrayFieldGet { dst, result_ty: ty, .. } = instr
        {
            self.fresh(s, *dst, ty);
        }
    }

    fn alias(&self, s: &mut State, dst: Temp, src: Temp) {
        let held = s.holds.get(&src).cloned().unwrap_or_else(|| match self.func.temp_types.get(&src).and_then(type_max) {
            Some(_) => Holds::Term(Var::Temp(src), 0),
            None => Holds::List(Var::Temp(src)),
        });
        s.holds.insert(dst, held);
        if let Some(cond) = s.conds.get(&src).cloned() {
            s.conds.insert(dst, cond);
        }
    }

    /// The state on the edge from `block`, which leaves in `s`, to `to`; `None` if the edge cannot be taken.
    fn edge(&self, block: &BasicBlock, s: &State, to: BlockId) -> Option<State> {
        let mut out = s.clone();
        if let Terminator::CondJump { cond, then_block, else_block } = block.terminator {
            if then_block != else_block {
                let taken = to == then_block;
                if let Some(c) = s.conds.get(&cond) {
                    let more = if taken { &c.yes } else { &c.no };
                    out.facts = out.facts.join(more.as_ref()?);
                }
                if self.consts.get(&cond).is_some_and(|&c| (c != 0) != taken) {
                    return None;
                }
            }
        }
        Some(out)
    }

    /// The state entering `to` from `from`, with `to`'s phis bound.
    fn incoming(&self, from: &BasicBlock, out: &State, to: &BasicBlock) -> Option<State> {
        let mut s = self.edge(from, out, to.id)?;
        let mut bound: Vec<(Temp, Option<Facts>, Option<Cond>)> = Vec::new();
        for instr in &to.instructions {
            let Instruction::Phi { dst, ty, incomings } = instr else { continue };
            let Some(&(v, _)) = incomings.iter().find(|(_, b)| *b == from.id) else { continue };
            if matches!(ty, Type::Bool) {
                let cond = match self.consts.get(&v) {
                    Some(&c) => Cond { yes: (c != 0).then(|| s.facts.clone()), no: (c == 0).then(|| s.facts.clone()) },
                    None => match s.conds.get(&v) {
                        Some(c) => Cond {
                            yes: c.yes.as_ref().map(|f| s.facts.join(f)),
                            no: c.no.as_ref().map(|f| s.facts.join(f)),
                        },
                        None => Cond { yes: Some(s.facts.clone()), no: Some(s.facts.clone()) },
                    },
                };
                bound.push((*dst, None, Some(cond)));
            } else if type_max(ty).is_some() {
                let (var, off) = s.term(v);
                let mut kept = Facts::default();
                kept.copy_from(&s.facts, var, off, Var::Temp(*dst));
                if let Some(c) = self.constant(v) {
                    kept.lo.insert(Var::Temp(*dst), c);
                }
                bound.push((*dst, Some(kept), None));
            } else {
                bound.push((*dst, None, None));
            }
        }
        // The phis bind together: what one takes over may not speak of another's previous value.
        let rebound: HashSet<Var> = bound.iter().map(|(dst, ..)| Var::Temp(*dst)).collect();
        for &(dst, ..) in &bound {
            s.kill_temp(dst);
        }
        for (dst, facts, cond) in bound {
            if let Some(mut f) = facts {
                let own = Var::Temp(dst);
                f.under.retain(|(_, list), _| !rebound.contains(list));
                f.less.retain(|&(a, b), _| [a, b].iter().all(|v| *v == own || !rebound.contains(v)));
                s.facts = s.facts.join(&f);
            }
            if let Some(c) = cond {
                s.conds.insert(dst, c);
            }
        }
        Some(s)
    }

    /// The state entering each block that can be reached.
    fn solve(&self) -> HashMap<BlockId, State> {
        let blocks: HashMap<BlockId, &BasicBlock> = self.func.blocks.iter().map(|b| (b.id, b)).collect();
        let order: HashMap<BlockId, usize> = self.func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
        let entry = self.func.blocks[0].id;
        let mut preds: HashMap<BlockId, Vec<BlockId>> = HashMap::new();
        for b in &self.func.blocks {
            for to in crate::rc_exact::successors(&b.terminator) {
                preds.entry(to).or_default().push(b.id);
            }
        }
        let mut start = State::default();
        for (t, ty) in &self.func.params {
            self.fresh(&mut start, *t, ty);
        }
        let mut ins: HashMap<BlockId, State> = HashMap::from([(entry, start.clone())]);
        let mut outs: HashMap<BlockId, State> = HashMap::new();
        let mut visits: HashMap<BlockId, usize> = HashMap::new();
        let mut work: std::collections::BTreeSet<usize> = [0].into();
        let mut steps = 0;
        while let Some(i) = work.pop_first() {
            steps += 1;
            if steps > 64 * self.func.blocks.len() + 64 {
                return HashMap::new();
            }
            let block = &self.func.blocks[i];
            let mut state = ins[&block.id].clone();
            for instr in &block.instructions {
                if !matches!(instr, Instruction::Phi { .. }) {
                    self.step(&mut state, instr);
                }
            }
            if outs.get(&block.id) == Some(&state) {
                continue;
            }
            outs.insert(block.id, state);
            for to in crate::rc_exact::successors(&block.terminator) {
                let mut met: Option<State> = (to == entry).then(|| start.clone());
                for from in &preds[&to] {
                    let Some(out) = outs.get(from) else { continue };
                    let Some(s) = self.incoming(blocks[from], out, blocks[&to]) else { continue };
                    met = Some(match met {
                        Some(m) => m.meet(&s),
                        None => s,
                    });
                }
                let Some(mut met) = met else { continue };
                if let Some(old) = ins.get(&to) {
                    let n = visits.entry(to).or_default();
                    *n += 1;
                    if *n > WIDEN_AFTER {
                        met.facts.widen(&old.facts);
                    }
                    if *old == met {
                        continue;
                    }
                }
                ins.insert(to, met);
                work.insert(order[&to]);
            }
        }
        ins
    }
}

impl Facts {
    /// Gives `to`, in `self`, what `source` knows of `from + off`.
    fn copy_from(&mut self, source: &Facts, from: Var, off: i64, to: Var) {
        let mut all = source.clone();
        all.copy(from, off, to);
        self.forget(to);
        if let Some(v) = all.lo.get(&to) {
            self.lo.insert(to, *v);
        }
        if let Some(v) = all.room.get(&to) {
            self.room.insert(to, *v);
        }
        self.under.extend(all.under.iter().filter(|((v, _), _)| *v == to).map(|(k, v)| (*k, *v)));
        self.less.extend(all.less.iter().filter(|((a, b), _)| *a == to || *b == to).map(|(k, v)| (*k, *v)));
    }
}

/// Marks every list read and write whose index is proven to be in bounds.
pub fn run(module: &mut LinModule) {
    if std::env::var("LIN_NO_BOUNDS_ELIDE").is_ok() {
        return;
    }
    let report = std::env::var("LIN_DEBUG_BOUNDS").is_ok();
    let quiet = quiet_functions(module);
    for func in &mut module.functions {
        let proven = prove(func, &quiet, list_access);
        if report {
            let all = func.blocks.iter().flat_map(|b| &b.instructions).filter(|i| list_access(i).is_some()).count();
            if all > 0 {
                eprintln!("[in_bounds] {:?}: {} of {} list accesses proven", func.name, proven.len(), all);
            }
        }
        let mut proven: Vec<(usize, usize)> = proven.into_iter().collect();
        // From the back, so that the positions still to be filled stay where they are.
        proven.sort_unstable_by(|a, b| b.cmp(a));
        for (b, k) in proven {
            let block = &mut func.blocks[b];
            if block.instr_spans.len() == block.instructions.len() {
                let span = block.instr_spans[k];
                block.instr_spans.insert(k, span);
            }
            block.instructions.insert(k, Instruction::IndexProven);
        }
    }
}

/// `(list, index)` of an instruction that reads or writes a list element by position.
fn list_access(instr: &Instruction) -> Option<(Temp, Temp)> {
    let is_list = |ty: &Type| matches!(ty, Type::Array(_) | Type::FixedArray(_));
    match instr {
        Instruction::Index { object, key, obj_ty, .. } | Instruction::IndexSet { object, key, obj_ty, .. } => {
            is_list(obj_ty).then_some((*object, *key))
        }
        Instruction::SealedArrayFieldGet { array, index, .. } | Instruction::BoxedArrayFieldGet { array, index, .. } => {
            Some((*array, *index))
        }
        _ => None,
    }
}

/// The positions `(block index, instruction index)` of `func` at which the list and index that `site` names for that
/// instruction are proven to satisfy `0 <= index < length(list)`.
pub(crate) fn prove(
    func: &LinFunction,
    quiet: &HashSet<FuncId>,
    site: impl Fn(&Instruction) -> Option<(Temp, Temp)>,
) -> HashSet<(usize, usize)> {
    let mut proven = HashSet::new();
    if func.blocks.is_empty() || !func.blocks.iter().any(|b| b.instructions.iter().any(|i| site(i).is_some())) {
        return proven;
    }
    let proof = Proof {
        func,
        var_max: var_max(func),
        lengths: lengths(func),
        quiet,
        consts: constants(func),
        shared: shared_vars(func),
    };
    let ins = proof.solve();
    for (b, block) in func.blocks.iter().enumerate() {
        let Some(start) = ins.get(&block.id) else { continue };
        let mut state = start.clone();
        for (k, instr) in block.instructions.iter().enumerate() {
            if let Some((list, index)) = site(instr) {
                if state.in_bounds(list, index) {
                    proven.insert((b, k));
                }
            }
            if !matches!(instr, Instruction::Phi { .. }) {
                proof.step(&mut state, instr);
            }
        }
    }
    proven
}

fn var_max(func: &LinFunction) -> HashMap<Var, i64> {
    let mut out: HashMap<Var, i64> =
        func.temp_types.iter().filter_map(|(t, ty)| type_max(ty).map(|m| (Var::Temp(*t), m))).collect();
    for instr in func.blocks.iter().flat_map(|b| &b.instructions) {
        let (var, ty) = match instr {
            Instruction::CellGet { cell, ty, .. } | Instruction::CellSet { cell, ty, .. } => (Var::Cell(*cell), ty),
            Instruction::GlobalValGet { slot, ty, .. } | Instruction::GlobalValSet { slot, ty, .. } => (Var::Global(*slot), ty),
            _ => continue,
        };
        if let Some(max) = type_max(ty) {
            out.insert(var, max);
        }
    }
    out
}

/// Whether an instruction can neither shorten a list nor run code that can.
fn leaves_lengths(instr: &Instruction) -> bool {
    matches!(
        instr,
        Instruction::CallIntrinsic {
            intrinsic: Intrinsic::Length
                | Intrinsic::ArrayLength
                | Intrinsic::Push
                | Intrinsic::ArrayPush
                | Intrinsic::ArrayAppend
                | Intrinsic::FlatArrayPush(_)
                | Intrinsic::Print
                | Intrinsic::ToString
                | Intrinsic::StringConcat
                | Intrinsic::StringBuildN
                | Intrinsic::StringLength
                | Intrinsic::StringEq,
            ..
        } | Instruction::Index { .. }
            | Instruction::IndexSet { .. }
            | Instruction::FieldGet { .. }
            | Instruction::FieldSet { .. }
            | Instruction::SealedArrayFieldGet { .. }
            | Instruction::BoxedArrayFieldGet { .. }
            | Instruction::MakeObject { .. }
            | Instruction::MakeArray { .. }
            | Instruction::Retain { .. }
            | Instruction::Release { .. }
            | Instruction::FreeCell { .. }
            | Instruction::DebugDeclare { .. }
            | Instruction::Const { .. }
            | Instruction::Unary { .. }
            | Instruction::Binary { .. }
            | Instruction::Copy { .. }
            | Instruction::Bind { .. }
            | Instruction::Coerce { .. }
            | Instruction::CellGet { .. }
            | Instruction::GlobalValGet { .. }
            | Instruction::PrefetchElem { .. }
            | Instruction::Phi { .. }
    )
}

/// The functions of the module that do nothing but that, and write no variable of another function's.
fn quiet_functions(module: &LinModule) -> HashSet<FuncId> {
    let mut quiet: HashSet<FuncId> = module.functions.iter().map(|f| f.id).collect();
    loop {
        let before = quiet.len();
        for func in &module.functions {
            let ok = func.blocks.iter().flat_map(|b| &b.instructions).all(|i| match i {
                Instruction::Call { callee: CallTarget::Direct(callee), .. } => quiet.contains(callee),
                other => leaves_lengths(other),
            });
            if !ok {
                quiet.remove(&func.id);
            }
        }
        if quiet.len() == before {
            return quiet;
        }
    }
}

fn lengths(func: &LinFunction) -> HashSet<Temp> {
    let instructions = || func.blocks.iter().flat_map(|b| &b.instructions);
    let mut out: HashSet<Temp> = instructions()
        .filter_map(|i| match i {
            Instruction::CallIntrinsic { dst, intrinsic: Intrinsic::Length | Intrinsic::ArrayLength, .. } => Some(*dst),
            _ => None,
        })
        .collect();
    loop {
        let more: Vec<Temp> = instructions()
            .filter_map(|i| match i {
                Instruction::Coerce { dst, src, .. } | Instruction::Copy { dst, src } if out.contains(src) && !out.contains(dst) => Some(*dst),
                _ => None,
            })
            .collect();
        if more.is_empty() {
            return out;
        }
        out.extend(more);
    }
}

fn constants(func: &LinFunction) -> HashMap<Temp, i64> {
    func.blocks
        .iter()
        .flat_map(|b| &b.instructions)
        .filter_map(|i| match i {
            Instruction::Const { dst, val: Const::Int(v, _) } => Some((*dst, *v)),
            Instruction::Const { dst, val: Const::Bool(v) } => Some((*dst, *v as i64)),
            _ => None,
        })
        .collect()
}

/// The `var` cells whose address leaves the function's own reads and writes, and every top-level `var`.
fn shared_vars(func: &LinFunction) -> HashSet<Var> {
    let mut shared = HashSet::new();
    let mut cells = HashSet::new();
    for instr in func.blocks.iter().flat_map(|b| &b.instructions) {
        match instr {
            Instruction::MakeCell { dst, stack, .. } => {
                cells.insert(*dst);
                if !stack {
                    shared.insert(Var::Cell(*dst));
                }
            }
            Instruction::CellGet { cell, .. } | Instruction::CellSet { cell, .. } => {
                // A cell this function did not make is somebody else's too.
                if !cells.contains(cell) {
                    shared.insert(Var::Cell(*cell));
                }
            }
            Instruction::GlobalValGet { slot, immutable: false, .. } | Instruction::GlobalValSet { slot, immutable: false, .. } => {
                shared.insert(Var::Global(*slot));
            }
            _ => {}
        }
    }
    shared
}
