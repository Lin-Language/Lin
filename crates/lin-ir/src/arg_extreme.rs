//! Loops that find the position of the smallest or largest element of a flat integer array.
//!
//! The loop carries a counter and the best index so far, and each iteration does nothing but
//!
//! ```text
//! if a[base + j] R a[best] then best = base + j;  j = j + 1
//! ```
//!
//! with `R` one of `<`, `<=`, `>`, `>=`, written either as a self-tail-recursive function or as
//! the inline loop of `range(a, b).reduce(...)`. Codegen keeps the loop and puts a check in front of
//! it: when the whole range and `best` are in bounds, it finds the answer with a vectorised search
//! and moves the loop state to the end, so the loop's own exit test is all that runs of it. In every
//! other case the loop runs unchanged, faults included.
//!
//! The matcher runs each path through the loop symbolically, so the shape of the branches does not
//! matter. Any instruction with an effect, any read other than `a[base + j]` and `a[best]`, or any
//! other change of state is a non-match. `LIN_NO_ARGMIN=1` turns it off.

use std::collections::HashMap;

use lin_check::types::Type;
use lin_parse::ast::BinOp;

use crate::ir::*;

/// A value the loop does not change.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// A temp defined before the loop.
    Temp(Temp),
    /// A parameter every tail call passes on unchanged.
    Param(usize),
    Global { slot: usize, ty: Type, immutable: bool },
    Const(i64),
}

/// The value the counter is compared with.
#[derive(Debug, Clone, PartialEq)]
pub enum Limit {
    Value(Source),
    /// `length` of the array searched.
    ArrayLength,
}

/// Where the loop is entered, and how its state is held there.
#[derive(Debug, Clone, PartialEq)]
pub enum Site {
    /// A self-tail-recursive function: the state is in two parameters.
    Entry { counter: usize, best: usize },
    /// An inline loop: the state is in two phis of `header`, entered from the end of `pred`.
    Preheader { pred: BlockId, header: BlockId, counter_phi: Temp, best_phi: Temp, counter_init: Temp, best_init: Temp },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ArgExtreme {
    pub site: Site,
    pub array: Source,
    pub elem: Type,
    /// Added to the counter to give the index read.
    pub base: Option<Source>,
    pub limit: Limit,
    /// The loop runs while `counter <= limit` rather than `counter < limit`.
    pub inclusive: bool,
    /// The largest element is wanted, not the smallest.
    pub max: bool,
    /// Among equal elements the latest wins (`<=`, `>=`).
    pub last: bool,
}

/// The largest number of blocks on one path through a matched loop.
const MAX_PATH: usize = 12;

#[derive(Debug, Clone, PartialEq)]
enum Sym {
    /// Loop state: a parameter of a tail-recursive function, or a phi of the loop header.
    State(usize),
    Outside(Temp),
    Global(usize, Type, bool),
    Const(i64),
    Length(Box<Sym>),
    Add(Box<Sym>, Box<Sym>),
    /// A state value truncated to 32 bits.
    Narrow(Box<Sym>),
    Elem(Box<Sym>, Box<Sym>, Type),
    Cmp(BinOp, Box<Sym>, Box<Sym>),
    Not(Box<Sym>),
}

impl Sym {
    fn widened(&self) -> &Sym {
        match self {
            Sym::Narrow(s) => s,
            s => s,
        }
    }

    fn source(&self) -> Option<Source> {
        match self {
            Sym::State(k) => Some(Source::Param(*k)),
            Sym::Outside(t) => Some(Source::Temp(*t)),
            Sym::Global(slot, ty, immutable) => Some(Source::Global { slot: *slot, ty: ty.clone(), immutable: *immutable }),
            Sym::Const(c) => Some(Source::Const(*c)),
            _ => None,
        }
    }
}

#[derive(Clone)]
struct Path {
    env: HashMap<Temp, Sym>,
    reads: Vec<(Sym, Sym)>,
    block: BlockId,
}

enum Stop {
    Branch { cond: Sym, then_block: BlockId, else_block: BlockId },
    /// Around the loop again with this state, from this block.
    Back(Vec<Sym>, BlockId),
}

struct Loop<'a> {
    f: &'a LinFunction,
    /// The header of an inline loop; `None` for a tail-recursive function.
    header: Option<&'a BasicBlock>,
}

fn is_index(ty: &Type) -> bool {
    matches!(ty, Type::Int32 | Type::Int64)
}

fn eval(path: &Path, t: Temp) -> Sym {
    path.env.get(&t).cloned().unwrap_or(Sym::Outside(t))
}

