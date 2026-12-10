//! Get-set map fusion pass.
//!
//! Identifies an `Index` on `{ String: T }` (T a flat scalar) whose key temp is later written back
//! by an `IndexSet` of the same key to the same map, and marks the `Index` dst in
//! `func.getset_fuse`. Codegen then emits ONE find-or-insert probe (`lin_map_upsert_slot_bytes` for a
//! substring-fused key, `lin_map_upsert_slot` for a plain `String` key) at the Index and writes the
//! new value straight through the returned slot at each matching `IndexSet`.
//!
//! # Soundness contract
//!
//! An `Index { dst: cur, object: m, key: k }` is eligible when:
//!   1. `k` is a substring-fused byte key, or the Index's key type is a plain `String`.
//!   2. `m` is a `GlobalValGet` of slot S (the same mutable `var` / `val`).
//!   3. EVERY control-flow path from the Index reaches an `IndexSet { key: k }` on slot S before
//!      the function exits, and before any call, `GlobalValSet` of S, other `IndexSet` on S, or a
//!      cycle back to the Index. (A path that left without setting would leave a fresh zero-valued
//!      entry in the map; a call could grow the map and dangle the held slot pointer.)
//!   4. Those `IndexSet`s are the ONLY `IndexSet`s on key temp `k` in the function, and each is
//!      dominated by the Index (the slot pointer is defined at the Index).
//!   5. At most one Index per key temp is fused.
//!   6. The map value type is a flat scalar (Int/UInt/Float, no RC).
//!
//! `cur` is a stack copy of the old value, so it may be used anywhere after the Index.
//!
//! Gate: `LIN_NO_GETSET_FUSE=1` disables the pass.

use crate::ir::*;
use lin_check::types::Type;
use std::collections::{HashMap, HashSet};

pub fn run(module: &mut LinModule) {
    if std::env::var("LIN_NO_GETSET_FUSE").is_ok() {
        return;
    }
    for func in &mut module.functions {
        run_fn(func);
    }
}

fn run_fn(func: &mut LinFunction) {
    let n = func.blocks.len();

    // Map from temp → GlobalValGet slot (for temps that are direct GlobalValGet results).
    let mut gvg_slot: HashMap<Temp, usize> = HashMap::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            if let Instruction::GlobalValGet { dst, slot, .. } = instr {
                gvg_slot.insert(*dst, *slot);
            }
        }
    }
    if gvg_slot.is_empty() {
        return;
    }

    let succs: Vec<Vec<usize>> = (0..n).map(|b| block_succs(b, &func.blocks)).collect();

    // Every IndexSet by key temp, so a candidate can prove it owns all of them.
    let mut sets_by_key: HashMap<Temp, Vec<(usize, usize)>> = HashMap::new();
    for (bi, block) in func.blocks.iter().enumerate() {
        for (ii, instr) in block.instructions.iter().enumerate() {
            if let Instruction::IndexSet { key, .. } = instr {
                sets_by_key.entry(*key).or_default().push((bi, ii));
            }
        }
    }

    let mut fused_keys: HashSet<Temp> = HashSet::new();
    let mut fused: Vec<Temp> = Vec::new();

    for bi in 0..n {
        for ii in 0..func.blocks[bi].instructions.len() {
            let (cur, m, k) = match &func.blocks[bi].instructions[ii] {
                Instruction::Index { dst, object, key, obj_ty, key_ty, .. } => {
                    let byte_key = func.substr_fuse.contains_key(key);
                    if !byte_key && !matches!(key_ty, Type::Str) { continue; }
                    if !is_flat_scalar_map(obj_ty) { continue; }
                    (*dst, *object, *key)
                }
                _ => continue,
            };
            if fused_keys.contains(&k) { continue; }
            let slot_s = match gvg_slot.get(&m) {
                Some(&s) => s,
                None => continue,
            };

            // Every path from the Index must reach an IndexSet on (slot_s, k) before the function
            // returns, with no call, no other write to the map and no loop back to the Index in between.
            let mut reached: HashSet<(usize, usize)> = HashSet::new();
            let mut in_progress: HashSet<usize> = HashSet::new();
            let mut done: HashSet<usize> = HashSet::new();
            in_progress.insert(bi);
            let ok = paths_reach_set(
                func, &succs, &gvg_slot, slot_s, k, bi, ii + 1,
                &mut in_progress, &mut done, &mut reached,
            );
            if !ok || reached.is_empty() { continue; }

            // Each IndexSet on this key temp anywhere in the function must be one of those targets
            // (a stray one would be fused against a slot pointer that does not dominate it).
            let strays = sets_by_key.get(&k).map(|v| v.iter().any(|loc| !reached.contains(loc))).unwrap_or(false);
            if strays { continue; }

            // Every target must be dominated by the Index: no path from the entry block reaches a
            // target without passing through the Index block.
            let mut seen = vec![false; n];
            let mut wl = vec![0usize];
            seen[0] = true;
            let mut dominated = true;
            while let Some(b) = wl.pop() {
                if b == bi { continue; }
                if reached.iter().any(|&(rb, _)| rb == b) { dominated = false; break; }
                for &s in &succs[b] {
                    if !seen[s] { seen[s] = true; wl.push(s); }
                }
            }
            if !dominated { continue; }

            fused_keys.insert(k);
            fused.push(cur);
        }
    }
    func.getset_fuse.extend(fused);
}

