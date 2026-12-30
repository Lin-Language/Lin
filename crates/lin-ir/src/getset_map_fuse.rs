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
//!   2. `m` names one map for the whole window (`Source`): a fresh `GlobalValGet` of slot S or `CellGet`
//!      of cell C in the Index's block, with nothing that could rebind S / C between that load and the
//!      Index; or any other temp (a parameter, a local, an `EnvCapture`), which is a value and cannot be
//!      rebound.
//!   3. The WINDOW (every instruction on any path from the Index up to the write that ends that path)
//!      contains only instructions `window_allows` admits. In particular no call, no rebinding of the
//!      source, no write to anything that might be a map (it could grow this one, through any alias, and
//!      free the held slot), and NOTHING THAT READS A MAP, through `m` or any alias (it would see the
//!      freshly inserted zero slot instead of "absent"). Unless `m` is a module global, which the global
//!      itself keeps alive, the window also releases and overwrites only values that cannot hold a map.
//!      The only uses of `m`, or of a load of the source made inside the window, are the ending write and
//!      `Retain`s.
//!   4. EVERY path from the Index reaches an `IndexSet { key: k }` on the source before the function exits
//!      or loops back (a path that left without writing would leave a fresh zero entry in the map). Each
//!      such write's object is `m` or a load made inside the window.
//!   5. Those writes are the ONLY `IndexSet`s on key temp `k` in the function, each dominated by the
//!      Index, and at most one Index per key temp is fused.
//!   6. `cur` is used only inside the window (it may feed arithmetic, comparisons and branches there;
//!      reference-count and debug bookkeeping may follow it) and never returned, tail-called, captured, stored, copied or merged by a `Phi`: for a union
//!      result it points into a stack slot that is reused on the next execution of the Index.
//!   7. The map value type is a flat scalar (Int/UInt/Float, no RC).
//!
//! A window that can fault (integer division, an unproven array access) is marked, because a fault caught
//! by a fault boundary abandons the write: codegen then takes no slot inside a boundary, and the pair
//! runs as a plain get and set.
//!
//! Gate: `LIN_NO_GETSET_FUSE=1` disables the pass.

use crate::ir::*;
use lin_check::types::Type;
use lin_parse::ast::BinOp;
use std::collections::{HashMap, HashSet};

pub fn run(module: &mut LinModule) {
    if std::env::var("LIN_NO_GETSET_FUSE").is_ok() {
        return;
    }
    for func in &mut module.functions {
        run_fn(func);
    }
}

/// What the map temp of a candidate `Index` names, which decides what the window may contain.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Source {
    /// A load of module-global slot. The global holds its own reference, so nothing the window releases
    /// can free the map.
    Global(usize),
    /// A load of a `var` cell.
    Cell(Temp),
    /// Any other temp: a parameter, a local, a capture.
    Value,
}

impl Source {
    /// The temp `instr` defines, when it is another load of this source.
    fn reload(self, instr: &Instruction) -> Option<Temp> {
        match (self, instr) {
            (Source::Global(s), Instruction::GlobalValGet { dst, slot, .. }) if *slot == s => Some(*dst),
            (Source::Cell(c), Instruction::CellGet { dst, cell, .. }) if *cell == c => Some(*dst),
            _ => None,
        }
    }
}

fn run_fn(func: &mut LinFunction) {
    let n = func.blocks.len();

    // Temps that are loads of a global slot or a cell, with where they are made.
    let mut loads: HashMap<Temp, (Source, usize, usize)> = HashMap::new();
    for (bi, block) in func.blocks.iter().enumerate() {
        for (ii, instr) in block.instructions.iter().enumerate() {
            match instr {
                Instruction::GlobalValGet { dst, slot, .. } => { loads.insert(*dst, (Source::Global(*slot), bi, ii)); }
                Instruction::CellGet { dst, cell, .. } => { loads.insert(*dst, (Source::Cell(*cell), bi, ii)); }
                _ => {}
            }
        }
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
    if sets_by_key.is_empty() {
        return;
    }

    let use_sites = collect_use_sites(func);
    let mut fused_keys: HashSet<Temp> = HashSet::new();
    let mut fused: Vec<(Temp, bool)> = Vec::new();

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
            if fused_keys.contains(&k) || !sets_by_key.contains_key(&k) { continue; }

            // A load must be a fresh one of this block with nothing that could rebind its source between
            // it and the Index (the key expression is evaluated after the object load).
            let source = match loads.get(&m) {
                Some(&(source, db, di)) => {
                    let fresh = db == bi && di < ii
                        && !func.blocks[bi].instructions[di + 1..ii].iter().any(|i| may_rebind(source, i));
                    if !fresh { continue; }
                    source
                }
                None => Source::Value,
            };

            // Every path from the Index must reach an IndexSet on (source, k) before the function
            // returns, with nothing `window_allows` rejects and no loop back to the Index in between.
            let mut win = Window::default();
            if !paths_reach_set(func, &succs, source, k, m, int_keyed, bi, ii + 1, &mut win)
                || win.reached.is_empty()
            {
                continue;
            }
            let reached = &win.reached;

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
            let may_fault = win.positions.iter().any(|&(b, p)| {
                !reached.contains(&(b, p)) && may_fault(source, &func.blocks[b].instructions[p])
            });
            fused.push((cur, may_fault));
        }
    }
    func.getset_fuse.extend(fused);
}

