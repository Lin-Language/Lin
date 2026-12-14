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
//! Codegen then marks the function `alwaysinline` and its back edges `llvm.loop.unroll.full`.
//! Global inliner and unroller thresholds are left alone: raising them regresses unrelated code.
//! `LIN_NO_UNROLL_HINT=1` turns the hint off.

use std::collections::{HashMap, HashSet};

use lin_parse::ast::BinOp;

use crate::ir::*;

/// The largest function, in IR instructions, that is inlined and unrolled.
pub const MAX_INSTRS: usize = 160;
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
        let all_const = calls.iter().all(|(caller, args)| {
            let consts = const_defs(caller);
            cs.iter().all(|&(p, bound)| {
                args.get(p).and_then(|a| consts.get(a)).is_some_and(|start| (bound - start).abs() <= MAX_TRIP)
            })
        });
        if all_const {
            out.insert(f.id);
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
            return out;
        }
    }
}
