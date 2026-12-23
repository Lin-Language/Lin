//! Unrolling of small self-recursive functions (PERFORMANCE.md § Recursion unrolling).
//!
//! `f`'s calls to itself are pointed at a copy of `f`, whose calls are pointed at a further copy, the last of which
//! calls `f`. The copies are marked always-inline, so one call of `f` does several levels of the recursion, and
//! LLVM can merge the identical calls that then meet (`fib(n - 3)` from two branches). The calls made, their order
//! and their faults are unchanged.
//!
//! Runs on the final IR: a copy is exact, so it needs no analysis of its own.

use std::collections::HashSet;

use crate::ir::*;

/// Functions with more instructions than this are not unrolled.
const INSTRUCTION_CAP: usize = 40;
/// Functions unrolled per module.
const MODULE_CAP: usize = 64;

fn self_calls(f: &LinFunction, id: FuncId) -> usize {
    f.blocks
        .iter()
        .flat_map(|b| &b.instructions)
        .filter(|i| matches!(i, Instruction::Call { callee: CallTarget::Direct(c), .. } if *c == id))
        .count()
}

/// Copies to chain after `f`, or 0 to leave it alone.
fn levels(f: &LinFunction) -> usize {
    // A destination-passing entry is known to codegen by its name, which a copy cannot take.
    if f.name.as_deref().is_some_and(crate::dps::is_dps_name)
        || f.is_closure
        || f.blocks.iter().any(|b| matches!(b.terminator, Terminator::TailCall { .. })) {
        return 0;
    }
    let instructions = f.blocks.iter().flat_map(|b| &b.instructions);
    if instructions.clone().count() > INSTRUCTION_CAP
        || instructions.clone().any(|i| matches!(i, Instruction::MakeClosure { .. }))
    {
        return 0;
    }
    // The copies grow as the call count to the power of the depth.
    match self_calls(f, f.id) {
        1 | 2 => 2,
        3 => 1,
        _ => 0,
    }
}

fn retarget(f: &mut LinFunction, from: FuncId, to: FuncId) {
    for ins in f.blocks.iter_mut().flat_map(|b| &mut b.instructions) {
        if let Instruction::Call { callee: CallTarget::Direct(c), .. } = ins {
            if *c == from {
                *c = to;
            }
        }
    }
}

/// Unrolls the eligible functions of `module` and returns the copies, which must be inlined.
pub fn run(module: &mut LinModule) -> HashSet<FuncId> {
    let mut inline = HashSet::new();
    if std::env::var_os("LIN_NO_SELF_UNROLL").is_some() {
        return inline;
    }
    let mut next = module.functions.iter().map(|f| f.id.0 + 1).max().unwrap_or(0);
    let candidates: Vec<(usize, usize)> = module
        .functions
        .iter()
        .enumerate()
        .filter(|(_, f)| !module.default_descriptors.contains_key(&f.id))
        .map(|(i, f)| (i, levels(f)))
        .filter(|(_, n)| *n > 0)
        .take(MODULE_CAP)
        .collect();
    for (at, depth) in candidates {
        let original = module.functions[at].clone();
        let mut ids: Vec<FuncId> = vec![original.id];
        for _ in 0..depth {
            ids.push(FuncId(next));
            next += 1;
        }
        for level in 1..=depth {
            let mut copy = original.clone();
            copy.id = ids[level];
            copy.name = None;
            retarget(&mut copy, original.id, ids[(level + 1) % ids.len()]);
            inline.insert(copy.id);
            module.functions.push(copy);
        }
        retarget(&mut module.functions[at], original.id, ids[1]);
    }
    inline
}
