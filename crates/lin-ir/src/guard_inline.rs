//! A guard is a small function which tests something and either returns at once or hands over to a
//! worker: `if position < reached[key] then append(...) else size`. LLVM inlines bottom-up, so a
//! worker with one caller goes into the guard first, the guard is then too big to inline, and every
//! early return pays for a call that saves the worker's registers. Codegen inlines such a guard into
//! its callers before that happens, which leaves LLVM to judge the worker at each of those places.

use std::collections::{HashMap, HashSet};

use crate::ir::*;

/// The largest guard, in IR instructions. A worker is larger: one as small as a guard can be
/// inlined into it and leave it small.
const MAX_GUARD_INSTRS: usize = 24;

fn size(f: &LinFunction) -> usize {
    f.blocks.iter().map(|b| b.instructions.len()).sum()
}

fn successors(t: &Terminator) -> Vec<BlockId> {
    match t {
        Terminator::Jump(to) => vec![*to],
        Terminator::CondJump { then_block, else_block, .. } => vec![*then_block, *else_block],
        Terminator::Switch { cases, default, .. } => cases.iter().map(|c| c.1).chain([*default]).collect(),
        Terminator::Return(_) | Terminator::TailCall { .. } | Terminator::Unreachable => vec![],
    }
}

/// Whether a block reachable from `from` without passing through `avoid` satisfies `found`.
fn reaches(f: &LinFunction, from: BlockId, avoid: Option<BlockId>, found: impl Fn(&BasicBlock) -> bool) -> bool {
    let blocks: HashMap<BlockId, &BasicBlock> = f.blocks.iter().map(|b| (b.id, b)).collect();
    let mut seen = HashSet::new();
    let mut todo = vec![from];
    while let Some(id) = todo.pop() {
        if Some(id) == avoid || !seen.insert(id) {
            continue;
        }
        let Some(block) = blocks.get(&id) else { continue };
        if found(block) {
            return true;
        }
        todo.extend(successors(&block.terminator));
    }
    false
}

fn has_loop(f: &LinFunction) -> bool {
    f.blocks.iter().any(|b| {
        matches!(b.terminator, Terminator::TailCall { .. })
            || successors(&b.terminator).into_iter().any(|next| reaches(f, next, None, |to| to.id == b.id))
    })
}

fn callee(by_name: &HashMap<&str, FuncId>, instr: &Instruction) -> Option<FuncId> {
    match instr {
        Instruction::Call { callee: CallTarget::Direct(id), .. } => Some(*id),
        Instruction::Call { callee: CallTarget::Named(name), .. } => by_name.get(name.as_str()).copied(),
        _ => None,
    }
}

/// The worker `f` guards: `f` is small, has one call, and can return without making it.
fn guarded(by_name: &HashMap<&str, FuncId>, f: &LinFunction) -> Option<FuncId> {
    if f.is_closure || f.name.as_deref() == Some("main") || size(f) > MAX_GUARD_INSTRS || has_loop(f) {
        return None;
    }
    let entry = f.blocks.first()?;
    if !matches!(entry.terminator, Terminator::CondJump { .. }) {
        return None;
    }
    let mut calls = f.blocks.iter().flat_map(|b| {
        b.instructions.iter().filter(|i| matches!(i, Instruction::Call { .. })).map(move |i| (b.id, i))
    });
    let (block, call) = calls.next()?;
    if calls.next().is_some() || block == entry.id {
        return None;
    }
    let returns_early = reaches(f, entry.id, Some(block), |b| matches!(b.terminator, Terminator::Return(_)));
    returns_early.then(|| callee(by_name, call)).flatten().filter(|g| *g != f.id)
}

/// Each guard of a large function with a loop of its own that nothing else calls, with that worker.
/// A smaller worker, or one without a loop, leaves its guard small once it is inside.
pub fn guards(module: &LinModule) -> HashMap<FuncId, FuncId> {
    let by_name: HashMap<&str, FuncId> =
        module.functions.iter().filter_map(|f| Some((f.name.as_deref()?, f.id))).collect();
    let mut calls: HashMap<FuncId, usize> = HashMap::new();
    for instr in module.functions.iter().flat_map(|f| &f.blocks).flat_map(|b| &b.instructions) {
        if let Some(id) = callee(&by_name, instr) {
            *calls.entry(id).or_default() += 1;
        }
    }
    module
        .functions
        .iter()
        .filter_map(|f| Some((f.id, guarded(&by_name, f)?)))
        .filter(|(_, g)| calls.get(g) == Some(&1))
        .filter(|(_, g)| module.function(*g).is_some_and(|g| !g.is_closure && size(g) > MAX_GUARD_INSTRS && has_loop(g)))
        .collect()
}
