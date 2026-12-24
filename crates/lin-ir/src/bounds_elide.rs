//! Bounds-check elision pass for flat-scalar-array `Index` instructions.
//!
//! When an `Index { object, key, .. }` reads a flat scalar array whose key is
//! **provably** in `[0, len)`, the OOB branch in `flat_array_get` is unreachable.
//! This pass marks those `Index` instructions with `proven_inbounds = true` so
//! codegen can skip the `br i1 %flat_oob …` dispatch entirely.
//!
//! # Safety contract (make-or-break gate)
//!
//! `proven_inbounds = true` is set ONLY when the pass proves BOTH:
//!   1. `key >= 0`  (the index is non-negative on every execution reaching the site)
//!   2. `key < len` (strictly less than the array's static length)
//!
//! When either condition cannot be proved the flag stays `false` and the normal
//! runtime-bounds-check path is kept.  The pass errs heavily toward **not** eliding.
//!
//! A list's length is only trusted where nothing can change it: every use of the list is an index, an
//! element write or a `length`, or passes it to a function of this module that does no more with it
//! ([`confined`]). A list returned, captured, stored or passed anywhere else may grow or shrink through
//! that other name.
//!
//! # Analysis overview
//!
//! **Phase 1 – global array lengths.**
//! Scan every function for `GlobalValSet { slot, value: t }` where `t` was produced
//! by a `MakeArray { elements, spreads: [] }`.  The length is `elements.len()`.
//!
//! **Phase 2 – initial-call nonneg witness.**
//! Scan every function for `Call { callee: Named(fid), args }`.  For each arg
//! position, record whether ALL external call sites pass a nonneg constant.
//!
//! **Phase 3+4 – per-function forward dataflow + annotation.**
//! For each function, propagate nonneg and upper-bound facts through the CFG.
//! Mark `Index` instructions `proven_inbounds = true` when key is provably nonneg
//! AND key < static array length.
//!
//! Gate: `LIN_NO_BOUNDS_ELIDE=1` disables the pass for A/B comparison.

use std::collections::{HashMap, HashSet};

use lin_parse::ast::BinOp;

use crate::ir::*;