/// What `paths_reach_set` learned about the window.
#[derive(Default)]
struct Window {
    /// The `IndexSet`s that end each path.
    reached: HashSet<(usize, usize)>,
    /// Every load of the source made inside the window.
    loads: HashSet<Temp>,
    /// Every instruction position inside the window.
    positions: HashSet<(usize, usize)>,
    /// Blocks scanned to their end (their terminator is inside the window).
    terms: HashSet<usize>,
}

/// True when every control-flow path leaving `(block, start)` reaches an `IndexSet` of `key` on the map
/// of `source` without passing an instruction `window_allows` rejects, any other use of the map `m` or of
/// a load of the source made in the window, a function exit, or a cycle. Iterative, so a long chain of
/// blocks cannot overflow the stack.
#[allow(clippy::too_many_arguments)]
fn paths_reach_set(
    func: &LinFunction,
    succs: &[Vec<usize>],
    source: Source,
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
            let instr = &instrs[pos];
            if let Instruction::IndexSet { key: k2, object: m2, obj_ty, .. } = instr {
                if *k2 == key
                    && (*m2 == m || win.loads.contains(m2))
                    && (if int_keyed { is_flat_scalar_int_map(obj_ty) } else { is_flat_scalar_map(obj_ty) })
                {
                    win.reached.insert((b, pos));
                    return Some(true);
                }
            }
            if !window_allows(source, instr) {
                return Some(false);
            }
            if let Some(load) = source.reload(instr) {
                win.loads.insert(load);
            }
            if !matches!(instr, Instruction::Retain { .. } | Instruction::DebugDeclare { .. })
                && crate::substr_map_fuse::temps_used(instr).iter().any(|t| *t == m || win.loads.contains(t))
            {
                return Some(false);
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

/// Returns true if `instr`, between the load of `m` and the Index, could leave the source naming a
/// different map from the one loaded, so a later load would disagree with `m`.
fn may_rebind(source: Source, instr: &Instruction) -> bool {
    match instr {
        Instruction::Call { .. } | Instruction::CallIntrinsic { .. } | Instruction::FieldSet { .. } => true,
        Instruction::IndexSet { obj_ty, .. } => !is_array(obj_ty),
        Instruction::GlobalValSet { slot, .. } => source == Source::Global(*slot),
        Instruction::CellSet { cell, .. } => source == Source::Cell(*cell),
        _ => false,
    }
}

/// Whether `instr` may sit between the read and the write of a fused pair. Codegen holds the raw slot
/// pointer returned by `lin_map_upsert_slot*` across the window, and an absent key already has its zero
/// entry there, so nothing admitted may write or read a map (a callee can do both, and two temps can be
/// the same map), rebind the source, or, unless a global pins the map, drop a reference that could be the
/// last one holding it. Anything not listed is rejected.
fn window_allows(source: Source, instr: &Instruction) -> bool {
    let pinned = matches!(source, Source::Global(_));
    let drops = |ty: &Type| pinned || holds_no_map(ty);
    match instr {
        Instruction::Const { .. }
        | Instruction::Copy { .. }
        | Instruction::Phi { .. }
        | Instruction::Unary { .. }
        | Instruction::IsType { .. }
        | Instruction::SumTagEq { .. }
        | Instruction::ArrayLenCheck { .. }
        | Instruction::Box { .. }
        | Instruction::Unbox { .. }
        | Instruction::Bind { .. }
        | Instruction::EnvCapture { .. }
        | Instruction::GlobalValGet { .. }
        | Instruction::CellGet { .. }
        | Instruction::MakeCell { .. }
        | Instruction::MakeArray { .. }
        | Instruction::MakeClosure { .. }
        | Instruction::MakeNamedClosure { .. }
        | Instruction::SealedArrayFieldGet { .. }
        | Instruction::BoxedArrayFieldGet { .. }
        | Instruction::CopyOut { .. }
        | Instruction::CloneBox { .. }
        | Instruction::Retain { .. }
        | Instruction::FreeBoxShell { .. }
        | Instruction::FreeBoxShellIfDistinct { .. }
        | Instruction::DebugDeclare { .. } => true,
        Instruction::MakeObject { spreads, .. } => spreads.is_empty(),
        // Equality and ordering walk their operands.
        Instruction::Binary { operand_ty, .. } => holds_no_map(operand_ty),
        Instruction::Coerce { from_ty, to_ty, .. } => holds_no_map(from_ty) && holds_no_map(to_ty),
        Instruction::FieldGet { obj_ty, .. } => !matches!(obj_ty, Type::Map { .. } | Type::Union(_)),
        Instruction::Index { obj_ty, .. } => is_array(obj_ty),
        Instruction::IndexSet { obj_ty, .. } => match obj_ty {
            Type::Array(elem) => drops(elem),
            Type::FixedArray(elems) => elems.iter().all(drops),
            _ => false,
        },
        Instruction::Release { ty, .. } | Instruction::FreeCell { ty, .. } | Instruction::ReleaseRawIfDistinct { ty, .. } => drops(ty),
        Instruction::ReleaseIfDistinct { .. } => pinned,
        Instruction::GlobalValSet { slot, ty, .. } => source != Source::Global(*slot) && drops(ty),
        Instruction::CellSet { cell, ty, .. } => source != Source::Cell(*cell) && drops(ty),
        _ => false,
    }
}

/// Whether an instruction `window_allows` admitted can raise a runtime fault.
fn may_fault(source: Source, instr: &Instruction) -> bool {
    match instr {
        Instruction::Binary { op, .. } => matches!(op, BinOp::Div | BinOp::Mod),
        Instruction::Index { proven_inbounds, .. } | Instruction::IndexSet { proven_inbounds, .. } => !proven_inbounds,
        Instruction::SealedArrayFieldGet { .. } | Instruction::BoxedArrayFieldGet { .. } => true,
        // The first read of a top-level `val` runs its initialiser; the source's own slot has been read.
        Instruction::GlobalValGet { slot, .. } => source != Source::Global(*slot),
        _ => false,
    }
}

fn is_array(ty: &Type) -> bool {
    matches!(ty, Type::Array(_) | Type::FixedArray(_))
}

/// True when a value of `ty` is not a map and cannot reach one.
fn holds_no_map(ty: &Type) -> bool {
    match ty {
        Type::Null | Type::Bool | Type::Str | Type::StrLit(_) | Type::IntLit(_) => true,
        Type::Union(members) => members.iter().all(holds_no_map),
        _ => is_flat_scalar_type(ty),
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

    const M: Temp = Temp(0);
    const K: Temp = Temp(1);
    const OTHER: Temp = Temp(2);
    const CUR: Temp = Temp(3);
    const NEW: Temp = Temp(4);

    fn counts() -> Type {
        map(Type::Str, Type::Int64)
    }

    fn read(object: Temp, dst: Temp) -> Instruction {
        Instruction::Index { dst, object, key: K, obj_ty: counts(), key_ty: Type::Str, result_ty: Type::Int64, nonneg: false, proven_inbounds: false }
    }

    fn write(object: Temp) -> Instruction {
        Instruction::IndexSet { object, key: K, value: NEW, obj_ty: counts(), key_ty: Type::Str, val_ty: Type::Int64, nonneg: false, proven_inbounds: false }
    }

    fn step(op: BinOp) -> Instruction {
        Instruction::Binary { dst: NEW, op, lhs: CUR, rhs: CUR, operand_ty: Type::Int64, ty: Type::Int64 }
    }

    fn function(blocks: Vec<(Vec<Instruction>, Terminator)>) -> LinFunction {
        LinFunction {
            id: FuncId(0),
            name: None,
            params: vec![(M, counts()), (K, Type::Str), (OTHER, counts())],
            is_closure: false,
            ret_ty: Type::Null,
            boxed_return: false,
            param_conventions: Vec::new(),
            ret_convention: Convention::Own,
            blocks: blocks
                .into_iter()
                .enumerate()
                .map(|(i, (instructions, terminator))| BasicBlock {
                    id: BlockId(i as u32),
                    label: None,
                    instr_spans: vec![None; instructions.len()],
                    instructions,
                    terminator,
                    span: None,
                })
                .collect(),
            temp_types: Default::default(),
            temp_count: 16,
            intrinsic_slots: Default::default(),
            repr: Vec::new(),
            coverage_origin: None,
            substr_fuse: Default::default(),
            getset_fuse: Default::default(),
            rc_inserted: false,
            read_parent: Default::default(),
            tco_exact_slots: Vec::new(),
            consumed_global_slots: Vec::new(),
            alias_boxes: Default::default(),
            borrowed_record_lists: Default::default(),
            ret_may_alias: false,
            rc_taken: Default::default(),
            never_frozen: Default::default(),
            checked_writes: Default::default(),
            interleaved_loops: Default::default(),
        }
    }

    /// The fused reads of a straight-line `before; cur = m[k]; window; m[k] = new`.
    fn fused(before: Vec<Instruction>, object: Temp, window: Vec<Instruction>, written: Temp) -> Option<bool> {
        let mut instrs = before;
        instrs.push(read(object, CUR));
        instrs.extend(window);
        instrs.push(write(written));
        let mut f = function(vec![(instrs, Terminator::Return(None))]);
        run_fn(&mut f);
        f.getset_fuse.get(&CUR).copied()
    }

    fn on_param(window: Vec<Instruction>) -> Option<bool> {
        fused(vec![], M, window, M)
    }

    fn release(val: Temp, ty: Type) -> Instruction {
        Instruction::Release { val, ty }
    }

    #[test]
    fn a_map_value_fuses_and_records_whether_the_window_can_fault() {
        assert_eq!(on_param(vec![step(BinOp::Add)]), Some(false));
        assert_eq!(on_param(vec![step(BinOp::Div)]), Some(true));
        assert_eq!(on_param(vec![step(BinOp::Mod)]), Some(true));
        assert_eq!(on_param(vec![release(Temp(9), Type::Str), step(BinOp::Add)]), Some(false));
    }

    #[test]
    fn a_window_that_could_reach_the_map_is_not_fused() {
        let call = Instruction::Call { dst: Temp(9), callee: CallTarget::Named("f".into()), args: vec![], ret_ty: Type::Null };
        assert_eq!(on_param(vec![call]), None);
        assert_eq!(on_param(vec![read(M, Temp(9))]), None);
        assert_eq!(on_param(vec![read(OTHER, Temp(9))]), None);
        assert_eq!(on_param(vec![Instruction::IndexSet { object: OTHER, key: Temp(8), value: NEW, obj_ty: counts(), key_ty: Type::Str, val_ty: Type::Int64, nonneg: false, proven_inbounds: false }]), None);
        assert_eq!(on_param(vec![Instruction::Binary { dst: Temp(9), op: BinOp::Eq, lhs: OTHER, rhs: OTHER, operand_ty: counts(), ty: Type::Bool }]), None);
        assert_eq!(on_param(vec![release(OTHER, counts())]), None);
        assert_eq!(on_param(vec![release(M, counts())]), None);
        assert_eq!(on_param(vec![Instruction::CellSet { cell: Temp(9), value: OTHER, ty: counts() }]), None);
        assert_eq!(on_param(vec![Instruction::GlobalValSet { slot: 1, value: OTHER, ty: counts(), immutable: false }]), None);
        assert_eq!(on_param(vec![Instruction::Panic { msg: Temp(9) }]), None);
        assert_eq!(fused(vec![], M, vec![step(BinOp::Add)], OTHER), None);
    }

    #[test]
    fn a_path_without_a_write_is_not_fused() {
        let mut f = function(vec![
            (vec![read(M, CUR)], Terminator::CondJump { cond: CUR, then_block: BlockId(1), else_block: BlockId(2) }),
            (vec![write(M)], Terminator::Return(None)),
            (vec![], Terminator::Return(None)),
        ]);
        run_fn(&mut f);
        assert!(f.getset_fuse.is_empty());
    }

    #[test]
    fn a_global_pins_its_map_across_releases_but_not_across_reads() {
        let load = |dst| Instruction::GlobalValGet { dst, slot: 7, ty: counts(), immutable: true };
        let g = Temp(10);
        let again = Temp(11);
        assert_eq!(fused(vec![load(g)], g, vec![release(OTHER, counts()), load(again)], again), Some(false));
        assert_eq!(fused(vec![load(g)], g, vec![read(OTHER, Temp(9))], g), None);
        assert_eq!(fused(vec![load(g)], g, vec![Instruction::GlobalValSet { slot: 7, value: OTHER, ty: counts(), immutable: false }], g), None);
    }

    #[test]
    fn a_cell_load_fuses_until_the_cell_is_written() {
        let cell = Temp(12);
        let load = |dst| Instruction::CellGet { dst, cell, ty: counts() };
        let c = Temp(10);
        let again = Temp(11);
        let retain = Instruction::Retain { val: again, ty: counts() };
        assert_eq!(fused(vec![load(c)], c, vec![load(again), retain], again), Some(false));
        let rebind = Instruction::CellSet { cell, value: OTHER, ty: counts() };
        assert_eq!(fused(vec![load(c)], c, vec![rebind.clone(), load(again)], again), None);
        assert_eq!(fused(vec![load(c), rebind], c, vec![load(again)], again), None);
    }
}
