//! Get-set map fusion pass.
//!
//! Identifies an `Index` on `{ String: T }` or `{ Int: T }` (T a flat scalar) whose key temp is later written back
//! by an `IndexSet` of the same key to the same map, and marks the `Index` dst in
//! `func.getset_fuse`. Codegen then emits ONE find-or-insert probe (`lin_map_upsert_slot_bytes` for a
//! substring-fused key, `lin_map_upsert_slot` for a plain `String` key, `lin_map_upsert_slot_int` for an
//! integer key) at the Index and writes the
//! new value straight through the returned slot at each matching `IndexSet`.
//!
//! # Soundness contract
//!
//! An `Index { dst: cur, object: m, key: k }` is eligible only in this strictly narrow shape:
//!   1. `k` is a substring-fused byte key, or the Index's key type is a plain `String` or an integer type
//!      (a map keyed by an unsigned 8/16/32-bit integer is dense and never fused).
//!   2. `m` is a fresh `GlobalValGet` of slot S in the Index's block, with nothing that could
//!      reassign S or grow a map between that load and the Index.
//!   3. The WINDOW (every instruction on any path from the Index up to the write that ends that path)
//!      contains no call, no `GlobalValSet` of S, no `IndexSet` (other than the ending write) on a value
//!      that might be a map, no `FieldSet`, and NO OTHER USE OF THE MAP: no instruction other than the
//!      ending write uses `m`, or any load of S made inside the window (a second read of the key
//!      would see the freshly inserted zero slot instead of "absent").
//!   4. EVERY path from the Index reaches an `IndexSet { key: k }` on S before the function exits or
//!      loops back (a path that left without writing would leave a fresh zero entry in the map). Each
//!      such write's object is `m` or a load made inside the window.
//!   5. Those writes are the ONLY `IndexSet`s on key temp `k` in the function, each dominated by the
//!      Index, and at most one Index per key temp is fused.
//!   6. `cur` is used only inside the window (it may feed arithmetic, comparisons and branches there;
//!      reference-count and debug bookkeeping may follow it) and never returned, tail-called, captured, stored, copied or merged by a `Phi`: for a union
//!      result it points into a stack slot that is reused on the next execution of the Index.
//!   7. The map value type is a flat scalar (Int/UInt/Float, no RC).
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

    let use_sites = collect_use_sites(func);
    let mut fused_keys: HashSet<Temp> = HashSet::new();
    let mut fused: Vec<Temp> = Vec::new();

    for bi in 0..n {
        for ii in 0..func.blocks[bi].instructions.len() {
            let (cur, m, k, int_keyed) = match &func.blocks[bi].instructions[ii] {
                Instruction::Index { dst, object, key, obj_ty, key_ty, .. } => {
                    let byte_key = func.substr_fuse.contains_key(key);
                    let fusable = if byte_key || matches!(key_ty, Type::Str) {
                        is_flat_scalar_map(obj_ty)
                    } else {
                        key_ty.is_integer() && is_flat_scalar_int_map(obj_ty)
                    };
                    if !fusable { continue; }
                    (*dst, *object, *key, !(byte_key || matches!(key_ty, Type::Str)))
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
                    !func.blocks[bi].instructions[di + 1..ii].iter().any(|i| check_map_write(slot_s, i))
                }
                _ => false,
            };
            if !def_ok { continue; }

            // Every path from the Index must reach an IndexSet on (slot_s, k) before the function
            // returns, with no call, no other write to any map, no reassignment of the slot and no
            // loop back to the Index in between.
            let mut win = Window::default();
            if !paths_reach_set(func, &succs, &gvg_slot, slot_s, k, m, int_keyed, bi, ii + 1, &mut win)
                || win.reached.is_empty()
            {
                continue;
            }
            let reached = &win.reached;
            let window_gvgs = &win.gvgs;

            // `cur` (and anything that merely aliases it through a `Copy`) must stay inside the window.
            let mut aliases: Vec<Temp> = vec![cur];
            let mut ai = 0;
            while ai < aliases.len() {
                for &(ub, ui) in use_sites.get(&aliases[ai]).map(|v| v.as_slice()).unwrap_or(&[]) {
                    if ui != usize::MAX {
                        if let Instruction::Copy { dst, .. } = &func.blocks[ub].instructions[ui] {
                            if !aliases.contains(dst) {
                                aliases.push(*dst);
                            }
                        }
                    }
                }
                ai += 1;
            }
            let cur_ok = aliases.iter().all(|a| {
                use_sites.get(a).map(|sites| sites.iter().all(|&(ub, ui)| {
                    if ui == usize::MAX {
                        return win.terms.contains(&ub)
                            && matches!(func.blocks[ub].terminator, Terminator::CondJump { .. });
                    }
                    let instr = &func.blocks[ub].instructions[ui];
                    // Reference-count and debug bookkeeping on a borrowed `cur` is inert and may follow the write.
                    if matches!(instr, Instruction::Retain { .. } | Instruction::Release { .. } | Instruction::DebugDeclare { .. }) {
                        return true;
                    }
                    win.positions.contains(&(ub, ui)) && !matches!(
                        instr,
                        Instruction::Phi { .. }
                            | Instruction::MakeClosure { .. }
                            | Instruction::MakeObject { .. }
                            | Instruction::MakeArray { .. }
                            | Instruction::Call { .. }
                            | Instruction::CallIntrinsic { .. }
                            | Instruction::IndexSet { .. }
                            | Instruction::FieldSet { .. }
                            | Instruction::GlobalValSet { .. }
                            | Instruction::CellSet { .. }
                    )
                })).unwrap_or(true)
            });
            if !cur_ok { continue; }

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

/// What `paths_reach_set` learned about the window.
#[derive(Default)]
struct Window {
    /// The `IndexSet`s that end each path.
    reached: HashSet<(usize, usize)>,
    /// Every load of the slot made inside the window.
    gvgs: HashSet<Temp>,
    /// Every instruction position inside the window.
    positions: HashSet<(usize, usize)>,
    /// Blocks scanned to their end (their terminator is inside the window).
    terms: HashSet<usize>,
}

/// True when every control-flow path leaving `(block, start)` reaches an `IndexSet` of `key` on map
/// slot `slot_s` without passing a hazard (`check_map_write`), any other use of the map `m` or of a
/// load of the slot made in the window, a function exit, or a cycle. Iterative, so a long chain of
/// blocks cannot overflow the stack.
#[allow(clippy::too_many_arguments)]
fn paths_reach_set(
    func: &LinFunction,
    succs: &[Vec<usize>],
    gvg_slot: &HashMap<Temp, usize>,
    slot_s: usize,
    key: Temp,
    m: Temp,
    int_keyed: bool,
    block: usize,
    start: usize,
    win: &mut Window,
) -> bool {
    // Some(true): every path from here ends in a write; Some(false): a bad path; None: look at successors.
    let mut scan = |b: usize, from: usize, win: &mut Window| -> Option<bool> {
        let instrs = &func.blocks[b].instructions;
        for pos in from..instrs.len() {
            win.positions.insert((b, pos));
            match &instrs[pos] {
                Instruction::IndexSet { key: k2, object: m2, obj_ty, .. }
                    if *k2 == key && gvg_slot.get(m2).copied() == Some(slot_s) && (if int_keyed { is_flat_scalar_int_map(obj_ty) } else { is_flat_scalar_map(obj_ty) }) =>
                {
                    win.reached.insert((b, pos));
                    return Some(true);
                }
                Instruction::GlobalValGet { dst, slot, .. } if *slot == slot_s => {
                    win.gvgs.insert(*dst);
                }
                instr => {
                    if check_map_write(slot_s, instr) {
                        return Some(false);
                    }
                    let uses = crate::substr_map_fuse::temps_used(instr);
                    if uses.iter().any(|t| *t == m || win.gvgs.contains(t)) {
                        return Some(false);
                    }
                }
            }
        }
        if succs[b].is_empty() {
            Some(false)
        } else {
            win.terms.insert(b);
            None
        }
    };

    if let Some(r) = scan(block, start, win) {
        return r;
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
        match scan(s, 0, win) {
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
fn check_map_write(slot_s: usize, instr: &Instruction) -> bool {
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

/// Every use site `(block, instruction index)` of each temp; terminator uses carry `usize::MAX`.
fn collect_use_sites(func: &LinFunction) -> HashMap<Temp, Vec<(usize, usize)>> {
    let mut map: HashMap<Temp, Vec<(usize, usize)>> = HashMap::new();
    for (bi, block) in func.blocks.iter().enumerate() {
        for (ii, instr) in block.instructions.iter().enumerate() {
            for t in crate::substr_map_fuse::temps_used(instr) {
                map.entry(t).or_default().push((bi, ii));
            }
        }
        match &block.terminator {
            Terminator::Return(Some(t)) => map.entry(*t).or_default().push((bi, usize::MAX)),
            Terminator::CondJump { cond, .. } => map.entry(*cond).or_default().push((bi, usize::MAX)),
            Terminator::TailCall { args, .. } => {
                for t in args {
                    map.entry(*t).or_default().push((bi, usize::MAX));
                }
            }
            _ => {}
        }
    }
    map
}

/// True when `ty` is a map accepted by `ok(key, value)`, or a union whose every non-`Null` member is
/// (and at least one is). A union with any other member (an array, a scalar) could hand the runtime
/// something that is not a map at all, so it is never fused.
fn every_member_is_eligible_map(ty: &Type, ok: &dyn Fn(&Type, &Type) -> bool) -> bool {
    match ty {
        Type::Map { key, value, .. } => ok(key, value),
        Type::Union(members) => {
            let mut any = false;
            for m in members {
                match m {
                    Type::Null => {}
                    Type::Map { key, value, .. } if ok(key, value) => any = true,
                    _ => return false,
                }
            }
            any
        }
        _ => false,
    }
}

/// True when `ty` is an integer-keyed hash-table map `{ Int: T }` (T a flat scalar), possibly
/// nullable. Unsigned 8/16/32-bit keys use the dense layout, which has no hashed slot to hold, so
/// they are excluded.
fn is_flat_scalar_int_map(ty: &Type) -> bool {
    every_member_is_eligible_map(ty, &|key, value| {
        key.is_integer() && !key.is_dense_int_key() && is_flat_scalar_type(value)
    })
}

/// True when `ty` is a `{ String: T }` map where T is a flat scalar, possibly nullable.
fn is_flat_scalar_map(ty: &Type) -> bool {
    every_member_is_eligible_map(ty, &|key, value| key.is_string_ish() && is_flat_scalar_type(value))
}

fn is_flat_scalar_type(ty: &Type) -> bool {
    matches!(ty,
        Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 |
        Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::UInt64 |
        Type::Float32 | Type::Float64
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(key: Type, value: Type) -> Type {
        Type::Map { key: Box::new(key), value: Box::new(value), name: None }
    }

    #[test]
    fn a_union_is_eligible_only_when_every_non_null_member_is_an_eligible_map() {
        let ints = map(Type::Int32, Type::Int64);
        let strs = map(Type::Str, Type::Int64);
        assert!(is_flat_scalar_int_map(&ints));
        assert!(is_flat_scalar_int_map(&Type::Union(vec![ints.clone(), Type::Null])));
        assert!(!is_flat_scalar_int_map(&Type::Union(vec![Type::Array(Box::new(Type::Int64)), ints.clone()])));
        assert!(!is_flat_scalar_int_map(&Type::Union(vec![ints.clone(), strs.clone()])));
        assert!(!is_flat_scalar_int_map(&Type::Union(vec![ints.clone(), Type::Int64])));
        assert!(!is_flat_scalar_int_map(&Type::Union(vec![Type::Null])));
        assert!(!is_flat_scalar_int_map(&map(Type::UInt32, Type::Int64)));
        assert!(!is_flat_scalar_int_map(&map(Type::Int32, Type::Str)));

        assert!(is_flat_scalar_map(&strs));
        assert!(is_flat_scalar_map(&Type::Union(vec![strs.clone(), Type::Null])));
        assert!(!is_flat_scalar_map(&Type::Union(vec![Type::Array(Box::new(Type::Int64)), strs.clone()])));
        assert!(!is_flat_scalar_map(&Type::Union(vec![strs, ints])));
    }
}