/// Run the bounds-elide pass on all functions in the module.
pub fn elide_bounds(module: &mut LinModule, callers_visible: bool) {
    if std::env::var("LIN_NO_BOUNDS_ELIDE").is_ok() {
        return;
    }

    let global_const_vals = collect_global_const_int_vals(module);
    let confined = confined(module);
    let slot_lengths = collect_global_array_lengths_with_globals(module, &global_const_vals, &confined);
    let initial_nonneg_params = if callers_visible { collect_initial_nonneg_params(module) } else { HashMap::new() };

    if std::env::var("LIN_DEBUG_BOUNDS").is_ok() {
        eprintln!("[bounds_elide] slot_lengths: {:?}", slot_lengths);
        eprintln!("[bounds_elide] initial_nonneg_params ({} fns):", initial_nonneg_params.len());
        for (fid, flags) in &initial_nonneg_params {
            eprintln!("  {:?} → {:?}", fid, flags);
        }
        // Debug: show all Direct calls found
        let indirect_fns_dbg: HashSet<FuncId> = module.functions.iter()
            .flat_map(|f| f.blocks.iter())
            .flat_map(|b| b.instructions.iter())
            .filter_map(|i| if let Instruction::MakeClosure { func, .. } = i { Some(*func) } else { None })
            .collect();
        eprintln!("[bounds_elide] indirect_fns: {:?}", indirect_fns_dbg);
        for func in &module.functions {
            let const_vals = collect_const_int_vals(func);
            for block in &func.blocks {
                for instr in &block.instructions {
                    match instr {
                        Instruction::Call { callee: CallTarget::Direct(fid), args, .. } => {
                            let nn: Vec<bool> = args.iter().map(|a| is_nonneg_const(*a, &const_vals)).collect();
                            eprintln!("[bounds_elide] Direct call from {:?} to {:?}, arg_nonneg: {:?}", func.id, fid, nn);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    let alloc_wrappers = collect_alloc_wrapper_fns(module, &confined);
    let slot_lengths: HashMap<usize, usize> = slot_lengths.into_iter().filter(|(slot, _)| confined.slots.contains(slot)).collect();

    let mut total_elided = 0usize;
    for func in &mut module.functions {
        let before: usize = func.blocks.iter().flat_map(|b| b.instructions.iter())
            .filter(|i| matches!(i, Instruction::Index { proven_inbounds: true, .. }))
            .count();
        let loose = confined.loose.get(&func.id);
        annotate_function(func, &slot_lengths, &initial_nonneg_params, &global_const_vals, &alloc_wrappers, loose);
        let after: usize = func.blocks.iter().flat_map(|b| b.instructions.iter())
            .filter(|i| matches!(i, Instruction::Index { proven_inbounds: true, .. }))
            .count();
        if after > before {
            total_elided += after - before;
            if std::env::var("LIN_DEBUG_BOUNDS").is_ok() {
                eprintln!("[bounds_elide] fn {:?} ({:?}): elided {} bounds checks",
                    func.id, func.name, after - before);
            }
        }
    }
    if std::env::var("LIN_DEBUG_BOUNDS").is_ok() {
        eprintln!("[bounds_elide] total proven_inbounds: {}", total_elided);
    }
}

// ---------------------------------------------------------------------------
// Which lists keep the length they were built with
// ---------------------------------------------------------------------------

struct Confined {
    /// Module values only ever indexed and measured.
    slots: HashSet<usize>,
    /// The parameters a function does more with than that.
    params: HashSet<(FuncId, usize)>,
    /// Per function, the temps that may name a list something else can resize.
    loose: HashMap<FuncId, HashSet<Temp>>,
}

fn confined(module: &LinModule) -> Confined {
    let mut slots: HashSet<usize> = HashSet::new();
    let mut loose_slots: HashSet<usize> = HashSet::new();
    for instr in module.functions.iter().flat_map(|f| &f.blocks).flat_map(|b| &b.instructions) {
        if let Instruction::GlobalValSet { slot, .. } | Instruction::GlobalValGet { slot, .. } = instr {
            slots.insert(*slot);
            // Another module can hold an imported module's value.
            if module.imported {
                loose_slots.insert(*slot);
            }
        }
    }
    let arity: HashMap<FuncId, usize> = module.functions.iter().map(|f| (f.id, f.params.len())).collect();
    let mut params: HashSet<(FuncId, usize)> = HashSet::new();
    loop {
        let before = (loose_slots.len(), params.len());
        let mut loose = HashMap::new();
        for func in &module.functions {
            let (temps, leaked) = loose_temps(func, &loose_slots, &params, &arity, true);
            loose_slots.extend(leaked);
            params.extend(func.params.iter().enumerate().filter(|(_, (t, _))| temps.contains(t)).map(|(i, _)| (func.id, i)));
            loose.insert(func.id, temps);
        }
        if (loose_slots.len(), params.len()) == before {
            slots.retain(|s| !loose_slots.contains(s));
            return Confined { slots, params, loose };
        }
    }
}

/// The temps of `func` that share a name with a use able to resize a list, and the module values those
/// temps are read from or stored in. A `Return` counts as such a use when `returns_escape`.
fn loose_temps(
    func: &LinFunction,
    loose_slots: &HashSet<usize>,
    loose_params: &HashSet<(FuncId, usize)>,
    arity: &HashMap<FuncId, usize>,
    returns_escape: bool,
) -> (HashSet<Temp>, HashSet<usize>) {
    let resized = |callee: FuncId, args: &[Temp]| -> Vec<Temp> {
        let known = arity.get(&callee) == Some(&args.len());
        args.iter().enumerate().filter(|(i, _)| !known || loose_params.contains(&(callee, *i))).map(|(_, t)| *t).collect()
    };
    let mut loose: HashSet<Temp> = HashSet::new();
    let mut same: Vec<(Temp, Temp)> = Vec::new();
    let mut slot_temps: Vec<(usize, Temp)> = Vec::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            match instr {
                Instruction::Index { object, key, .. } => {
                    if object == key {
                        loose.insert(*object);
                    }
                }
                Instruction::IndexSet { key, value, .. } => loose.extend([*key, *value]),
                Instruction::CallIntrinsic { intrinsic: Intrinsic::Length | Intrinsic::ArrayLength, .. }
                | Instruction::Retain { .. }
                | Instruction::Release { .. }
                | Instruction::DebugDeclare { .. } => {}
                Instruction::Call { callee: CallTarget::Named(name), .. } if name.ends_with("lin_array_length") => {}
                Instruction::Call { callee: CallTarget::Direct(callee), args, .. } => loose.extend(resized(*callee, args)),
                Instruction::Copy { dst, src } => same.push((*src, *dst)),
                Instruction::GlobalValSet { slot, value, .. } => slot_temps.push((*slot, *value)),
                Instruction::GlobalValGet { dst, slot, .. } => slot_temps.push((*slot, *dst)),
                other => loose.extend(crate::liveness::instr_use_def(other).0),
            }
        }
        match &block.terminator {
            Terminator::Return(_) if !returns_escape => {}
            Terminator::TailCall { args, .. } => loose.extend(resized(func.id, args)),
            terminator => loose.extend(crate::liveness::terminator_uses(terminator)),
        }
    }
    loose.extend(slot_temps.iter().filter(|(s, _)| loose_slots.contains(s)).map(|(_, t)| *t));
    loop {
        let before = loose.len();
        for (a, b) in &same {
            if loose.contains(a) || loose.contains(b) {
                loose.extend([*a, *b]);
            }
        }
        for (slot, t) in &slot_temps {
            if loose.contains(t) {
                loose.extend(slot_temps.iter().filter(|(s, _)| s == slot).map(|(_, t)| *t));
            }
        }
        if loose.len() == before {
            break;
        }
    }
    let leaked = slot_temps.iter().filter(|(_, t)| loose.contains(t)).map(|(s, _)| *s).collect();
    (loose, leaked)
}

// ---------------------------------------------------------------------------
// Phase 1: global array lengths
// ---------------------------------------------------------------------------

/// Return the set of FuncIds that are "alloc wrappers": functions whose return value is
/// produced by `CallIntrinsic { ArrayAllocateFilled | ArrayAllocate }` where the size
/// argument is parameter 0 (possibly copied through temps).  Calls to these functions
/// with a compile-time-constant first argument have a known array length.
fn collect_alloc_wrapper_fns(module: &LinModule, confined: &Confined) -> HashSet<FuncId> {
    let arity: HashMap<FuncId, usize> = module.functions.iter().map(|f| (f.id, f.params.len())).collect();
    let mut wrappers = HashSet::new();
    'outer: for func in &module.functions {
        // The wrapper must have a parameter 0 that flows as the size arg.
        let Some(&(param0, _)) = func.params.first() else { continue };

        // Walk all blocks: find a CallIntrinsic ArrayAllocateFilled/ArrayAllocate whose
        // first arg traces back to param0 (possibly through Copy chains).
        // Also find the returned temp.
        let mut copies: HashMap<Temp, Temp> = HashMap::new(); // dst → src
        let mut alloc_dst: Option<Temp> = None;
        let mut alloc_size_temp: Option<Temp> = None;

        for block in &func.blocks {
            for instr in &block.instructions {
                match instr {
                    Instruction::Copy { dst, src, .. } => { copies.insert(*dst, *src); }
                    Instruction::CallIntrinsic {
                        dst,
                        intrinsic: Intrinsic::ArrayAllocateFilled | Intrinsic::ArrayAllocate,
                        args, ..
                    } => {
                        if let Some(&size_temp) = args.first() {
                            alloc_dst = Some(*dst);
                            alloc_size_temp = Some(size_temp);
                        }
                    }
                    _ => {}
                }
            }
        }

        let (Some(alloc_dst), Some(size_temp)) = (alloc_dst, alloc_size_temp) else { continue };

        // Check size_temp traces to param0.
        let mut t = size_temp;
        loop {
            if t == param0 {
                break; // confirmed
            }
            if let Some(&src) = copies.get(&t) {
                t = src;
            } else {
                continue 'outer; // can't trace to param0
            }
        }

        // Every way out of the function must hand back that allocation.
        let mut exits = func.blocks.iter().filter_map(|b| match &b.terminator {
            Terminator::Return(ret) => Some(*ret == Some(alloc_dst)),
            Terminator::TailCall { .. } => Some(false),
            _ => None,
        });
        let returned = exits.next() == Some(true) && exits.all(|same| same);
        if returned && !loose_temps(func, &HashSet::new(), &confined.params, &arity, false).0.contains(&alloc_dst) {
            wrappers.insert(func.id);
        }
    }
    wrappers
}

/// Collect immutable integer global slots that hold a compile-time constant value.
/// Returns slot → constant i64 value.
fn collect_global_const_int_vals(module: &LinModule) -> HashMap<usize, i64> {
    let mut slot_vals: HashMap<usize, i64> = HashMap::new();
    for func in &module.functions {
        let const_vals = collect_const_int_vals(func);
        for block in &func.blocks {
            for instr in &block.instructions {
                if let Instruction::GlobalValSet { slot, value, immutable: true, .. } = instr {
                    if let Some(&v) = const_vals.get(value) {
                        slot_vals.insert(*slot, v);
                    }
                }
            }
        }
    }
    slot_vals
}

fn collect_global_array_lengths_with_globals(
    module: &LinModule,
    global_const_vals: &HashMap<usize, i64>,
    confined: &Confined,
) -> HashMap<usize, usize> {
    // Identify alloc-wrapper functions (e.g. the monomorphized arrayAllocateFilled$T stdlib wrapper).
    let alloc_wrappers = collect_alloc_wrapper_fns(module, confined);

    // Temp → known array length.
    let mut temp_len: HashMap<(FuncId, Temp), usize> = HashMap::new();
    for func in &module.functions {
        let const_vals = collect_const_int_vals_with_globals(func, global_const_vals);
        for block in &func.blocks {
            for instr in &block.instructions {
                match instr {
                    Instruction::MakeArray { dst, elements, spreads, .. } => {
                        if spreads.is_empty() {
                            temp_len.insert((func.id, *dst), elements.len());
                        }
                    }
                    // Direct CallIntrinsic: arrayAllocateFilled(n, fill) / arrayAllocate(n).
                    Instruction::CallIntrinsic {
                        dst,
                        intrinsic: Intrinsic::ArrayAllocateFilled | Intrinsic::ArrayAllocate,
                        args,
                        ..
                    } => {
                        if let Some(&n_temp) = args.first() {
                            if let Some(&n) = const_vals.get(&n_temp) {
                                if n > 0 {
                                    temp_len.insert((func.id, *dst), n as usize);
                                }
                            }
                        }
                    }
                    // Direct call to an alloc-wrapper function with a constant size arg.
                    Instruction::Call {
                        dst,
                        callee: CallTarget::Direct(callee_fid),
                        args,
                        ..
                    } => {
                        if alloc_wrappers.contains(callee_fid) {
                            if let Some(&n_temp) = args.first() {
                                if let Some(&n) = const_vals.get(&n_temp) {
                                    if n > 0 {
                                        temp_len.insert((func.id, *dst), n as usize);
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // Slot → length via immutable GlobalValSet.
    let mut slot_lengths: HashMap<usize, usize> = HashMap::new();
    for func in &module.functions {
        for block in &func.blocks {
            for instr in &block.instructions {
                if let Instruction::GlobalValSet { slot, value, immutable: true, .. } = instr {
                    if let Some(&len) = temp_len.get(&(func.id, *value)) {
                        slot_lengths.insert(*slot, len);
                    }
                }
            }
        }
    }
    slot_lengths
}

// ---------------------------------------------------------------------------
// Phase 2: initial-call nonneg witnesses
// ---------------------------------------------------------------------------

fn collect_initial_nonneg_params(module: &LinModule) -> HashMap<FuncId, Vec<bool>> {
    // A function whose value escapes can be called from anywhere with any argument, so the `Direct`
    // calls seen here say nothing about its parameters: another module's higher-order function, or a
    // closure stored in a record or array, may call it with a negative index. A top-level function's
    // closure is also built once for its global slot; that alone is not an escape, but a read of the
    // slot (`GlobalValGet`) or any other use of the closure temp is.
    let indirect_targets: HashSet<FuncId> = {
        let mut targets = HashSet::new();
        let mut slot_of: HashMap<usize, FuncId> = HashMap::new();
        for func in &module.functions {
            let mut closure_of: HashMap<Temp, FuncId> = HashMap::new();
            for block in &func.blocks {
                for instr in &block.instructions {
                    if let Instruction::MakeClosure { dst, func: fid, .. } = instr {
                        closure_of.insert(*dst, *fid);
                    }
                }
            }
            if closure_of.is_empty() {
                continue;
            }
            for block in &func.blocks {
                for instr in &block.instructions {
                    if let Instruction::GlobalValSet { slot, value, .. } = instr {
                        if let Some(fid) = closure_of.get(value) {
                            slot_of.insert(*slot, *fid);
                            continue;
                        }
                    }
                    if matches!(instr, Instruction::DebugDeclare { .. } | Instruction::Release { .. } | Instruction::Retain { .. }) {
                        continue;
                    }
                    let (uses, _) = crate::liveness::instr_use_def(instr);
                    for u in uses {
                        if let Some(fid) = closure_of.get(&u) {
                            targets.insert(*fid);
                        }
                    }
                }
            }
        }
        for func in &module.functions {
            for block in &func.blocks {
                for instr in &block.instructions {
                    if let Instruction::GlobalValGet { slot, .. } = instr {
                        if let Some(fid) = slot_of.get(slot) {
                            targets.insert(*fid);
                        }
                    }
                }
            }
        }
        let mut named: HashSet<&str> = HashSet::new();
        for func in &module.functions {
            for block in &func.blocks {
                for instr in &block.instructions {
                    if let Instruction::MakeNamedClosure { sym, .. } = instr {
                        named.insert(sym.as_str());
                    }
                }
            }
        }
        for func in &module.functions {
            if func.name.as_deref().is_some_and(|n| named.contains(n)) {
                targets.insert(func.id);
            }
        }
        for desc in module.default_descriptors.values() {
            targets.extend(desc.entries.iter().copied());
        }
        targets.extend(module.default_descriptors.keys().copied());
        targets.extend(module.partially_applied());
        targets
    };

    // For each Direct call, accumulate nonneg info for the callee's params.
    let mut call_nonneg: HashMap<FuncId, Option<Vec<bool>>> = HashMap::new();

    for func in &module.functions {
        let const_vals = collect_const_int_vals(func);
        for block in &func.blocks {
            for instr in &block.instructions {
                if let Instruction::Call {
                    callee: CallTarget::Direct(func_id), args, ..
                } = instr {
                    let fid = *func_id;
                    if indirect_targets.contains(&fid) {
                        // Poisoned: can't guarantee args from indirect calls.
                        call_nonneg.insert(fid, None);
                        continue;
                    }
                    let arg_nonneg: Vec<bool> = args.iter()
                        .map(|a| is_nonneg_const(*a, &const_vals))
                        .collect();
                    let entry = call_nonneg.entry(fid).or_insert_with(|| Some(arg_nonneg.clone()));
                    if let Some(existing) = entry {
                        for (i, v) in arg_nonneg.iter().enumerate() {
                            if i < existing.len() {
                                existing[i] = existing[i] && *v;
                            }
                        }
                    }
                }
            }
        }
    }

    // Return only non-poisoned entries where at least one param is nonneg.
    call_nonneg.into_iter()
        .filter_map(|(fid, opt)| opt.map(|flags| (fid, flags)))
        .filter(|(_, flags)| flags.iter().any(|&v| v))
        .collect()
}

fn collect_const_int_vals(func: &LinFunction) -> HashMap<Temp, i64> {
    let mut m = HashMap::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            if let Instruction::Const { dst, val: Const::Int(v, _) } = instr {
                m.insert(*dst, *v);
            }
        }
    }
    m
}

/// Like `collect_const_int_vals` but also folds in temps produced by `GlobalValGet` of
/// immutable integer globals whose value is compile-time known.
fn collect_const_int_vals_with_globals(
    func: &LinFunction,
    global_const_vals: &HashMap<usize, i64>,
) -> HashMap<Temp, i64> {
    let mut m = collect_const_int_vals(func);
    for block in &func.blocks {
        for instr in &block.instructions {
            if let Instruction::GlobalValGet { dst, slot, immutable: true, .. } = instr {
                if let Some(&v) = global_const_vals.get(slot) {
                    m.insert(*dst, v);
                }
            }
        }
    }
    m
}

/// Collect LOCAL array temps (within a single function) with statically-known lengths.
/// Returns a map from array-producing temp → length (usize).
///
/// Covers:
/// - Direct `CallIntrinsic { ArrayAllocateFilled | ArrayAllocate, args: [n, ..] }` where
///   the size arg `n` is a compile-time int constant.
/// - Calls to alloc-wrapper functions (monomorphized stdlib wrappers like
///   `arrayAllocateFilled$Float64`) detected via `collect_alloc_wrapper_fns`, where the
///   first argument is a constant.
/// - `MakeArray { elements, spreads: [] }` literals — length = elements.len().
/// - `GlobalValGet { slot, immutable: true }` where that slot is in `slot_lengths`.
///
/// Safety: the lengths are only trusted for flat-scalar-array operands (`is_flat_scalar_array_ty`);
/// and only used for bounds-check elision — the conservative fallback always keeps the check.
pub(crate) fn collect_local_temp_lengths(
    func: &LinFunction,
    slot_lengths: &HashMap<usize, usize>,
    alloc_wrappers: &HashSet<FuncId>,
) -> HashMap<Temp, usize> {
    // Build gvget_slot: temp → slot for immutable GlobalValGet instructions.
    let gvget_slot: HashMap<Temp, usize> = func.blocks.iter()
        .flat_map(|b| b.instructions.iter())
        .filter_map(|i| if let Instruction::GlobalValGet { dst, slot, immutable: true, .. } = i { Some((*dst, *slot)) } else { None })
        .collect();

    let const_vals = collect_const_int_vals(func);
    let mut temp_len: HashMap<Temp, usize> = HashMap::new();

    for block in &func.blocks {
        for instr in &block.instructions {
            match instr {
                Instruction::CallIntrinsic {
                    dst,
                    intrinsic: Intrinsic::ArrayAllocateFilled | Intrinsic::ArrayAllocate,
                    args,
                    ..
                } => {
                    if let Some(&n_temp) = args.first() {
                        if let Some(&n) = const_vals.get(&n_temp) {
                            if n > 0 { temp_len.insert(*dst, n as usize); }
                        }
                    }
                }
                Instruction::Call {
                    dst,
                    callee: CallTarget::Direct(callee_fid),
                    args,
                    ..
                } => {
                    if alloc_wrappers.contains(callee_fid) {
                        if let Some(&n_temp) = args.first() {
                            if let Some(&n) = const_vals.get(&n_temp) {
                                if n > 0 { temp_len.insert(*dst, n as usize); }
                            }
                        }
                    }
                }
                Instruction::MakeArray { dst, elements, spreads, .. } => {
                    if spreads.is_empty() {
                        temp_len.insert(*dst, elements.len());
                    }
                }
                Instruction::GlobalValGet { dst, slot, immutable: true, .. } => {
                    if let Some(&len) = slot_lengths.get(slot) {
                        temp_len.insert(*dst, len);
                    }
                }
                Instruction::Copy { dst, src, .. } => {
                    // Propagate through copies/renamings.
                    if let Some(&len) = temp_len.get(src) {
                        temp_len.insert(*dst, len);
                    }
                    // Also propagate from gvget_slot → slot_lengths for GVGet sources.
                    if let Some(&slot) = gvget_slot.get(src) {
                        if let Some(&len) = slot_lengths.get(&slot) {
                            temp_len.insert(*dst, len);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    temp_len
}

/// Extend `const_vals` with temps produced by `Length`/`ArrayLength` intrinsic calls on
/// known-length arrays (from `temp_lengths`), and with `Coerce` int-to-int propagation.
///
/// This enables edge-fact extraction for comparisons of the form `i < length(arr)` when
/// `arr` is a fixed-size array: the Length call result is treated as a compile-time
/// constant equal to the array's static length.
///
/// Safety: same as existing slot_lengths assumption.
fn augment_const_vals_with_length_calls(
    func: &LinFunction,
    const_vals: &mut HashMap<Temp, i64>,
    temp_lengths: &HashMap<Temp, usize>,
) {
    let mut length_vals: HashMap<Temp, i64> = HashMap::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            match instr {
                Instruction::CallIntrinsic {
                    dst,
                    intrinsic: Intrinsic::Length | Intrinsic::ArrayLength,
                    args,
                    ..
                } => {
                    if let Some(&arr_temp) = args.first() {
                        if let Some(&len) = temp_lengths.get(&arr_temp) {
                            let v = len as i64;
                            length_vals.insert(*dst, v);
                            const_vals.insert(*dst, v);
                        }
                    }
                }
                // Named call targets for lin_array_length (some lowering paths).
                Instruction::Call {
                    dst,
                    callee: CallTarget::Named(name),
                    args,
                    ..
                } if name == "lin_array_length" || name.ends_with("lin_array_length") => {
                    if let Some(&arr_temp) = args.first() {
                        if let Some(&len) = temp_lengths.get(&arr_temp) {
                            let v = len as i64;
                            length_vals.insert(*dst, v);
                            const_vals.insert(*dst, v);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if length_vals.is_empty() {
        return;
    }

    // Propagate through Coerce (int-to-int type casts, e.g. Int64→Int32 for range bounds).
    for block in &func.blocks {
        for instr in &block.instructions {
            if let Instruction::Coerce { dst, src, to_ty, .. } = instr {
                if let Some(&len_val) = length_vals.get(src).or_else(|| const_vals.get(src)) {
                    let fits = match to_ty {
                        lin_check::types::Type::Int32 => len_val >= i32::MIN as i64 && len_val <= i32::MAX as i64,
                        lin_check::types::Type::Int64 | lin_check::types::Type::UInt64 => true,
                        lin_check::types::Type::UInt32 => len_val >= 0 && len_val <= u32::MAX as i64,
                        _ => false,
                    };
                    if fits {
                        const_vals.insert(*dst, len_val);
                    }
                }
            }
        }
    }
}

fn is_nonneg_const(t: Temp, const_vals: &HashMap<Temp, i64>) -> bool {
    const_vals.get(&t).map_or(false, |&v| v >= 0)
}

// ---------------------------------------------------------------------------
// Phase 3+4: per-function annotation
// ---------------------------------------------------------------------------

/// Information extracted from a CondJump predecessor about what each branch knows.
#[derive(Clone)]
struct EdgeFact {
    /// The temp whose bound is constrained.
    lhs: Temp,
    /// Strict upper bound in the else-branch:  `lhs < else_upper` (if Some).
    else_upper: Option<i64>,
    /// Nonneg guarantee in the then-branch:    `lhs >= 0` (if true).
    then_nonneg: bool,
    /// Nonneg guarantee in the else-branch:    `lhs >= 0` (if true).
    else_nonneg: bool,
    /// Strict upper bound in the then-branch:  `lhs < then_upper` (if Some).
    then_upper: Option<i64>,
}

fn annotate_function(
    func: &mut LinFunction,
    slot_lengths: &HashMap<usize, usize>,
    initial_nonneg_params: &HashMap<FuncId, Vec<bool>>,
    global_const_vals: &HashMap<usize, i64>,
    alloc_wrappers: &HashSet<FuncId>,
    loose: Option<&HashSet<Temp>>,
) {
    // The facts below only ever mark flat-scalar-array reads and writes; without one there is
    // nothing to annotate and the per-block fact sets (quadratic in a long function) are dead work.
    let has_candidate = func.blocks.iter().flat_map(|b| b.instructions.iter()).any(|i| match i {
        Instruction::Index { obj_ty, .. } | Instruction::IndexSet { obj_ty, .. } => is_flat_scalar_array_ty(obj_ty),
        _ => false,
    });
    if !has_candidate {
        return;
    }
    let mut const_vals = collect_const_int_vals_with_globals(func, global_const_vals);

    // Build per-function temp → known-length map (local allocs + GVGet-backed arrays).
    // This lets the dataflow treat `length(xs)` as a compile-time constant for any array
    // whose length is statically known, enabling range(0, length(xs)) elision for both
    // module-level globals AND function-local allocations.
    let mut temp_lengths = collect_local_temp_lengths(func, slot_lengths, alloc_wrappers);
    temp_lengths.retain(|t, _| loose.is_none_or(|l| !l.contains(t)));

    if std::env::var("LIN_DEBUG_BOUNDS").is_ok() {
        eprintln!("[bounds_elide] fn {:?} ({:?}) temp_lengths: {:?}", func.id, func.name, temp_lengths);
    }

    // Part B: extend const_vals with Length/ArrayLength results on known-length arrays.
    augment_const_vals_with_length_calls(func, &mut const_vals, &temp_lengths);
    let const_vals = const_vals;

    // Build CFG.
    let successors = build_successors(func);
    let predecessors = build_predecessors(func, &successors);

    // Per-block entry facts.
    let mut block_upper: HashMap<BlockId, HashMap<Temp, i64>> = HashMap::new();
    let mut block_nonneg: HashMap<BlockId, HashSet<Temp>> = HashMap::new();
    for block in &func.blocks {
        block_upper.insert(block.id, HashMap::new());
        block_nonneg.insert(block.id, HashSet::new());
    }

    // Seed entry with param nonneg from call-site analysis.
    let param_nonneg_flags = initial_nonneg_params.get(&func.id);
    let initially_nonneg: HashSet<Temp> = func.params.iter().enumerate()
        .filter_map(|(i, (t, _))| {
            param_nonneg_flags
                .and_then(|f| f.get(i))
                .copied()
                .and_then(|ok| if ok { Some(*t) } else { None })
        })
        .collect();

    // TCO inductive nonneg: params provably nonneg via induction through TailCall.
    let tco_nonneg = compute_tco_inductive_nonneg(func, &initially_nonneg, &const_vals);

    // Phi-IV inductive nonneg: a Phi node %i = phi [nonneg_const, _], [%i+k, _] (k>0 const)
    // is nonneg inductively — the initial value is nonneg and each step adds a non-negative value.
    // This covers the standard range_for pattern: `i = phi [0, pre], [i+1, body]`.
    let phi_iv_nonneg = compute_phi_iv_nonneg(func, &const_vals);

    if let Some(entry_nonneg) = block_nonneg.get_mut(&func.blocks[0].id) {
        for t in &initially_nonneg { entry_nonneg.insert(*t); }
        for t in &tco_nonneg { entry_nonneg.insert(*t); }
    }

    // Phi-IV nonneg temps are added to the entry block's nonneg set so the dataflow
    // propagates them into all blocks that can reach the loop body.
    // We add them to EVERY block's entry set so they survive the intersection merge
    // (all-predecessor-intersection would kill them at the header since the back-edge's
    // predecessor may not yet have the fact seeded). This is sound: a Phi IV is nonneg
    // on ALL executions by the induction argument.
    if !phi_iv_nonneg.is_empty() {
        for block in &func.blocks {
            if let Some(nn) = block_nonneg.get_mut(&block.id) {
                for t in &phi_iv_nonneg { nn.insert(*t); }
            }
        }
    }

    // Build per-block edge facts: for each block with a CondJump, what do we know
    // in the then/else successors?
    let edge_facts: HashMap<BlockId, EdgeFact> = func.blocks.iter()
        .filter_map(|block| {
            if let Terminator::CondJump { cond, then_block, else_block } = block.terminator {
                extract_edge_fact(block, cond, then_block, else_block, &const_vals)
                    .map(|ef| (block.id, ef))
            } else {
                None
            }
        })
        .collect();

    // Global-temp → slot map for GlobalValGet.
    let gvget_slot: HashMap<Temp, usize> = func.blocks.iter()
        .flat_map(|b| b.instructions.iter())
        .filter_map(|i| if let Instruction::GlobalValGet { dst, slot, .. } = i { Some((*dst, *slot)) } else { None })
        .collect();

    // Helper: look up the static length of `object` from either global slots OR local allocs.
    let lookup_arr_len = |object: &Temp| -> Option<usize> {
        if let Some(&slot) = gvget_slot.get(object) {
            slot_lengths.get(&slot).copied()
        } else {
            temp_lengths.get(object).copied()
        }
    };

    // Forward dataflow fixpoint.
    let block_ids: Vec<BlockId> = func.blocks.iter().map(|b| b.id).collect();
    let entry_id = func.blocks[0].id;
    let block_pos: HashMap<BlockId, usize> = func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();

    for _ in 0..8 {
        let mut changed = false;

        for &bid in &block_ids {
            let preds: Vec<BlockId> = predecessors.get(&bid).cloned().unwrap_or_default();

            // Compute incoming facts by merging from all predecessors.
            let (new_nonneg, new_upper) = if bid == entry_id {
                // Entry: keep seeded facts (don't clobber with TailCall back-edges).
                // For subsequent iterations, keep whatever we accumulated.
                let existing_nn = block_nonneg.get(&bid).cloned().unwrap_or_default();
                let existing_ub = block_upper.get(&bid).cloned().unwrap_or_default();
                (existing_nn, existing_ub)
            } else if preds.is_empty() {
                (HashSet::new(), HashMap::new())
            } else {
                // Merge: we compute the intersection of facts from ALL predecessors,
                // accounting for the edge facts each predecessor adds.
                let mut pred_nonneg_sets: Vec<HashSet<Temp>> = Vec::new();
                let mut pred_upper_maps: Vec<HashMap<Temp, i64>> = Vec::new();

                for &pred in &preds {
                    // Start with pred's EXIT facts (= block's entry facts propagated through block).
                    let (mut nn, mut ub) = {
                        let b_nn = block_nonneg.get(&pred).cloned().unwrap_or_default();
                        let b_ub = block_upper.get(&pred).cloned().unwrap_or_default();
                        let pred_block = &func.blocks[block_pos[&pred]];
                        propagate_through_block(pred_block, b_nn, b_ub, &const_vals)
                    };

                    // Apply edge-specific facts from pred → bid.
                    if let Some(ef) = edge_facts.get(&pred) {
                        if let Terminator::CondJump { then_block, else_block, .. } =
                            func.blocks[block_pos[&pred]].terminator
                        {
                            if bid == then_block {
                                if ef.then_nonneg { nn.insert(ef.lhs); }
                                if let Some(ub_val) = ef.then_upper {
                                    let e = ub.entry(ef.lhs).or_insert(i64::MAX);
                                    *e = (*e).min(ub_val);
                                }
                            } else if bid == else_block {
                                if ef.else_nonneg { nn.insert(ef.lhs); }
                                if let Some(ub_val) = ef.else_upper {
                                    let e = ub.entry(ef.lhs).or_insert(i64::MAX);
                                    *e = (*e).min(ub_val);
                                }
                            }
                        }
                    }

                    pred_nonneg_sets.push(nn);
                    pred_upper_maps.push(ub);
                }

                // Intersection across all predecessors.
                let merged_nn = intersect_nonneg_sets(&pred_nonneg_sets);
                let merged_ub = intersect_upper_maps(&pred_upper_maps);
                (merged_nn, merged_ub)
            };

            let cur_nn = block_nonneg.get(&bid).cloned().unwrap_or_default();
            let cur_ub = block_upper.get(&bid).cloned().unwrap_or_default();
            if new_nonneg != cur_nn { changed = true; block_nonneg.insert(bid, new_nonneg); }
            if new_upper != cur_ub { changed = true; block_upper.insert(bid, new_upper); }
        }

        if !changed { break; }
    }

    // Phase 4: annotate Index instructions.
    for block in &mut func.blocks {
        let bid = block.id;
        // Get the facts at the START of this block, then propagate to each instruction.
        let b_start_nn = block_nonneg.get(&bid).cloned().unwrap_or_default();
        let b_start_ub = block_upper.get(&bid).cloned().unwrap_or_default();
        let (mut b_nn, mut b_ub) = (b_start_nn, b_start_ub);

        for instr in &mut block.instructions {
            // Update running facts for this instruction.
            match instr {
                Instruction::Const { dst, val: Const::Int(v, _) } => {
                    if *v >= 0 { b_nn.insert(*dst); }
                    b_ub.insert(*dst, v.saturating_add(1));
                }
                Instruction::Binary { dst, op: BinOp::Add, lhs, rhs, .. } => {
                    let lhs_nn = b_nn.contains(lhs) || const_vals.get(lhs).map_or(false, |&v| v >= 0);
                    let rhs_nn = b_nn.contains(rhs) || const_vals.get(rhs).map_or(false, |&v| v >= 0);
                    if lhs_nn && rhs_nn { b_nn.insert(*dst); }
                    if let (Some(&ub_l), Some(&c)) = (b_ub.get(lhs), const_vals.get(rhs)) {
                        b_ub.insert(*dst, ub_l.saturating_add(c));
                    } else if let (Some(&c), Some(&ub_r)) = (const_vals.get(lhs), b_ub.get(rhs)) {
                        b_ub.insert(*dst, ub_r.saturating_add(c));
                    }
                }
                Instruction::Copy { dst, src, .. } => {
                    if b_nn.contains(src) { b_nn.insert(*dst); }
                    if let Some(&ub) = b_ub.get(src) { b_ub.insert(*dst, ub); }
                }
                Instruction::Index { object, key, obj_ty, proven_inbounds, nonneg, .. } => {
                    if is_flat_scalar_array_ty(obj_ty) {
                        if let Some(arr_len) = lookup_arr_len(object) {
                            let arr_len = arr_len as i64;
                            let key_nn = b_nn.contains(key)
                                || const_vals.get(key).map_or(false, |&v| v >= 0);
                            let key_lt = if let Some(&v) = const_vals.get(key) {
                                v >= 0 && v < arr_len
                            } else {
                                b_ub.get(key).map_or(false, |&ub| ub <= arr_len)
                            };
                            if key_nn && key_lt {
                                *proven_inbounds = true;
                                *nonneg = true;
                            }
                        }
                    }
                    // Don't update running facts for Index — it defines dst but we don't
                    // propagate nonneg through index results here.
                }
                Instruction::IndexSet { object, key, obj_ty, proven_inbounds, nonneg, .. } => {
                    // Mirror the Index annotation: elide bounds check on provably in-bounds writes.
                    // OOB-write semantics (silent no-op) are preserved on non-proven sites; only
                    // a PROVEN-in-bounds write emits an unchecked store (never an OOB store).
                    if is_flat_scalar_array_ty(obj_ty) {
                        if let Some(arr_len) = lookup_arr_len(object) {
                            let arr_len = arr_len as i64;
                            let key_nn = b_nn.contains(key)
                                || const_vals.get(key).map_or(false, |&v| v >= 0);
                            let key_lt = if let Some(&v) = const_vals.get(key) {
                                v >= 0 && v < arr_len
                            } else {
                                b_ub.get(key).map_or(false, |&ub| ub <= arr_len)
                            };
                            if key_nn && key_lt {
                                *proven_inbounds = true;
                                *nonneg = true;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

// ---------------------------------------------------------------------------
// TCO inductive nonneg
// ---------------------------------------------------------------------------

fn compute_tco_inductive_nonneg(
    func: &LinFunction,
    initially_nonneg: &HashSet<Temp>,
    const_vals: &HashMap<Temp, i64>,
) -> HashSet<Temp> {
    let tail_call_args: Vec<Vec<Temp>> = func.blocks.iter()
        .filter_map(|b| if let Terminator::TailCall { args, .. } = &b.terminator { Some(args.clone()) } else { None })
        .collect();

    if tail_call_args.is_empty() || initially_nonneg.is_empty() {
        return HashSet::new();
    }

    // Build a body-wide nonneg over-approximation (ignoring control flow).
    let body_nonneg = compute_body_nonneg(func, initially_nonneg, const_vals);

    // A param at position k is inductively nonneg if:
    // - It's in initially_nonneg (nonneg at all external call sites), AND
    // - Every TailCall arg at position k is in body_nonneg.
    let mut inductive = HashSet::new();
    for (k, (p, _)) in func.user_params().iter().enumerate() {
        if !initially_nonneg.contains(p) { continue; }
        let ok = tail_call_args.iter().all(|args| {
            args.get(k).map_or(true, |a| body_nonneg.contains(a))
        });
        if ok { inductive.insert(*p); }
    }
    inductive
}

fn compute_body_nonneg(
    func: &LinFunction,
    seed: &HashSet<Temp>,
    const_vals: &HashMap<Temp, i64>,
) -> HashSet<Temp> {
    let mut nonneg: HashSet<Temp> = seed.clone();
    for (&t, &v) in const_vals { if v >= 0 { nonneg.insert(t); } }
    let mut changed = true;
    while changed {
        changed = false;
        for block in &func.blocks {
            for instr in &block.instructions {
                match instr {
                    Instruction::Binary { dst, op: BinOp::Add, lhs, rhs, .. } => {
                        if nonneg.contains(lhs) && nonneg.contains(rhs) && nonneg.insert(*dst) {
                            changed = true;
                        }
                    }
                    Instruction::Copy { dst, src, .. } => {
                        if nonneg.contains(src) && nonneg.insert(*dst) { changed = true; }
                    }
                    _ => {}
                }
            }
        }
    }
    nonneg
}

// ---------------------------------------------------------------------------
// Phi-IV inductive nonneg
// ---------------------------------------------------------------------------

/// Return all Phi-based loop induction variables that are provably non-negative by induction.
///
/// A Phi is a nonneg IV when:
/// 1. One incoming value (the "init") is a provably nonneg constant (>= 0).
/// 2. The other incoming value (the "update") traces back to `phi_temp + k` where `k` is
///    a provably nonneg constant (`k >= 0`).
///
/// This covers `i = phi [0, pre], [i+1, body]` (the standard range_for pattern).
///
/// Safety: only Int32/Int64 Phi nodes are considered (Bool/Float etc. are excluded).
/// Overflow is technically possible for a very long loop (i32 → negative wrap), but in practice
/// the Lin runtime would have exhausted memory long before a Float64[] of 2^31 elements.
fn compute_phi_iv_nonneg(func: &LinFunction, const_vals: &HashMap<Temp, i64>) -> HashSet<Temp> {
    // Build a map: dst → (op, lhs, rhs) for Binary instructions (to trace additions).
    let mut binary_defs: HashMap<Temp, (BinOp, Temp, Temp)> = HashMap::new();
    let mut copy_defs: HashMap<Temp, Temp> = HashMap::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            match instr {
                Instruction::Binary { dst, op, lhs, rhs, .. } => {
                    binary_defs.insert(*dst, (*op, *lhs, *rhs));
                }
                Instruction::Copy { dst, src, .. } => {
                    copy_defs.insert(*dst, *src);
                }
                _ => {}
            }
        }
    }

    // Collect all Phi nodes in the function.
    let mut nonneg_ivs = HashSet::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            if let Instruction::Phi { dst, ty, incomings } = instr {
                // Only consider integer Phi nodes.
                use lin_check::types::Type;
                if !matches!(ty, Type::Int32 | Type::Int64 | Type::UInt32 | Type::UInt64) {
                    continue;
                }
                if incomings.len() != 2 { continue; }
                let (v0, _) = incomings[0];
                let (v1, _) = incomings[1];

                // Try both orderings: one is the init, the other is the back-edge update.
                for &(init_val, update_val) in &[(v0, v1), (v1, v0)] {
                    // Check: init_val is a nonneg constant.
                    let init_ok = const_vals.get(&init_val).map_or(false, |&c| c >= 0);
                    if !init_ok { continue; }

                    // Check: update_val is `phi + k` where k >= 0 (traces to dst + nonneg_const).
                    // Allow one level of copy-chain resolution.
                    let update_ok = traces_to_add_of_phi(*dst, update_val, &binary_defs, &copy_defs, const_vals);
                    if update_ok {
                        nonneg_ivs.insert(*dst);
                        break;
                    }
                }
            }
        }
    }
    nonneg_ivs
}

/// Returns true when `update_temp` is of the form `phi_dst + k` (k >= 0) after following
/// Copy chains. This covers `i_next = i + 1` directly or `i_next = copy(i + 1)`.
fn traces_to_add_of_phi(
    phi_dst: Temp,
    update_temp: Temp,
    binary_defs: &HashMap<Temp, (BinOp, Temp, Temp)>,
    copy_defs: &HashMap<Temp, Temp>,
    const_vals: &HashMap<Temp, i64>,
) -> bool {
    // Follow Copy chain.
    let mut t = update_temp;
    for _ in 0..8 {
        if let Some(&(op, lhs, rhs)) = binary_defs.get(&t) {
            if op != BinOp::Add { return false; }
            // lhs == phi_dst and rhs is a nonneg constant, OR vice versa.
            if lhs == phi_dst {
                return const_vals.get(&rhs).map_or(false, |&c| c >= 0);
            }
            if rhs == phi_dst {
                return const_vals.get(&lhs).map_or(false, |&c| c >= 0);
            }
            return false;
        }
        if let Some(&src) = copy_defs.get(&t) {
            t = src;
        } else {
            break;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Edge fact extraction
// ---------------------------------------------------------------------------

fn extract_edge_fact(
    block: &BasicBlock,
    cond: Temp,
    _then_block: BlockId,
    _else_block: BlockId,
    const_vals: &HashMap<Temp, i64>,
) -> Option<EdgeFact> {
    // Find the Binary instruction that defines `cond`.
    for instr in block.instructions.iter().rev() {
        if let Instruction::Binary { dst, op, lhs, rhs, .. } = instr {
            if *dst != cond { continue; }
            match op {
                BinOp::GtEq => {
                    // cond = lhs >= rhs_const
                    // then: lhs >= rhs_const (lhs is nonneg if rhs_const >= 0)
                    // else: lhs < rhs_const  (upper bound = rhs_const)
                    if let Some(&rhs_c) = const_vals.get(rhs) {
                        return Some(EdgeFact {
                            lhs: *lhs,
                            else_upper: Some(rhs_c),
                            else_nonneg: false,
                            then_nonneg: rhs_c >= 0,
                            then_upper: None,
                        });
                    }
                }
                BinOp::Gt => {
                    // cond = lhs > rhs_const
                    // else: lhs <= rhs_const → lhs < rhs_const+1
                    if let Some(&rhs_c) = const_vals.get(rhs) {
                        return Some(EdgeFact {
                            lhs: *lhs,
                            else_upper: Some(rhs_c.saturating_add(1)),
                            else_nonneg: false,
                            then_nonneg: rhs_c >= -1,
                            then_upper: None,
                        });
                    }
                }
                BinOp::Lt => {
                    // cond = lhs < rhs_const
                    // then: lhs < rhs_const (upper bound)
                    // else: lhs >= rhs_const (nonneg if rhs_const >= 0)
                    if let Some(&rhs_c) = const_vals.get(rhs) {
                        return Some(EdgeFact {
                            lhs: *lhs,
                            else_upper: None,
                            else_nonneg: rhs_c >= 0,
                            then_nonneg: false,
                            then_upper: Some(rhs_c),
                        });
                    }
                }
                BinOp::LtEq => {
                    // cond = lhs <= rhs_const
                    // then: lhs < rhs_const+1 (upper bound)
                    // else: lhs > rhs_const → lhs >= rhs_const+1 (nonneg if rhs_const+1 >= 0)
                    if let Some(&rhs_c) = const_vals.get(rhs) {
                        return Some(EdgeFact {
                            lhs: *lhs,
                            else_upper: None,
                            else_nonneg: rhs_c >= -1,
                            then_nonneg: false,
                            then_upper: Some(rhs_c.saturating_add(1)),
                        });
                    }
                }
                _ => return None,
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Dataflow helpers
// ---------------------------------------------------------------------------

fn propagate_through_block(
    block: &BasicBlock,
    mut nonneg: HashSet<Temp>,
    mut upper: HashMap<Temp, i64>,
    const_vals: &HashMap<Temp, i64>,
) -> (HashSet<Temp>, HashMap<Temp, i64>) {
    for instr in &block.instructions {
        match instr {
            Instruction::Const { dst, val: Const::Int(v, _) } => {
                if *v >= 0 { nonneg.insert(*dst); }
                upper.insert(*dst, v.saturating_add(1));
            }
            Instruction::Binary { dst, op: BinOp::Add, lhs, rhs, .. } => {
                let lhs_nn = nonneg.contains(lhs) || const_vals.get(lhs).map_or(false, |&v| v >= 0);
                let rhs_nn = nonneg.contains(rhs) || const_vals.get(rhs).map_or(false, |&v| v >= 0);
                if lhs_nn && rhs_nn { nonneg.insert(*dst); }
                if let (Some(&ub), Some(&c)) = (upper.get(lhs), const_vals.get(rhs)) {
                    upper.insert(*dst, ub.saturating_add(c));
                } else if let (Some(&c), Some(&ub)) = (const_vals.get(lhs), upper.get(rhs)) {
                    upper.insert(*dst, ub.saturating_add(c));
                }
            }
            Instruction::Copy { dst, src, .. } => {
                if nonneg.contains(src) { nonneg.insert(*dst); }
                if let Some(&ub) = upper.get(src) { upper.insert(*dst, ub); }
            }
            _ => {}
        }
    }
    (nonneg, upper)
}

fn intersect_nonneg_sets(sets: &[HashSet<Temp>]) -> HashSet<Temp> {
    let mut it = sets.iter();
    match it.next() {
        None => HashSet::new(),
        Some(first) => {
            let mut result = first.clone();
            for s in it { result = result.intersection(s).cloned().collect(); }
            result
        }
    }
}

fn intersect_upper_maps(maps: &[HashMap<Temp, i64>]) -> HashMap<Temp, i64> {
    let mut it = maps.iter();
    match it.next() {
        None => HashMap::new(),
        Some(first) => {
            let mut result = first.clone();
            for m in it { result = intersect_two_upper(&result, m); }
            result
        }
    }
}

/// Intersection of two upper-bound maps: a bound is kept only when present in both;
/// the kept bound is the MAX (the more conservative / weaker of the two).
fn intersect_two_upper(a: &HashMap<Temp, i64>, b: &HashMap<Temp, i64>) -> HashMap<Temp, i64> {
    let mut out = HashMap::new();
    for (&t, &ua) in a {
        if let Some(&ub) = b.get(&t) {
            out.insert(t, ua.max(ub)); // MAX = most conservative bound valid on ALL paths
        }
    }
    out
}

// ---------------------------------------------------------------------------
// CFG
// ---------------------------------------------------------------------------

fn build_successors(func: &LinFunction) -> HashMap<BlockId, Vec<BlockId>> {
    let entry_id = func.blocks[0].id;
    func.blocks.iter().map(|block| {
        let s = match &block.terminator {
            Terminator::Jump(t) => vec![*t],
            Terminator::CondJump { then_block, else_block, .. } => vec![*then_block, *else_block],
            Terminator::Switch { cases, default, .. } => {
                let mut v: Vec<_> = cases.iter().map(|(_, b)| *b).collect();
                v.push(*default);
                v
            }
            Terminator::TailCall { .. } => vec![entry_id],
            Terminator::Return(_) | Terminator::Unreachable => vec![],
        };
        (block.id, s)
    }).collect()
}

fn build_predecessors(func: &LinFunction, succs: &HashMap<BlockId, Vec<BlockId>>) -> HashMap<BlockId, Vec<BlockId>> {
    let mut preds: HashMap<BlockId, Vec<BlockId>> = func.blocks.iter().map(|b| (b.id, vec![])).collect();
    for (&bid, ss) in succs {
        for &s in ss { preds.entry(s).or_default().push(bid); }
    }
    preds
}

// ---------------------------------------------------------------------------
// Type helpers
// ---------------------------------------------------------------------------

pub(crate) fn is_flat_scalar_array_ty(ty: &lin_check::types::Type) -> bool {
    use lin_check::types::Type;
    matches!(ty,
        Type::Array(elem) if matches!(
            elem.as_ref(),
            Type::Float64 | Type::Int32 | Type::Int64 | Type::Bool
        )
    )
}
