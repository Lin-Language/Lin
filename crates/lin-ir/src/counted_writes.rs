//! The element writes of a loop which the vectoriser can take: at an index which steps by one, to a
//! list the loop does not replace, in a loop with one way out.

use crate::ir::{Instruction, LinFunction, Temp, Terminator};
use crate::unroll_hint::Loop;
use lin_parse::ast::BinOp;
use std::collections::{HashMap, HashSet};

/// The `(list, index)` of each such `IndexSet` of `func`.
pub fn counted_writes(func: &LinFunction) -> HashSet<(Temp, Temp)> {
    let mut writes = HashSet::new();
    let loops = crate::unroll_hint::natural_loops(func);
    if loops.is_empty() {
        return writes;
    }
    let counters = crate::record_prefetch::counters(func);
    let mut defined: Vec<Option<HashMap<Temp, Option<Temp>>>> = loops.iter().map(|_| None).collect();
    for block in &func.blocks {
        let innermost = loops.iter().enumerate().filter(|(_, l)| l.body.contains(&block.id)).min_by_key(|(_, l)| l.body.len());
        let Some((at, l)) = innermost else { continue };
        if !counted(func, l, &counters) {
            continue;
        }
        for instr in &block.instructions {
            let Instruction::IndexSet { object, key, .. } = instr else { continue };
            if !counters.contains(key) {
                continue;
            }
            // What the loop defines, and what each copy it makes is a copy of.
            let defined = defined[at].get_or_insert_with(|| {
                let mut defined = HashMap::new();
                for instr in func.blocks.iter().filter(|b| l.body.contains(&b.id)).flat_map(|b| &b.instructions) {
                    let source = match instr {
                        Instruction::Copy { src, .. } | Instruction::Bind { src, .. } | Instruction::Coerce { src, .. } => Some(*src),
                        _ => None,
                    };
                    for def in crate::liveness::instr_use_def(instr).1 {
                        defined.insert(def, source);
                    }
                }
                defined
            });
            let mut list = *object;
            let mut steps = 0;
            while let Some(&Some(source)) = defined.get(&list) {
                list = source;
                steps += 1;
                if steps > defined.len() {
                    break;
                }
            }
            if !defined.contains_key(&list) {
                writes.insert((*object, *key));
            }
        }
    }
    writes
}

/// Whether the one way out of `l` compares a counter, so that the loop's trips are known before it
/// starts. A way out which depends on an element keeps a loop from being vectorised.
fn counted(func: &LinFunction, l: &Loop, counters: &HashSet<Temp>) -> bool {
    let inside = || func.blocks.iter().filter(|b| l.body.contains(&b.id));
    let mut exits = inside().filter(|b| crate::rc_exact::successors(&b.terminator).iter().any(|next| !l.body.contains(next)));
    let (Some(exit), None) = (exits.next(), exits.next()) else { return false };
    let Terminator::CondJump { cond, .. } = &exit.terminator else { return false };
    inside().flat_map(|b| &b.instructions).any(|i| {
        matches!(i, Instruction::Binary { dst, op: BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq | BinOp::NotEq | BinOp::Eq, lhs, rhs, .. }
            if dst == cond && (counters.contains(lhs) || counters.contains(rhs)))
    })
}