/// True when every control-flow path leaving `(block, start)` reaches an `IndexSet` of `key` on map
/// slot `slot_s` without passing a hazard (`check_map_write`), a function exit, or a cycle. The
/// `IndexSet`s that end each path are collected in `reached`.
#[allow(clippy::too_many_arguments)]
fn paths_reach_set(
    func: &LinFunction,
    succs: &[Vec<usize>],
    gvg_slot: &HashMap<Temp, usize>,
    slot_s: usize,
    key: Temp,
    block: usize,
    start: usize,
    in_progress: &mut HashSet<usize>,
    done: &mut HashSet<usize>,
    reached: &mut HashSet<(usize, usize)>,
) -> bool {
    let instrs = &func.blocks[block].instructions;
    for pos in start..instrs.len() {
        if let Instruction::IndexSet { key: k2, object: m2, obj_ty, .. } = &instrs[pos] {
            if *k2 == key && gvg_slot.get(m2).copied() == Some(slot_s) && is_flat_scalar_map(obj_ty) {
                reached.insert((block, pos));
                return true;
            }
        }
        if check_map_write(slot_s, &instrs[pos], gvg_slot) {
            return false;
        }
    }
    if succs[block].is_empty() {
        return false;
    }
    for &s in &succs[block] {
        if done.contains(&s) { continue; }
        if in_progress.contains(&s) { return false; }
        in_progress.insert(s);
        let ok = paths_reach_set(func, succs, gvg_slot, slot_s, key, s, 0, in_progress, done, reached);
        in_progress.remove(&s);
        if !ok { return false; }
        done.insert(s);
    }
    true
}

/// Returns true if `instr` could invalidate the held upsert slot pointer across the
/// get→set window: a write to slot_s (GlobalValSet), an IndexSet on slot_s, OR ANY CALL.
///
/// The Call guard is load-bearing for SOUNDNESS: the fused codegen holds the raw slot
/// pointer returned by `lin_map_upsert_slot_bytes` (obtained at the get) and writes through
/// it at the set. A call in the window that inserts into the SAME map can trigger a
/// SwissTable grow → the slots array is reallocated and freed → the held pointer dangles
/// (use-after-free at the set). A callee can reach the map via the global slot even when
/// it is not visible as an IndexSet in this function's CFG, so we cannot prove a call is
/// map-free here. Conservatively disqualify the fusion whenever the window contains a call.
/// (knucleotide's window is pure null-check + i64 add, so it still fuses.)
fn check_map_write(slot_s: usize, instr: &Instruction, gvg_slot: &HashMap<Temp, usize>) -> bool {
    match instr {
        Instruction::GlobalValSet { slot, .. } => *slot == slot_s,
        Instruction::IndexSet { object: m2, .. } => {
            gvg_slot.get(m2).copied() == Some(slot_s)
        }
        // Any call may grow/reallocate the map (directly or transitively) → dangling slot.
        Instruction::Call { .. } | Instruction::CallIntrinsic { .. } => true,
        _ => false,
    }
}

/// Returns the direct successors of block `b`.
fn block_succs(b: usize, blocks: &[BasicBlock]) -> Vec<usize> {
    match &blocks[b].terminator {
        Terminator::Jump(id) => vec![id.0 as usize],
        Terminator::CondJump { then_block, else_block, .. } => vec![then_block.0 as usize, else_block.0 as usize],
        Terminator::Switch { cases, default, .. } => {
            let mut v: Vec<usize> = cases.iter().map(|(_, id)| id.0 as usize).collect();
            v.push(default.0 as usize);
            v.dedup();
            v
        }
        _ => vec![],
    }
}

/// True when `ty` is a `{ String: T }` map where T is a flat scalar.
fn is_flat_scalar_map(ty: &Type) -> bool {
    match ty {
        Type::Map { key, value, .. } => key.is_string_ish() && is_flat_scalar_type(value),
        Type::Union(members) => members.iter().any(|m| matches!(m,
            Type::Map { key, value, .. } if key.is_string_ish() && is_flat_scalar_type(value)
        )),
        _ => false,
    }
}

fn is_flat_scalar_type(ty: &Type) -> bool {
    matches!(ty,
        Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 |
        Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::UInt64 |
        Type::Float32 | Type::Float64
    )
}