impl Loop<'_> {
    fn block(&self, id: BlockId) -> Option<&BasicBlock> {
        self.f.blocks.iter().find(|b| b.id == id)
    }

    /// Run `path` from block `to` (entered from `path.block`) to the next branch or the back edge.
    fn walk(&self, path: &mut Path, mut to: BlockId) -> Option<Stop> {
        for _ in 0..MAX_PATH {
            if let Some(header) = self.header.filter(|h| h.id == to) {
                let mut state = Vec::new();
                for ins in &header.instructions {
                    if let Instruction::Phi { incomings, .. } = ins {
                        let (t, _) = incomings.iter().find(|(_, p)| *p == path.block)?;
                        state.push(eval(path, *t));
                    }
                }
                return Some(Stop::Back(state, path.block));
            }
            let block = self.block(to)?;
            let mut merged = Vec::new();
            for ins in &block.instructions {
                if let Instruction::Phi { dst, incomings, .. } = ins {
                    let (t, _) = incomings.iter().find(|(_, p)| *p == path.block)?;
                    merged.push((*dst, eval(path, *t)));
                }
            }
            path.env.extend(merged);
            path.block = to;
            self.run(path, block)?;
            match &block.terminator {
                Terminator::Jump(next) => to = *next,
                Terminator::CondJump { cond, then_block, else_block } => {
                    return Some(Stop::Branch { cond: eval(path, *cond), then_block: *then_block, else_block: *else_block })
                }
                Terminator::TailCall { args, .. } if self.header.is_none() => {
                    return Some(Stop::Back(args.iter().map(|a| eval(path, *a)).collect(), path.block))
                }
                _ => return None,
            }
        }
        None
    }

    fn run(&self, path: &mut Path, block: &BasicBlock) -> Option<()> {
        for ins in &block.instructions {
            let (dst, value) = match ins {
                Instruction::Phi { .. } | Instruction::DebugDeclare { .. } => continue,
                Instruction::Const { dst, val: Const::Int(v, _) } => (*dst, Sym::Const(*v)),
                Instruction::Copy { dst, src } => (*dst, eval(path, *src)),
                Instruction::GlobalValGet { dst, slot, ty, immutable } => (*dst, Sym::Global(*slot, ty.clone(), *immutable)),
                Instruction::Coerce { dst, src, from_ty, to_ty } if is_index(from_ty) && is_index(to_ty) => {
                    let v = eval(path, *src);
                    let v = match (from_ty, to_ty) {
                        (Type::Int64, Type::Int32) if matches!(v, Sym::State(_)) => Sym::Narrow(Box::new(v)),
                        (Type::Int64, Type::Int32) => return None,
                        _ => v,
                    };
                    (*dst, v)
                }
                Instruction::Binary { dst, op: BinOp::Add, lhs, rhs, operand_ty, ty } if is_index(operand_ty) && operand_ty == ty => {
                    (*dst, Sym::Add(Box::new(eval(path, *lhs)), Box::new(eval(path, *rhs))))
                }
                Instruction::Binary { dst, op, lhs, rhs, operand_ty, .. }
                    if operand_ty.is_integer() && matches!(op, BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq | BinOp::Eq | BinOp::NotEq) =>
                {
                    (*dst, Sym::Cmp(*op, Box::new(eval(path, *lhs)), Box::new(eval(path, *rhs))))
                }
                Instruction::Unary { dst, op: UnaryOp::Not, operand, .. } => (*dst, Sym::Not(Box::new(eval(path, *operand)))),
                Instruction::Index { dst, object, key, obj_ty: Type::Array(elem), key_ty, result_ty, .. }
                    if elem.is_integer() && **elem == *result_ty && is_index(key_ty) =>
                {
                    let (array, key) = (eval(path, *object), eval(path, *key));
                    path.reads.push((array.clone(), key.clone()));
                    (*dst, Sym::Elem(Box::new(array), Box::new(key), result_ty.clone()))
                }
                Instruction::CallIntrinsic { dst, intrinsic: Intrinsic::Length, args, ret_ty: Type::Int32 } if args.len() == 1 => {
                    (*dst, Sym::Length(Box::new(eval(path, args[0]))))
                }
                _ => return None,
            };
            path.env.insert(dst, value);
        }
        Some(())
    }
}

/// `cond` as a comparison, with any `not`s folded in.
fn comparison(cond: &Sym) -> Option<(BinOp, &Sym, &Sym)> {
    match cond {
        Sym::Cmp(op, l, r) => Some((*op, l, r)),
        Sym::Not(inner) => comparison(inner).map(|(op, l, r)| (negate(op), l, r)),
        _ => None,
    }
}

fn negate(op: BinOp) -> BinOp {
    match op {
        BinOp::Lt => BinOp::GtEq,
        BinOp::LtEq => BinOp::Gt,
        BinOp::Gt => BinOp::LtEq,
        BinOp::GtEq => BinOp::Lt,
        BinOp::Eq => BinOp::NotEq,
        _ => BinOp::Eq,
    }
}

