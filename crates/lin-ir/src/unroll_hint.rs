//! Small tail-recursive loops with a constant trip count (issue #885).
//!
//! A self tail call becomes a loop in codegen. LLVM will not inline such a function into a caller
//! that passes constant arguments (it is a loop, and not small), so a nest of fixed-size loops
//! over a few elements (n-body's pair loop, 10 iterations) stays a counted loop with memory
//! traffic in the body, where the same code written as constant-bound `for` loops is unrolled and
//! held in registers. The hint here is narrow on purpose: a function is chosen only when
//!
//! - it is a plain (non-closure) function that tail-calls itself and is at most [`MAX_INSTRS`]
//!   instructions in total,
//! - some integer parameter is compared with a constant and is only ever passed on unchanged or
//!   advanced by a constant (a counter with a constant bound), and
//! - the module calls it from at most [`MAX_CALL_SITES`] places and every call passes a constant
//!   for each counter that is within [`MAX_TRIP`] of the bound, so after inlining the trip count is
//!   known and small.
//!
//! A thin driver (a few instructions, no loop of its own) whose calls are all to such functions is
//! chosen too, for `alwaysinline` only: once its callees are unrolled it is too big for LLVM to
//! inline on its own, and left as a call it keeps the loop state in memory across the call.
//!
//! A hinted function calls only leaves and other hinted functions, no two of which call each other,
//! and its expanded size stays within [`MAX_EXPANDED`] (`prune`).
//!
//! Codegen then marks the function `alwaysinline` and its back edges `llvm.loop.unroll.full`.
//! Global inliner and unroller thresholds are left alone: raising them regresses unrelated code.
//! `LIN_NO_UNROLL_HINT=1` turns the hint off.

use std::collections::{HashMap, HashSet};

use lin_parse::ast::BinOp;

use crate::ir::*;

/// The largest scan loop, in IR instructions, that is unrolled by [`SCAN_UNROLL`].
pub const MAX_SCAN_INSTRS: usize = 40;
/// The unroll factor of a scan loop.
pub const SCAN_UNROLL: u32 = 4;
/// The largest function, in IR instructions, that is inlined and unrolled.
pub const MAX_INSTRS: usize = 160;
/// The most IR instructions a hinted function's inlined and unrolled body may come to, nested hinted
/// loops and the leaves they call included.
pub const MAX_EXPANDED: usize = 4096;
/// The largest driver function, in IR instructions, that is inlined with the loops it calls.
pub const MAX_DRIVER_INSTRS: usize = 24;
/// The farthest a counter's starting constant may be from the constant it is compared with.
pub const MAX_TRIP: i64 = 16;
/// The most call sites a hinted function may have.
pub const MAX_CALL_SITES: usize = 3;

fn disabled() -> bool {
    static R: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *R.get_or_init(|| std::env::var_os("LIN_NO_UNROLL_HINT").is_some())
}

fn is_int(ty: &lin_check::types::Type) -> bool {
    use lin_check::types::Type::*;
    matches!(ty, Int8 | UInt8 | Int16 | UInt16 | Int32 | UInt32 | Int64 | UInt64)
}

fn const_defs(f: &LinFunction) -> HashMap<Temp, i64> {
    let mut m = HashMap::new();
    for ins in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
        if let Instruction::Const { dst, val: Const::Int(v, _) } = ins {
            m.insert(*dst, *v);
        }
    }
    m
}

