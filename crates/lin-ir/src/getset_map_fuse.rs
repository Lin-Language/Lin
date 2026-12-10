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
    let mut gvg_def: HashMap<Temp, (usize, usize)> = HashMap::new();
    for (bi, block) in func.blocks.iter().enumerate() {
        for (ii, instr) in block.instructions.iter().enumerate() {
            if let Instruction::GlobalValGet { dst, slot, .. } = instr {
                gvg_slot.insert(*dst, *slot);
                gvg_def.insert(*dst, (bi, ii));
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

            // `m` must be a fresh load of the slot in this block with nothing that could reassign the
            // slot or grow the map between that load and the Index (the key expression is evaluated
            // after the object load).
            let def_ok = match gvg_def.get(&m) {
                Some(&(db, di)) if db == bi && di < ii => {
                    !func.blocks[bi].instructions[di + 1..ii].iter().any(|i| check_map_write(slot_s, i, &gvg_slot))
                }
                _ => false,
            };
            if !def_ok { continue; }

            // Every path from the Index must reach an IndexSet on (slot_s, k) before the function
            // returns, with no call, no other write to any map, no reassignment of the slot and no
            // loop back to the Index in between.
            let mut reached: HashSet<(usize, usize)> = HashSet::new();
            let mut window_gvgs: HashSet<Temp> = HashSet::new();
            if !paths_reach_set(func, &succs, &gvg_slot, slot_s, k, bi, ii + 1, &mut reached, &mut window_gvgs)
                || reached.is_empty()
            {
                continue;
            }

            // Each fused write must target the map the Index read: the same load, or a load made inside
            // the window (a load made before the Index could name a different map if a call or a
            // reassignment of the slot sits between it and the Index).
            let objects_ok = reached.iter().all(|&(rb, ri)| match &func.blocks[rb].instructions[ri] {
                Instruction::IndexSet { object, .. } => *object == m || window_gvgs.contains(object),
                _ => false,
            });
            if !objects_ok { continue; }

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
/// `IndexSet`s that end each path are collected in `reached`, and every load of the slot met on the
/// way in `window_gvgs`. Iterative, so a long chain of blocks cannot overflow the stack.
#[allow(clippy::too_many_arguments)]
fn paths_reach_set(
    func: &LinFunction,
    succs: &[Vec<usize>],
    gvg_slot: &HashMap<Temp, usize>,
    slot_s: usize,
    key: Temp,
    block: usize,
    start: usize,
    reached: &mut HashSet<(usize, usize)>,
    window_gvgs: &mut HashSet<Temp>,
) -> bool {
    // Some(true): every path from here ends in a write; Some(false): a bad path; None: look at successors.
    let mut scan = |b: usize, from: usize| -> Option<bool> {
        let instrs = &func.blocks[b].instructions;
        for pos in from..instrs.len() {
            match &instrs[pos] {
                Instruction::IndexSet { key: k2, object: m2, obj_ty, .. }
                    if *k2 == key && gvg_slot.get(m2).copied() == Some(slot_s) && is_flat_scalar_map(obj_ty) =>
                {
                    reached.insert((b, pos));
                    return Some(true);
                }
                Instruction::GlobalValGet { dst, slot, .. } if *slot == slot_s => {
                    window_gvgs.insert(*dst);
                }
                instr => {
                    if check_map_write(slot_s, instr, gvg_slot) {
                        return Some(false);
                    }
                }
            }
        }
        if succs[b].is_empty() { Some(false) } else { None }
    };

    match scan(block, start) {
        Some(r) => return r,
        None => {}
    }
    let mut in_progress: HashSet<usize> = HashSet::new();
    let mut done: HashSet<usize> = HashSet::new();
    in_progress.insert(block);
    let mut stack: Vec<(usize, usize)> = vec![(block, 0)];
    while let Some(top) = stack.last_mut() {
        let (b, i) = (top.0, top.1);
        if i >= succs[b].len() {
            stack.pop();
            in_progress.remove(&b);
            done.insert(b);
            continue;
        }
        top.1 += 1;
        let s = succs[b][i];
        if done.contains(&s) {
            continue;
        }
        if in_progress.contains(&s) {
            return false;
        }
        match scan(s, 0) {
            Some(true) => {
                done.insert(s);
            }
            Some(false) => return false,
            None => {
                in_progress.insert(s);
                stack.push((s, 0));
            }
        }
    }
    true
}

/// Returns true if `instr` could invalidate the held upsert slot pointer, or redirect the fused
/// write, between the read and the write: a `GlobalValSet` of the slot, any call, or any
/// `IndexSet` / `FieldSet` (other than the fused write itself, which the caller matches first) on
/// something that is not provably an array.
///
/// The call and map-write guards are load-bearing for SOUNDNESS: codegen holds the raw slot pointer
/// returned by `lin_map_upsert_slot*` at the read and writes through it at the write. An insert into
/// the SAME map in between can grow the table, freeing the slots array and leaving the held pointer
/// dangling. A callee, or a write through an alias of the map (another global, a capture, a
/// parameter), can reach the map without being visible as an IndexSet on this slot, so any call, and
/// any write to a value that might be a map, disqualifies the pair. (knucleotide's window is a null
/// check and an add, so it still fuses.)
fn check_map_write(slot_s: usize, instr: &Instruction, _gvg_slot: &HashMap<Temp, usize>) -> bool {
    match instr {
        Instruction::GlobalValSet { slot, .. } => *slot == slot_s,
        Instruction::IndexSet { obj_ty, .. } => !matches!(obj_ty, Type::Array(_) | Type::FixedArray(_)),
        Instruction::FieldSet { .. } => true,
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