fn mirror(op: BinOp) -> BinOp {
    match op {
        BinOp::Lt => BinOp::Gt,
        BinOp::LtEq => BinOp::GtEq,
        BinOp::Gt => BinOp::Lt,
        BinOp::GtEq => BinOp::LtEq,
        other => other,
    }
}

/// What a match found, in terms of loop state positions.
struct Found {
    counter: usize,
    best: usize,
    array: Sym,
    elem: Type,
    base: Option<Sym>,
    limit: Sym,
    inclusive: bool,
    max: bool,
    last: bool,
    latches: Vec<BlockId>,
}

fn invariant(s: &Sym, counter: usize, best: usize) -> bool {
    match s {
        Sym::State(k) => *k != counter && *k != best,
        Sym::Outside(_) | Sym::Global(..) | Sym::Const(_) => true,
        _ => false,
    }
}

/// Match the loop entered at `entry` whose state has `states` values, the first branch of which is
/// the counter test.
fn match_loop(lp: &Loop, mut start: Path, entry: &BasicBlock, state_of: &[Temp]) -> Option<Found> {
    for (k, t) in state_of.iter().enumerate() {
        start.env.insert(*t, Sym::State(k));
    }
    start.block = entry.id;
    lp.run(&mut start, entry)?;
    let Terminator::CondJump { cond, then_block, else_block } = &entry.terminator else { return None };
    let cond = eval(&start, *cond);
    let (op, l, r) = comparison(&cond)?;

    for (loop_block, loop_on_true) in [(*then_block, true), (*else_block, false)] {
        let mut body = start.clone();
        let Some(Stop::Branch { cond, then_block, else_block }) = lp.walk(&mut body, loop_block) else { continue };
        for (counter_side, limit, op) in [(l, r, op), (r, l, mirror(op))] {
            let Sym::State(counter) = *counter_side.widened() else { continue };
            let inclusive = match if loop_on_true { op } else { negate(op) } {
                BinOp::Lt | BinOp::NotEq => false,
                BinOp::LtEq => true,
                _ => continue,
            };
            let mut taken = body.clone();
            let mut other = body.clone();
            let Some(Stop::Back(on_true, from_true)) = lp.walk(&mut taken, then_block) else { continue };
            let Some(Stop::Back(on_false, from_false)) = lp.walk(&mut other, else_block) else { continue };
            let Some((rel, a, b)) = comparison(&cond) else { continue };
            let (Sym::Elem(array_a, key_a, elem_a), Sym::Elem(array_b, key_b, elem_b)) = (a, b) else { continue };
            if array_a != array_b || elem_a != elem_b {
                continue;
            }
            let (best, key, rel) = match (key_a.as_ref(), key_b.as_ref()) {
                (Sym::State(best), key) if *best != counter => (*best, key, mirror(rel)),
                (key, Sym::State(best)) if *best != counter => (*best, key, rel),
                _ => continue,
            };
            let is_counter = |s: &Sym| *s.widened() == Sym::State(counter);
            let base = match key {
                k if is_counter(k) => None,
                Sym::Add(x, y) if is_counter(y) && invariant(x, counter, best) => Some(x.as_ref().clone()),
                Sym::Add(x, y) if is_counter(x) && invariant(y, counter, best) => Some(y.as_ref().clone()),
                _ => continue,
            };
            let advances = |s: &Sym| {
                matches!(s, Sym::Add(x, y) if (**x == Sym::State(counter) && **y == Sym::Const(1))
                    || (**y == Sym::State(counter) && **x == Sym::Const(1)))
            };
            let unchanged = |state: &[Sym]| {
                state.len() == state_of.len()
                    && state.iter().enumerate().all(|(k, v)| match k {
                        _ if k == counter => advances(v),
                        _ if k == best => true,
                        _ => *v == Sym::State(k),
                    })
            };
            if !unchanged(&on_true) || !unchanged(&on_false) {
                continue;
            }
            let kept = Sym::State(best);
            let rel = if on_true[best] == *key && on_false[best] == kept {
                rel
            } else if on_false[best] == *key && on_true[best] == kept {
                negate(rel)
            } else {
                continue;
            };
            let (max, last) = match rel {
                BinOp::Lt => (false, false),
                BinOp::LtEq => (false, true),
                BinOp::Gt => (true, false),
                BinOp::GtEq => (true, true),
                _ => continue,
            };
            let array = array_a.as_ref().clone();
            if !invariant(&array, counter, best) {
                continue;
            }
            let limit_ok = match limit {
                Sym::Length(of) => **of == array,
                s => invariant(s, counter, best),
            };
            let reads_ok = [&taken, &other].iter().all(|p| {
                p.reads.iter().all(|(a, k)| *a == array && (k == key || *k == kept))
            });
            if !limit_ok || !reads_ok {
                continue;
            }
            return Some(Found {
                counter,
                best,
                array,
                elem: elem_a.clone(),
                base,
                limit: limit.clone(),
                inclusive,
                max,
                last,
                latches: vec![from_true, from_false],
            });
        }
    }
    None
}