/// The parameter positions of `f` that are counters with a constant bound, with that bound.
fn counters(f: &LinFunction) -> Vec<(usize, i64)> {
    let consts = const_defs(f);
    let defs: HashMap<Temp, &Instruction> = f
        .blocks
        .iter()
        .flat_map(|b| b.instructions.iter())
        .filter_map(|i| crate::liveness::instr_use_def(i).1.first().map(|d| (*d, i)))
        .collect();
    let mut compared: HashMap<Temp, i64> = HashMap::new();
    for ins in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
        if let Instruction::Binary { op, lhs, rhs, .. } = ins {
            use BinOp::*;
            if matches!(op, Lt | LtEq | Gt | GtEq | Eq | NotEq) {
                if let Some(c) = consts.get(rhs) {
                    compared.insert(*lhs, *c);
                } else if let Some(c) = consts.get(lhs) {
                    compared.insert(*rhs, *c);
                }
            }
        }
    }
    let advanced_by_const = |arg: Temp, param: Temp| -> bool {
        arg == param
            || matches!(defs.get(&arg), Some(Instruction::Binary { op: BinOp::Add | BinOp::Sub, lhs, rhs, .. })
                if *lhs == param && consts.contains_key(rhs))
    };
    let mut out = Vec::new();
    for (p, (t, ty)) in f.params.iter().enumerate() {
        let Some(&bound) = compared.get(t) else { continue };
        if !is_int(ty) {
            continue;
        }
        let tails_ok = f.blocks.iter().all(|b| match &b.terminator {
            Terminator::TailCall { args, .. } => args.get(p).is_some_and(|a| advanced_by_const(*a, *t)),
            _ => true,
        });
        if tails_ok {
            out.push((p, bound));
        }
    }
    out
}

/// The functions of `module` to inline and fully unroll.
pub fn constant_trip_tail_loops(module: &LinModule) -> HashSet<FuncId> {
    let mut out = HashSet::new();
    let mut trips: HashMap<FuncId, u64> = HashMap::new();
    if disabled() {
        return out;
    }
    let mut sites: HashMap<FuncId, Vec<(&LinFunction, &Vec<Temp>)>> = HashMap::new();
    for f in &module.functions {
        for ins in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
            if let Instruction::Call { callee: CallTarget::Direct(c), args, .. } = ins {
                if *c != f.id {
                    sites.entry(*c).or_default().push((f, args));
                }
            }
        }
    }
    for f in &module.functions {
        let size: usize = f.blocks.iter().map(|b| b.instructions.len() + 1).sum();
        let self_tail = f.blocks.iter().any(|b| matches!(b.terminator, Terminator::TailCall { .. }));
        if f.is_closure || !self_tail || size > MAX_INSTRS {
            continue;
        }
        let cs = counters(f);
        let calls = sites.get(&f.id).map(|v| v.as_slice()).unwrap_or(&[]);
        if cs.is_empty() || calls.is_empty() || calls.len() > MAX_CALL_SITES {
            continue;
        }
        let mut trip = 1u64;
        let all_const = calls.iter().all(|(caller, args)| {
            let consts = const_defs(caller);
            cs.iter().all(|&(p, bound)| {
                let Some(start) = args.get(p).and_then(|a| consts.get(a)) else { return false };
                let dist = bound.abs_diff(*start);
                trip = trip.max(dist);
                dist <= MAX_TRIP as u64
            })
        });
        if all_const {
            out.insert(f.id);
            trips.insert(f.id, trip);
        }
    }
    loop {
        let before = out.len();
        for f in &module.functions {
            if out.contains(&f.id) || f.is_closure {
                continue;
            }
            let size: usize = f.blocks.iter().map(|b| b.instructions.len() + 1).sum();
            let tail = f.blocks.iter().any(|b| matches!(b.terminator, Terminator::TailCall { .. }));
            let mut calls = f.blocks.iter().flat_map(|b| b.instructions.iter()).filter_map(|i| match i {
                Instruction::Call { callee, .. } => Some(callee),
                _ => None,
            }).peekable();
            let has_call = calls.peek().is_some();
            let thin = !tail && size <= MAX_DRIVER_INSTRS && calls.all(|c| matches!(c, CallTarget::Direct(g) if out.contains(g)));
            let n_sites = sites.get(&f.id).map_or(0, |v| v.len());
            if thin && has_call && (1..=MAX_CALL_SITES).contains(&n_sites) {
                out.insert(f.id);
            }
        }
        if out.len() == before {
            break;
        }
    }
    prune(module, &mut out, &trips);
    out
}

fn size_of(f: &LinFunction) -> usize {
    f.blocks.iter().map(|b| b.instructions.len() + 1).sum()
}