fn describe(found: Found, site: Site) -> Option<ArgExtreme> {
    let limit = match &found.limit {
        Sym::Length(_) => Limit::ArrayLength,
        s => Limit::Value(s.source()?),
    };
    let base = match &found.base {
        Some(s) => Some(s.source()?),
        None => None,
    };
    Some(ArgExtreme {
        site,
        array: found.array.source()?,
        elem: found.elem,
        base,
        limit,
        inclusive: found.inclusive,
        max: found.max,
        last: found.last,
    })
}

fn tail_recursive(f: &LinFunction) -> Option<ArgExtreme> {
    if f.is_closure {
        return None;
    }
    let tail_blocks: Vec<BlockId> =
        f.blocks.iter().filter(|b| matches!(b.terminator, Terminator::TailCall { .. })).map(|b| b.id).collect();
    if tail_blocks.is_empty() {
        return None;
    }
    let entry = f.blocks.first()?;
    let lp = Loop { f, header: None };
    let params: Vec<Temp> = f.params.iter().map(|(t, _)| *t).collect();
    let start = Path { env: HashMap::new(), reads: Vec::new(), block: entry.id };
    let found = match_loop(&lp, start, entry, &params)?;
    let index_param = |k: usize| f.params.get(k).is_some_and(|(_, ty)| is_index(ty));
    // Every tail call of the function must be one of the matched loop's.
    if !tail_blocks.iter().all(|b| found.latches.contains(b)) || !index_param(found.counter) || !index_param(found.best) {
        return None;
    }
    // The entry block's own reads happen on the exit path too, where no bound covers them.
    if entry.instructions.iter().any(|i| matches!(i, Instruction::Index { .. })) {
        return None;
    }
    let site = Site::Entry { counter: found.counter, best: found.best };
    describe(found, site)
}

fn inline_loop(f: &LinFunction, header: &BasicBlock) -> Option<ArgExtreme> {
    let phis: Vec<(Temp, &Type, &Vec<(Temp, BlockId)>)> = header
        .instructions
        .iter()
        .filter_map(|i| match i {
            Instruction::Phi { dst, ty, incomings } => Some((*dst, ty, incomings)),
            _ => None,
        })
        .collect();
    if phis.len() != 2 || phis.iter().any(|(_, ty, inc)| !is_index(ty) || inc.len() != 2) {
        return None;
    }
    // The entry block's own reads happen on the exit path too, where no bound covers them.
    if header.instructions.iter().any(|i| matches!(i, Instruction::Index { .. })) {
        return None;
    }
    let lp = Loop { f, header: Some(header) };
    let dsts: Vec<Temp> = phis.iter().map(|(d, _, _)| *d).collect();
    let start = Path { env: HashMap::new(), reads: Vec::new(), block: header.id };
    let found = match_loop(&lp, start, header, &dsts)?;
    let latch = *found.latches.first()?;
    if found.latches.iter().any(|b| *b != latch) {
        return None;
    }
    let init = |k: usize| phis[k].2.iter().find(|(_, p)| *p != latch).copied();
    let (counter_init, pred) = init(found.counter)?;
    let (best_init, best_pred) = init(found.best)?;
    let enters = f.blocks.iter().find(|b| b.id == pred)?;
    if pred != best_pred || !matches!(enters.terminator, Terminator::Jump(to) if to == header.id) {
        return None;
    }
    let site = Site::Preheader {
        pred,
        header: header.id,
        counter_phi: dsts[found.counter],
        best_phi: dsts[found.best],
        counter_init,
        best_init,
    };
    describe(found, site)
}

fn disabled() -> bool {
    static R: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *R.get_or_init(|| std::env::var_os("LIN_NO_ARGMIN").is_some())
}

/// The position searches of every function of `module`.
pub fn find(module: &LinModule) -> HashMap<FuncId, Vec<ArgExtreme>> {
    let mut out = HashMap::new();
    if disabled() {
        return out;
    }
    // A short loop of constant length is unrolled whole, which beats a search.
    let unrolled = crate::unroll_hint::constant_trip_tail_loops(module);
    for f in module.functions.iter().filter(|f| !unrolled.contains(&f.id)) {
        let mut found: Vec<ArgExtreme> = tail_recursive(f).into_iter().collect();
        found.extend(f.blocks.iter().filter_map(|b| inline_loop(f, b)));
        if !found.is_empty() {
            out.insert(f.id, found);
        }
    }
    out
}