/// A function with no call to a function of this module and no loop of its own (a call to a symbol
/// defined elsewhere, an imported function, cannot lead back to it): inlining it adds its body once and nothing else.
fn is_leaf(module: &LinModule, f: &LinFunction) -> bool {
    !f.blocks.iter().any(|b| matches!(b.terminator, Terminator::TailCall { .. }))
        && !f.blocks.iter().flat_map(|b| b.instructions.iter()).any(|i| match i {
            Instruction::Call { callee: CallTarget::Named(n), .. } => module.functions.iter().any(|g| g.name.as_deref() == Some(n.as_str())),
            Instruction::Call { .. } => true,
            _ => false,
        })
}

/// Drop every hinted function that is not safe to mark `alwaysinline`: one that calls anything but a
/// leaf or another hinted function (inlining a function that can reach itself is an LLVM error), one on a
/// call cycle, and one whose inlined, unrolled body would exceed [`MAX_EXPANDED`] IR instructions. The
/// cost of a loop is its trip count times its own size plus its callees', a leaf callee counting its size
/// once per call. Removing a function can disqualify its callers, so this runs to a fixed point.
fn prune(module: &LinModule, out: &mut HashSet<FuncId>, trips: &HashMap<FuncId, u64>) {
    loop {
        let mut cost: HashMap<FuncId, Option<usize>> = HashMap::new();
        fn visit(
            module: &LinModule,
            id: FuncId,
            out: &HashSet<FuncId>,
            trips: &HashMap<FuncId, u64>,
            cost: &mut HashMap<FuncId, Option<usize>>,
            visiting: &mut HashSet<FuncId>,
        ) -> Option<usize> {
            if let Some(c) = cost.get(&id) {
                return *c;
            }
            if !visiting.insert(id) {
                return None;
            }
            let f = module.function(id)?;
            let mut total = size_of(f);
            let mut ok = true;
            for ins in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
                let Instruction::Call { callee, .. } = ins else { continue };
                let target = match callee {
                    CallTarget::Direct(g) => match module.function(*g) {
                        Some(gf) => Some(gf),
                        None => {
                            ok = false;
                            break;
                        }
                    },
                    CallTarget::Named(n) => module.functions.iter().find(|g| g.name.as_deref() == Some(n.as_str())),
                    CallTarget::Indirect(_) => {
                        ok = false;
                        break;
                    }
                };
                let c = match target {
                    None => Some(1),
                    Some(gf) if out.contains(&gf.id) => visit(module, gf.id, out, trips, cost, visiting),
                    Some(gf) if is_leaf(module, gf) => Some(size_of(gf)),
                    Some(_) => None,
                };
                match c {
                    Some(c) => total = total.saturating_add(c),
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            visiting.remove(&id);
            let result = ok.then(|| total.saturating_mul(trips.get(&id).copied().unwrap_or(1) as usize));
            cost.insert(id, result);
            result
        }
        let mut ids: Vec<FuncId> = out.iter().copied().collect();
        ids.sort_by_key(|f| f.0);
        let mut bad = Vec::new();
        for id in ids {
            let c = visit(module, id, out, trips, &mut cost, &mut HashSet::new());
            if c.is_none_or(|c| c > MAX_EXPANDED) {
                bad.push(id);
            }
        }
        if bad.is_empty() {
            return;
        }
        for id in bad {
            out.remove(&id);
        }
    }
}

/// The self-tail-recursive functions whose loop is a scan over flat scalar arrays: small, reading
/// at least one flat scalar array, and made only of arithmetic, comparisons, global reads and
/// those reads (no call, allocation, store or reference counting, so nothing in the body can change
/// an array). Their trip count is a runtime value, so they get a partial unroll of [`SCAN_UNROLL`] rather
/// than the full unroll above; the loop is otherwise left to LLVM's own heuristics, which unroll
/// nothing without a hint on this target.
pub fn scan_tail_loops(module: &LinModule) -> HashSet<FuncId> {
    let mut out = HashSet::new();
    if scan_disabled() {
        return out;
    }
    for f in &module.functions {
        let tail = f.blocks.iter().any(|b| matches!(b.terminator, Terminator::TailCall { .. }));
        if f.is_closure || !tail || size_of(f) > MAX_SCAN_INSTRS {
            continue;
        }
        let mut reads_array = false;
        let pure = f.blocks.iter().flat_map(|b| b.instructions.iter()).all(|i| match i {
            Instruction::Const { .. }
            | Instruction::Copy { .. }
            | Instruction::Phi { .. }
            | Instruction::Unary { .. }
            | Instruction::Binary { .. }
            | Instruction::GlobalValGet { .. }
            | Instruction::DebugDeclare { .. } => true,
            Instruction::Index { obj_ty: lin_check::types::Type::Array(elem), .. } if elem.is_flat_scalar() => {
                reads_array = true;
                true
            }
            _ => false,
        });
        if pure && reads_array {
            out.insert(f.id);
        }
    }
    out
}

fn scan_disabled() -> bool {
    static R: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *R.get_or_init(|| std::env::var_os("LIN_NO_SCAN_UNROLL").is_some())
}

/// Constant-trip counted loops of the `range` combinators, in one module.
#[derive(Default)]
pub struct RangeLoops {
    /// The back edges to unroll fully: the blocks of each function that jump back to such a loop's header.
    pub latches: HashMap<FuncId, HashSet<BlockId>>,
    /// Functions to inline: every loop they have is in `latches`, and they are only worth unrolling in
    /// their caller (too big for LLVM to inline once unrolled, like the thin drivers above).
    pub inline: HashSet<FuncId>,
}

/// `range(a, b).for(…)` and `.reduce(…)` over small constant bounds, such as a fixed pair loop
/// `range(0, 4).for(i => range(i + 1, 5).for(…))`. LLVM leaves a nest like that looped: the inner bound
/// only becomes constant once the outer loop is unrolled, which it does not do unasked.
///
/// A loop is chosen when both bounds are constants or counters of an enclosing chosen loop plus a
/// constant, it runs at most [`MAX_TRIP`] times, and its body is arithmetic, flat scalar array reads and
/// writes, imported functions and calls to leaves made of the same (so a body that builds values, such
/// as a one-time setup loop pushing records, is not copied). A nest expanding past
/// [`MAX_EXPANDED`] instructions is left alone.
pub fn constant_trip_range_loops(module: &LinModule) -> RangeLoops {
    let mut out = RangeLoops::default();
    if disabled() {
        return out;
    }
    let calls_to = |f: &LinFunction| {
        module
            .functions
            .iter()
            .flat_map(|g| g.blocks.iter())
            .flat_map(|b| b.instructions.iter())
            .filter(|i| match i {
                Instruction::Call { callee: CallTarget::Direct(c), .. } => *c == f.id,
                Instruction::Call { callee: CallTarget::Named(n), .. } => f.name.as_deref() == Some(n.as_str()),
                _ => false,
            })
            .count()
    };
    for f in &module.functions {
        let loops = natural_loops(f);
        if loops.is_empty() {
            continue;
        }
        let Some(chosen) = small_counted_loops(module, f, &loops) else { continue };
        if chosen.is_empty() {
            continue;
        }
        let all = chosen.len() == loops.len();
        out.latches.insert(f.id, chosen.iter().map(|l| l.latch).collect());
        let inlinable = all
            && !f.is_closure
            && f.name.as_deref() != Some("main")
            && f.blocks.iter().flat_map(|b| b.instructions.iter()).all(|i| !matches!(i, Instruction::Call { .. }) || leaf_call_size(module, i).is_some())
            && !f.blocks.iter().any(|b| matches!(b.terminator, Terminator::TailCall { .. }))
            && (1..=MAX_CALL_SITES).contains(&calls_to(f));
        if inlinable {
            out.inline.insert(f.id);
        }
    }
    out
}

pub(crate) struct Loop {
    pub(crate) header: BlockId,
    pub(crate) latch: BlockId,
    pub(crate) body: HashSet<BlockId>,
}

/// One loop per back edge of `f`.
pub(crate) fn natural_loops(f: &LinFunction) -> Vec<Loop> {
    let successors: HashMap<BlockId, Vec<BlockId>> = f
        .blocks
        .iter()
        .map(|b| {
            let next = match &b.terminator {
                Terminator::Jump(t) => vec![*t],
                Terminator::CondJump { then_block, else_block, .. } => vec![*then_block, *else_block],
                Terminator::Switch { cases, default, .. } => cases.iter().map(|c| c.1).chain([*default]).collect(),
                Terminator::Return(_) | Terminator::TailCall { .. } | Terminator::Unreachable => vec![],
            };
            (b.id, next)
        })
        .collect();
    let mut predecessors: HashMap<BlockId, Vec<BlockId>> = HashMap::new();
    for (from, next) in &successors {
        for to in next {
            predecessors.entry(*to).or_default().push(*from);
        }
    }
    let Some(entry) = f.blocks.first().map(|b| b.id) else { return Vec::new() };
    // Depth-first search: an edge to a block still on the stack is a back edge.
    let mut on_stack = HashSet::from([entry]);
    let mut seen = HashSet::from([entry]);
    let mut stack = vec![(entry, 0usize)];
    let mut back_edges = Vec::new();
    while let Some((block, k)) = stack.pop() {
        let Some(&next) = successors.get(&block).and_then(|s| s.get(k)) else {
            on_stack.remove(&block);
            continue;
        };
        stack.push((block, k + 1));
        if on_stack.contains(&next) {
            back_edges.push((block, next));
        } else if seen.insert(next) {
            on_stack.insert(next);
            stack.push((next, 0));
        }
    }
    back_edges
        .into_iter()
        .map(|(latch, header)| {
            let mut body = HashSet::from([header]);
            let mut todo = vec![latch];
            while let Some(b) = todo.pop() {
                if body.insert(b) {
                    todo.extend(predecessors.get(&b).into_iter().flatten().copied());
                }
            }
            Loop { header, latch, body }
        })
        .collect()
}

/// The size of the leaf `call` runs, `None` when it is not a call to a leaf or an imported function.
fn leaf_call_size(module: &LinModule, call: &Instruction) -> Option<usize> {
    let Instruction::Call { callee, .. } = call else { return None };
    let target = match callee {
        CallTarget::Direct(g) => Some(module.function(*g)?),
        CallTarget::Named(n) => module.functions.iter().find(|g| g.name.as_deref() == Some(n.as_str())),
        CallTarget::Indirect(_) => return None,
    };
    match target {
        None => Some(1),
        Some(g) => {
            let plain = || g.blocks.iter().flat_map(|b| b.instructions.iter()).all(|i| !matches!(i, Instruction::Call { .. }) && unrolled_size(module, i).is_some());
            (is_leaf(module, g) && plain()).then(|| size_of(g))
        }
    }
}

/// The instructions `i` expands to in an unrolled body, `None` when a body holding it is not unrolled.
fn unrolled_size(module: &LinModule, i: &Instruction) -> Option<usize> {
    use lin_check::types::Type;
    let flat_list = |ty: &Type| matches!(ty, Type::Array(e) if e.is_flat_scalar());
    match i {
        Instruction::Const { .. }
        | Instruction::Copy { .. }
        | Instruction::Phi { .. }
        | Instruction::Unary { .. }
        | Instruction::Binary { .. }
        | Instruction::Coerce { .. }
        | Instruction::GlobalValGet { .. }
        | Instruction::GlobalValSet { .. }
        | Instruction::Retain { .. }
        | Instruction::Release { .. }
        | Instruction::DebugDeclare { .. } => Some(1),
        Instruction::Index { obj_ty, .. } | Instruction::IndexSet { obj_ty, .. } => flat_list(obj_ty).then_some(1),
        Instruction::Call { .. } => leaf_call_size(module, i),
        _ => None,
    }
}

/// The loops of `f` to unroll, or `None` when the nests among them come to too much code.
fn small_counted_loops<'a>(module: &LinModule, f: &LinFunction, loops: &'a [Loop]) -> Option<Vec<&'a Loop>> {
    let defs: HashMap<Temp, &Instruction> = f
        .blocks
        .iter()
        .flat_map(|b| b.instructions.iter())
        .filter_map(|i| crate::liveness::instr_use_def(i).1.first().map(|d| (*d, i)))
        .collect();
    let mut order: Vec<&Loop> = loops.iter().collect();
    // Outer loops first, so a counter is ranged before a bound that uses it.
    order.sort_by_key(|l| (std::cmp::Reverse(l.body.len()), l.header.0));
    let mut counters: HashMap<Temp, (i64, i64)> = HashMap::new();
    let mut trips: HashMap<BlockId, usize> = HashMap::new();
    for l in &order {
        let Some(header) = f.blocks.iter().find(|b| b.id == l.header) else { continue };
        let Terminator::CondJump { cond, .. } = header.terminator else { continue };
        let Some(Instruction::Binary { op: BinOp::Lt, lhs: counter, rhs: end, .. }) = defs.get(&cond) else { continue };
        let Some(Instruction::Phi { incomings, .. }) = defs.get(counter) else { continue };
        let [(a, a_from), (b, b_from)] = incomings.as_slice() else { continue };
        let (start, next) = if *a_from == l.latch { (b, a) } else if *b_from == l.latch { (a, b) } else { continue };
        let by_one = matches!(defs.get(next), Some(Instruction::Binary { op: BinOp::Add, lhs, rhs, .. })
            if lhs == counter && matches!(defs.get(rhs), Some(Instruction::Const { val: Const::Int(1, _), .. })));
        let (Some(start), Some(end)) = (interval(*start, &defs, &counters, 0), interval(*end, &defs, &counters, 0)) else {
            continue;
        };
        let trip = end.1.saturating_sub(start.0);
        if by_one && (1..=MAX_TRIP).contains(&trip) {
            counters.insert(*counter, (start.0, end.1 - 1));
            trips.insert(l.header, trip as usize);
        }
    }
    // Innermost first: a loop is chosen only if every loop inside it is.
    let mut expanded: HashMap<BlockId, usize> = HashMap::new();
    let mut chosen = Vec::new();
    for l in order.iter().rev() {
        let Some(&trip) = trips.get(&l.header) else { continue };
        let inner: Vec<&&Loop> = order.iter().filter(|m| m.header != l.header && l.body.contains(&m.header)).collect();
        if inner.iter().any(|m| !expanded.contains_key(&m.header)) {
            continue;
        }
        // The loops directly inside `l`, whose expansion already counts those inside them.
        let direct: Vec<&&&Loop> = inner
            .iter()
            .filter(|m| !inner.iter().any(|o| o.header != m.header && o.body.contains(&m.header)))
            .collect();
        let own: Option<usize> = f
            .blocks
            .iter()
            .filter(|b| l.body.contains(&b.id) && !direct.iter().any(|m| m.body.contains(&b.id)))
            .flat_map(|b| b.instructions.iter())
            .map(|i| unrolled_size(module, i))
            .sum();
        let Some(own) = own else { continue };
        let total = trip.saturating_mul(own.saturating_add(direct.iter().map(|m| expanded[&m.header]).sum()));
        if total > MAX_EXPANDED {
            return None;
        }
        expanded.insert(l.header, total);
        chosen.push(*l);
    }
    let outermost: usize = chosen
        .iter()
        .filter(|l| !chosen.iter().any(|o| o.header != l.header && o.body.contains(&l.header)))
        .map(|l| expanded[&l.header])
        .sum();
    (outermost <= MAX_EXPANDED).then_some(chosen)
}

/// The least and greatest value of the integer `t`, from constants and ranged loop counters.
fn interval(t: Temp, defs: &HashMap<Temp, &Instruction>, counters: &HashMap<Temp, (i64, i64)>, depth: u8) -> Option<(i64, i64)> {
    if let Some(range) = counters.get(&t) {
        return Some(*range);
    }
    if depth > 8 {
        return None;
    }
    let of = |t: Temp| interval(t, defs, counters, depth + 1);
    match defs.get(&t)? {
        Instruction::Const { val: Const::Int(v, _), .. } => Some((*v, *v)),
        Instruction::Copy { src, .. } => of(*src),
        Instruction::Coerce { src, from_ty, to_ty, .. } if is_int(from_ty) && is_int(to_ty) => of(*src),
        Instruction::Binary { op, lhs, rhs, .. } => {
            let (a, b) = (of(*lhs)?, of(*rhs)?);
            match op {
                BinOp::Add => Some((a.0.checked_add(b.0)?, a.1.checked_add(b.1)?)),
                BinOp::Sub => Some((a.0.checked_sub(b.1)?, a.1.checked_sub(b.0)?)),
                _ => None,
            }
        }
        _ => None,
    }
}
