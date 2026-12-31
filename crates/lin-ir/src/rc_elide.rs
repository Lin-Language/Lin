//! RC elision pass for LinIR.
//!
//! Eliminates Retain/Release pairs where the retained value's live range does
//! not span any allocation, call site, or escape that could observe the
//! refcount or create an independent owner.
//!
//! # Soundness invariant
//!
//! The ONLY safe transformation here is to remove a *balanced* Retain/Release
//! pair: removing exactly one Retain and exactly one matching Release leaves the
//! program's net refcount of the temp unchanged on every control-flow path. It
//! is always acceptable to elide LESS (a kept redundant pair is a perf cost, not
//! a bug); it is NEVER acceptable to leave the program unbalanced on any path.
//! The pass therefore fails *toward not eliding* whenever pairing or
//! post-dominance is uncertain.
//!
//! # Algorithm
//!
//! 1. Run liveness analysis on the function (`liveness`) and compute
//!    post-dominators (`PostDom`) over the CFG.
//! 2. For each Retain of an RC-typed temp at (block, i):
//!    - **Same block**: pair with the first *unclaimed* Release of the temp
//!      after the Retain (one-to-one — a Release already claimed by an earlier
//!      Retain is skipped). The span between them must have *no interference*:
//!      no call/alloc/escape, no Release of the temp, and no further Retain of
//!      the temp (an intervening same-temp Retain is treated as interference so
//!      the one-to-one pairing stays unambiguous and we never elide across it).
//!    - **Cross block**: a BFS across CFG successors finds the block holding the
//!      matching unclaimed Release. The pair is only elided when **the Release's
//!      block post-dominates the Retain's block** — i.e. the Release is reached
//!      on *every* path leaving the Retain. Without post-dominance the Release
//!      covers only some successor paths and eliding the Retain would leak on
//!      the others (the original cross-block soundness hole).
//! 3. **Elision gate**: a pair is elided when EITHER:
//!    - **Liveness last-use**: liveness confirms the temp is *dead immediately
//!      after the matched Release* (a true last-use — the final drop). In this
//!      case the Release actually frees the value and eliding the Retain/Release
//!      is sound because no other owner is in play.
//!    - **All-Borrow path**: the full path from Retain to Release (retain-block
//!      tail, all intermediate idom-chain blocks, and release-block prefix) is
//!      interference-free — meaning no instruction on that path creates an
//!      independent owner of the temp. In this case the Retain/Release pair is
//!      a no-op: an outer reference already keeps the value alive; removing the
//!      inner pair leaves RC balanced on every execution path. This is the key
//!      case for "read-only loop body" patterns like passing a FieldGet result
//!      to a Borrow-convention imported function on each loop iteration.
//! 4. Remove the elided Retain/Release pairs from the instruction lists.
//!
//! This is a conservative approximation: we err on the side of keeping RC ops
//! when pairing, the path, post-dominance, or liveness is uncertain (aliasing,
//! indirect calls, branchy releases).
//!
//! Reference: Reinking et al., "Perceus: Garbage Free Reference Counting with
//! Reuse", PLDI 2021.

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;
use std::collections::{BTreeSet, HashMap, HashSet};

use lin_check::types::Type;

use crate::ir::*;
use crate::liveness::Liveness;
use crate::rc_insert::Facts;
use crate::ownership_verify::intrinsic_conventions;


/// Extract a name → param-conventions map from an already-inferred module.
///
/// Used by callers to accumulate import-module conventions into a `named_conv_map` that is then
/// passed to `elide_rc` for the importing (main) module, so that Named calls to imported
/// functions can be treated as non-interference when their parameters are all Borrow/Inout.
pub fn extract_named_conventions(module: &LinModule) -> HashMap<String, Vec<Convention>> {
    module
        .functions
        .iter()
        .filter_map(|f| f.name.as_deref().map(|n| (n.to_string(), f.param_conventions.clone())))
        .collect()
}

/// Run the RC elision pass on all functions in a module, mutating in place.
///
/// `named_conv_map` maps mangled symbol names (e.g. `_timetable_departureTime`) to their
/// inferred param-convention vectors. Built by the caller from previously-compiled import
/// modules via [`extract_named_conventions`]. Pass an empty map when no cross-module
/// convention information is available (e.g. for standalone import compilation).
thread_local! {
    /// Set while eliding a function whose RC the insertion pass placed (`LinFunction::rc_inserted`).
    static STRICT_VIEWS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The temps of the classes the pass took (`LinFunction::rc_taken`): only a release of one of these can free a container early.
    static STRICT_TAKEN: std::cell::RefCell<std::collections::HashSet<Temp>> = std::cell::RefCell::new(std::collections::HashSet::new());
}

fn strict_views() -> bool {
    STRICT_VIEWS.with(|c| c.get())
}

pub fn elide_rc(module: &mut LinModule, named_conv_map: &HashMap<String, Vec<Convention>>) {
    // Build a stable function-id → convention table before mutating.
    // We only need the param_conventions (populated by infer_conventions which runs first).
    let conv_map: HashMap<FuncId, Vec<Convention>> = module
        .functions
        .iter()
        .map(|f| (f.id, f.param_conventions.clone()))
        .collect();

    let writes = std::rc::Rc::new(Writes::build(module));
    for func in &mut module.functions {
        STRICT_VIEWS.with(|c| c.set(func.rc_inserted));
        STRICT_TAKEN.with(|c| *c.borrow_mut() = func.rc_taken.clone());
        set_slot_ctx(func, &writes);
        // These passes remove instructions only, so one post-dominator tree serves all three.
        let postdom = &PostDom::compute(func);
        // Computed by the first pass with a pair to judge, and kept until a pass changes the function.
        let mut liveness = OnceCell::new();
        if elide_rc_fn(func, postdom, &liveness, &conv_map, named_conv_map) {
            liveness = OnceCell::new();
        }
        if elide_clonebox_reads_fn(func, postdom, &liveness, &conv_map, named_conv_map) {
            liveness = OnceCell::new();
        }
        elide_fieldget_retain_fn(func, postdom, &liveness, &conv_map, named_conv_map);
    }
    STRICT_VIEWS.with(|c| c.set(false));
    SLOT_CTX.with(|c| *c.borrow_mut() = None);
    VIEW_WRITES.with(|c| *c.borrow_mut() = None);
    VIEW_CALLS.with(|c| c.borrow_mut().clear());
}

fn elide_rc_fn(func: &mut LinFunction, postdom: &PostDom, live: &OnceCell<Liveness>, conv_map: &HashMap<FuncId, Vec<Convention>>, named_conv_map: &HashMap<String, Vec<Convention>>) -> bool {
    // Build a map from BlockId → index in func.blocks for fast lookup.
    let block_index: HashMap<BlockId, usize> = func
        .blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.id, i))
        .collect();

    // Collect (block_idx, instr_idx) pairs to remove.
    let mut to_remove: HashSet<(usize, usize)> = HashSet::new();
    // A borrowed read whose container a call may change while the read is live keeps its Retain/Release: the pair is
    // what holds the value across that call (#519). The path checks below only walk the post-dominator chain, so a call
    // in a loop body or one arm of a branch would be missed; liveness sees every block.
    let view_pinned = views_live_across_a_clobber(func, live);
    let flow = OnceCell::new();

    for block_idx in 0..func.blocks.len() {
        let instrs = func.blocks[block_idx].instructions.clone();

        // For each Retain, look forward for its matching Release with a clean path.
        for (retain_idx, instr) in instrs.iter().enumerate() {
            let Instruction::Retain { val: retain_val, ty } = instr else {
                continue;
            };
            if !is_rc_type(ty) || view_pinned.contains(retain_val) {
                continue;
            }

            // --- same-block search ---
            // Pair with the first Release of `temp` that has NOT already been claimed by an
            // earlier Retain. Retain/Release elision must be ONE-TO-ONE: when a temp is
            // retained N times and released N times in the same block (e.g. a heap parameter
            // read N>1 times — each read emits a Retain and registers a scope-exit Release),
            // every Retain pairing to the SAME first Release would elide N Retains but, since
            // `to_remove` is a set, only ONE Release — leaving N-1 unbalanced Releases and an
            // over-release (use-after-free). Skipping already-claimed Releases keeps the
            // pairing balanced.
            if let Some(release_idx) =
                find_paired_release_in_block(*retain_val, retain_idx, &instrs, |i| {
                    to_remove.contains(&(block_idx, i))
                })
            {
                if path_has_no_interference(*retain_val, retain_idx, release_idx, &instrs, conv_map, named_conv_map)
                    && release_is_last_use(
                        live.get_or_init(|| Liveness::compute(func)),
                        &func.blocks[block_idx],
                        release_idx,
                        *retain_val,
                    )
                {
                    to_remove.insert((block_idx, retain_idx));
                    to_remove.insert((block_idx, release_idx));
                }
                // Found a same-block Release (clean or not) — do not also do cross-block BFS.
                continue;
            }
            // No UNCLAIMED Release found. If the block nonetheless contains a Release of the
            // temp (already claimed by an earlier Retain), this Retain is matched in-block too:
            // leave it as-is (it stays) and do NOT fall through to the cross-block search, which
            // would mis-pair it with a Release in a successor block.
            if find_paired_release_in_block(*retain_val, retain_idx, &instrs, |_| false).is_some() {
                continue;
            }

            // The same-block search either found nothing or found a redefinition.
            // Check whether the temp reaches end-of-block without redefinition or
            // Release; if not, there is nothing to match cross-block.
            if !temp_survives_to_block_end(*retain_val, retain_idx, &instrs) {
                continue;
            }

            // --- cross-block BFS ---
            // The tail of the current block (instructions after the Retain) must
            // itself be clean before we leave the block.
            let tail_clean =
                path_has_no_interference(*retain_val, retain_idx, instrs.len(), &instrs, conv_map, named_conv_map);
            if !tail_clean {
                continue;
            }

            if let Some((release_block_idx, release_instr_idx)) = find_paired_release_cross_block(
                *retain_val,
                block_idx,
                func,
                &block_index,
                &to_remove,
                postdom,
                conv_map,
                named_conv_map,
            ) {
                let release_block_id = func.blocks[release_block_idx].id;
                let retain_block_id = func.blocks[block_idx].id;
                // The release block's prefix (before the Release) must also be clean.
                let prefix_clean = path_has_no_interference(
                    *retain_val,
                    usize::MAX, // sentinel: start from instruction 0
                    release_instr_idx,
                    &func.blocks[release_block_idx].instructions,
                    conv_map,
                    named_conv_map,
                );
                // SOUNDNESS: the Release must be reached on EVERY path leaving the
                // Retain. If the release block only post-dominates the retain block
                // along some successor edges, eliding the Retain leaks on the others.
                // ...and every path TO the Release must pass through the Retain's block: a Release
                // also reachable from an entry path that skips the Retain (e.g. a `match`/`if` merge
                // after an arm that retained plus an arm that did not) would lose its decrement on
                // that other path -- a leak on the bypassing path (#272: generic stream `collect`).
                let release_postdominates =
                    postdom.post_dominates(release_block_id, retain_block_id)
                        && !release_reachable_bypassing(func, retain_block_id, release_block_id);
                if region_clobbers_borrowed_read(func, retain_block_id, release_block_id, *retain_val) {
                    continue;
                }
                // The value may be one read out of a list or record, which the pair keeps once that lets go of it.
                let between = flow.get_or_init(|| Flow::of(func)).between(retain_block_id, release_block_id);
                if func.blocks.iter().filter(|b| between.blocks.contains(&b.id)).any(|b| b.instructions.iter().any(|i| may_drop_a_holder(func, i))) {
                    continue;
                }
                let (from, to) = ((block_idx, retain_idx), (release_block_idx, release_instr_idx));
                if flow.get_or_init(|| Flow::of(func)).taken_between(func, from, to, *retain_val, conv_map, named_conv_map) {
                    continue;
                }
                // Liveness gate: a pair is elided either when the Release is the
                // temp's true last-use (the normal last-drop case), OR when the full
                // path tail→intermediates→prefix is interference-free (`tail_clean &&
                // prefix_clean`, with intermediate blocks already verified by
                // `find_paired_release_cross_block`). In the interference-free case the
                // pair is a no-op: no independent owner is created between Retain and
                // Release, so an outer reference already keeps the value alive and
                // removing the inner pair leaves RC balanced on every path.
                let last_use = release_is_last_use(
                    live.get_or_init(|| Liveness::compute(func)),
                    &func.blocks[release_block_idx],
                    release_instr_idx,
                    *retain_val,
                );
                // `tail_clean` was checked above (at lines 176-180); if we reach here it
                // is `true`. `prefix_clean` is the release-block prefix check above.
                // Together they mean the whole path is interference-free.
                let path_all_borrow = tail_clean && prefix_clean;
                if prefix_clean && release_postdominates && (last_use || path_all_borrow) {
                    to_remove.insert((block_idx, retain_idx));
                    to_remove.insert((release_block_idx, release_instr_idx));
                }
            }
        }
    }

    // Remove instructions in reverse order so indices stay valid.
    remove_marked(func, &to_remove);
    !to_remove.is_empty()
}

/// Remove the marked `(block, instruction)` positions, highest index first so the rest stay valid.
fn remove_marked(func: &mut LinFunction, to_remove: &HashSet<(usize, usize)>) {
    let mut by_block: HashMap<usize, Vec<usize>> = HashMap::new();
    for &(b, i) in to_remove {
        by_block.entry(b).or_default().push(i);
    }
    for (block_idx, mut idxs) in by_block {
        idxs.sort_unstable_by(|a, b| b.cmp(a));
        for idx in idxs {
            func.blocks[block_idx].instructions.remove(idx);
            // Keep the parallel debug-span side-table in lockstep (only populated in --debug builds).
            if idx < func.blocks[block_idx].instr_spans.len() {
                func.blocks[block_idx].instr_spans.remove(idx);
            }
        }
    }
}

fn is_rc_type(ty: &Type) -> bool {
    is_concrete_rc_ty(ty)
}

/// Find the Release instruction paired with the Retain at `retain_idx` in the
/// *same* block. Returns `None` if the temp is redefined before a Release
/// (a different value) or if no Release is found in this block.
fn find_paired_release_in_block(
    temp: Temp,
    retain_idx: usize,
    instrs: &[Instruction],
    is_claimed: impl Fn(usize) -> bool,
) -> Option<usize> {
    for i in (retain_idx + 1)..instrs.len() {
        match &instrs[i] {
            // Skip a Release already claimed (paired+elided) by an earlier Retain so each
            // Release matches at most one Retain (one-to-one elision).
            Instruction::Release { val, .. } if *val == temp && is_claimed(i) => continue,
            Instruction::Release { val, .. } if *val == temp => return Some(i),
            other => {
                let (_uses, defs) = crate::liveness::instr_use_def(other);
                // If temp is redefined, the Retain was for a different live range.
                if defs.contains(&temp) {
                    return None;
                }
            }
        }
    }
    None
}

/// Returns true when `temp` is still live (not redefined, not released) from
/// `retain_idx` to the end of the instruction list — i.e., it could potentially
/// be matched by a Release in a successor block.
fn temp_survives_to_block_end(temp: Temp, retain_idx: usize, instrs: &[Instruction]) -> bool {
    for instr in &instrs[(retain_idx + 1)..] {
        match instr {
            Instruction::Release { val, .. } if *val == temp => return false,
            other => {
                let (_uses, defs) = crate::liveness::instr_use_def(other);
                if defs.contains(&temp) {
                    return false;
                }
            }
        }
    }
    true
}

/// Walk down the post-dominator chain from the retain's block to find the
/// paired Release for `temp`.
///
/// The key insight: `PostDom` already tells us which blocks post-dominate the
/// retain's block.  Walking the *immediate post-dominator* chain (the unique
/// path of idom nodes from `origin` upward through the post-dominator tree)
/// visits only blocks guaranteed to be on EVERY path from the retain.  This
/// is strictly safer than BFS (which could follow a branch that only reaches
/// the Release on some paths) and removes the arbitrary `BFS_BLOCK_LIMIT` cap.
///
/// For each block on the chain:
///   - If it contains an unclaimed Release of `temp`, that is the candidate.
///   - If it contains interference (call/alloc/escape) or redefines `temp`,
///     we stop walking (path is tainted).
///   - Otherwise keep walking to the next immediate post-dominator.
///
/// We only accept the pair when the release block post-dominates the retain
/// block — guaranteed by construction here since every block on the idom chain
/// post-dominates the origin.
fn find_paired_release_cross_block(
    temp: Temp,
    origin_block_idx: usize,
    func: &LinFunction,
    block_index: &HashMap<BlockId, usize>,
    claimed: &HashSet<(usize, usize)>,
    postdom: &PostDom,
    conv_map: &HashMap<FuncId, Vec<Convention>>,
    named_conv_map: &HashMap<String, Vec<Convention>>,
) -> Option<(usize, usize)> {
    let origin_id = func.blocks[origin_block_idx].id;

    // Walk the immediate post-dominator chain.  We build it by following
    // `idom` at each step, stopping when we revisit a node (cycle guard) or
    // reach a node that no longer post-dominates the origin.
    let mut current_id = origin_id;
    let mut visited: HashSet<BlockId> = HashSet::new();
    visited.insert(origin_id);

    loop {
        let Some(next_id) = postdom.idom(current_id) else { break };
        // Cycle guard (idom of the exit node may point to itself).
        if visited.contains(&next_id) {
            break;
        }
        visited.insert(next_id);

        // Every block on the idom chain post-dominates the origin by definition —
        // no need to re-check `post_dominates`.
        let Some(&idx) = block_index.get(&next_id) else { break };
        let block = &func.blocks[idx];

        // Does this block contain the Release?
        if let Some(release_pos) =
            find_release_at_block_start(temp, block, |i| claimed.contains(&(idx, i)))
        {
            return Some((idx, release_pos));
        }

        // If the block is tainted (interference or temp redefined) we cannot
        // skip over it; stop the walk.
        if !block_is_clean_for(temp, block, conv_map, named_conv_map) || !block_temp_survives(temp, block) {
            break;
        }

        current_id = next_id;
    }

    None
}

/// Find the index of the first Release for `temp` in `block`.
/// Returns `None` if not found, or if a redefinition appears before the Release.
fn find_release_at_block_start(
    temp: Temp,
    block: &BasicBlock,
    is_claimed: impl Fn(usize) -> bool,
) -> Option<usize> {
    for (i, instr) in block.instructions.iter().enumerate() {
        match instr {
            Instruction::Release { val, .. } if *val == temp && is_claimed(i) => continue,
            Instruction::Release { val, .. } if *val == temp => return Some(i),
            other => {
                let (_uses, defs) = crate::liveness::instr_use_def(other);
                if defs.contains(&temp) {
                    return None;
                }
            }
        }
    }
    None
}

/// Returns true if `block` contains no call, allocation, or Release of `temp`
/// (i.e., the block is safe to traverse for cross-block elision).
fn block_is_clean_for(
    temp: Temp,
    block: &BasicBlock,
    conv_map: &HashMap<FuncId, Vec<Convention>>,
    named_conv_map: &HashMap<String, Vec<Convention>>,
) -> bool {
    for instr in &block.instructions {
        if instr_is_interference(temp, instr, conv_map, named_conv_map) {
            return false;
        }
    }
    true
}

/// An instruction "interferes" with a Retain/Release pair around `temp` if it could
/// observe the refcount or create an independent owner — in which case the pair is NOT
/// redundant and must be kept. This covers two categories:
///   - calls/allocations that may alias or trigger reuse, and
///   - *escapes*: instructions that store `temp` (or any value) into a longer-lived
///     location (a heap cell, an array/object slot, a module global) that will release
///     its own reference later. A retain balancing such an escape is load-bearing; eliding
///     it causes a use-after-free when the second owner releases. The escape checks are
///     value-agnostic (any escape on the path taints it) to stay conservative.
///
/// Convention-aware exceptions: a `CallIntrinsic` or `Call { Direct(..) }` is NOT
/// interference for `temp` when every position where `temp` appears in the argument
/// list has a verified `Borrow` convention — meaning the callee does not retain,
/// store, or consume that argument, so it cannot create an independent owner.
/// `Named` and `Indirect` calls remain interference (we cannot know their conventions
/// at this call site).
fn instr_is_interference(
    temp: Temp,
    instr: &Instruction,
    conv_map: &HashMap<FuncId, Vec<Convention>>,
    named_conv_map: &HashMap<String, Vec<Convention>>,
) -> bool {
    // an elided pair around the borrowed read of a mutable module slot / cell is only sound while nothing
    // can assign the variable (the read's own reference is what keeps the old value alive)
    if slot_read_clobbered(temp, instr) || view_call_clobbered(temp, instr) {
        return true;
    }
    // A store INTO the container a variable holds keeps the variable's own reference: nothing new owns the container
    // and nothing the store drops can be the last reference to it.
    if store_into_slot_read(temp, instr) {
        return false;
    }
    match instr {
        // CallIntrinsic: use the hand-audited intrinsic convention table. If temp
        // only appears at Borrow or Inout positions, this call doesn't create a new owner.
        // Inout is safe here: the callee mutates the value in-place but does not retain,
        // store, return, or otherwise extend its lifetime — no independent owner is created.
        Instruction::CallIntrinsic { intrinsic, args, .. } => {
            if let Some(ic) = intrinsic_conventions(intrinsic) {
                // For each position where temp appears, check the convention.
                // If ALL such positions are Borrow or Inout, no interference.
                let all_non_escaping = args.iter().enumerate().all(|(i, &a)| {
                    if a != temp {
                        return true; // irrelevant arg — not interference for THIS temp
                    }
                    matches!(
                        ic.params.get(i).copied().unwrap_or(Convention::Own),
                        Convention::Borrow | Convention::Inout
                    )
                });
                if all_non_escaping {
                    return false;
                }
            }
            true
        }
        // Direct call to a known function: use the inferred convention table.
        Instruction::Call { callee: CallTarget::Direct(fid), args, .. } => {
            if let Some(convs) = conv_map.get(fid) {
                // Borrow or Inout positions do not create an independent owner: the callee
                // only reads (Borrow) or mutates in-place (Inout) the value; it cannot retain,
                // store, return, or escape it. Either convention is safe to elide around.
                let all_non_escaping = args.iter().enumerate().all(|(i, &a)| {
                    if a != temp {
                        return true;
                    }
                    matches!(
                        convs.get(i).copied().unwrap_or(Convention::Own),
                        Convention::Borrow | Convention::Inout
                    )
                });
                if all_non_escaping {
                    return false;
                }
            }
            true
        }
        Instruction::Call { callee: CallTarget::Named(sym), .. } if crate::rc_insert::runtime_symbol_borrows_args(sym) => false,
        // Named call to an imported function: look up in the cross-module convention table.
        // When ALL argument positions where `temp` appears have Borrow/Inout convention, the
        // callee does not create an independent owner and is not interference. When the symbol
        // is absent from the map (convention unknown), fall through to the conservative `true`.
        Instruction::Call { callee: CallTarget::Named(sym), args, .. } => {
            if let Some(convs) = named_conv_map.get(sym.as_str()) {
                let all_non_escaping = args.iter().enumerate().all(|(i, &a)| {
                    if a != temp {
                        return true;
                    }
                    matches!(
                        convs.get(i).copied().unwrap_or(Convention::Own),
                        Convention::Borrow | Convention::Inout
                    )
                });
                if all_non_escaping {
                    return false;
                }
            }
            true
        }
        Instruction::Call { callee: CallTarget::Indirect(_), .. }
        | Instruction::MakeObject { .. }
        | Instruction::MakeArray { .. }
        | Instruction::MakeClosure { .. }
        // Escapes — these create an independent owner of a stored value.
        | Instruction::MakeCell { .. }
        | Instruction::CellSet { .. }
        | Instruction::IndexSet { .. }
        // A field write drops the slot's previous value: a retained borrowed read of that slot is the
        // only thing keeping the old value alive across the write (see the arm below, `rc_insert` only).
        | Instruction::GlobalValSet { .. } => true,
        Instruction::FieldSet { .. } if strict_views() => true,
        Instruction::Release { val, .. } if *val == temp => true,
        // A release of ANOTHER value can free the container `temp` was read out of (a borrowed field /
        // element view), leaving the retain as the only thing keeping `temp` alive. Hand placement
        // always released a parent after its children; the insertion pass (`rc_insert`) releases it at
        // its last use, so for a function the pass placed (`rc_inserted`) every release is interference.
        Instruction::Release { val, .. }
        | Instruction::ReleaseIfDistinct { val, .. }
        | Instruction::ReleaseRawIfDistinct { val, .. }
        | Instruction::FreeBoxShell { val }
        | Instruction::FreeBoxShellIfDistinct { val, .. }
            if strict_views() && STRICT_TAKEN.with(|t| t.borrow().contains(val)) =>
        {
            true
        }
        Instruction::FreeCell { .. } if strict_views() => true,
        // An intervening SECOND Retain of the same temp disqualifies eliding ACROSS it:
        // the one-to-one pairing of this Retain to a later Release would otherwise span a
        // sibling Retain whose own Release lies further on. Treating it as interference keeps
        // each Retain paired only with a Release in its own clean span and never elides over a
        // nested same-temp retain (fail toward not-eliding; ADR rc-elide-liveness).
        Instruction::Retain { val, .. } if *val == temp => true,
        _ => false,
    }
}

/// Returns true if `temp` is not redefined or released anywhere in `block`
/// (so it could still be live at the end of the block).
fn block_temp_survives(temp: Temp, block: &BasicBlock) -> bool {
    for instr in &block.instructions {
        match instr {
            Instruction::Release { val, .. } if *val == temp => return false,
            other => {
                let (_uses, defs) = crate::liveness::instr_use_def(other);
                if defs.contains(&temp) {
                    return false;
                }
            }
        }
    }
    true
}

/// The documented liveness safety net: a Retain/Release pair is only elided when
/// the temp is dead immediately AFTER the matched Release — i.e. the Release is a
/// true last-use (the final drop of that reference). If the temp is still live
/// past the Release, another owning reference is in play and dropping this pair
/// would either over-release that path or leave a live value with too few
/// references; we keep the pair.
///
/// Conservative on the block-exit case: if the Release is the block's last
/// instruction we treat the temp as live-after when EITHER `live_out` contains it
/// OR the terminator uses it directly (the latter is not folded into `live_out`).
fn release_is_last_use(
    liveness: &Liveness,
    block: &BasicBlock,
    release_idx: usize,
    temp: Temp,
) -> bool {
    let len = block.instructions.len();
    let live_after_instr = liveness.is_live_after(block.id, release_idx, len, temp);
    if live_after_instr {
        return false;
    }
    // If this is the final instruction, also reject if the terminator uses the temp.
    if release_idx + 1 >= len && terminator_uses_temp(&block.terminator, temp) {
        return false;
    }
    true
}

/// True if the terminator directly uses `temp` (return value / branch condition /
/// switch scrutinee / tail-call argument).
fn terminator_uses_temp(term: &Terminator, temp: Temp) -> bool {
    match term {
        Terminator::Return(Some(t)) => *t == temp,
        Terminator::CondJump { cond, .. } => *cond == temp,
        Terminator::Switch { val, .. } => *val == temp,
        Terminator::TailCall { args, .. } => args.contains(&temp),
        _ => false,
    }
}

/// Post-dominator information over a function's CFG.
///
/// A block `p` post-dominates block `b` if every path from `b` to a function
/// exit (a `Return`/`TailCall`/`Unreachable` block) passes through `p`. We use
/// this so that a cross-block Release is only paired+elided with a Retain when
/// the Release is reached on EVERY path leaving the Retain — otherwise the
/// Retain leaks on the paths that bypass the Release.
struct PostDom {
    index: HashMap<BlockId, usize>,
    /// Immediate post-dominator by block index; `NONE` for a block with no strict post-dominator.
    idom: Vec<usize>,
    /// Entry/exit stamps of a DFS over the post-dominator tree: `p` post-dominates `b` iff
    /// `p`'s interval encloses `b`'s.
    tin: Vec<u32>,
    tout: Vec<u32>,
    /// False for a block no exit is reachable from (an endless loop): every block is taken to
    /// post-dominate it, as the dataflow formulation's greatest fixpoint gives.
    reaches_exit: Vec<bool>,
    ids: Vec<BlockId>,
}

impl PostDom {
    const NONE: usize = usize::MAX;

    /// Cooper-Harvey-Kennedy over the reversed CFG, rooted at a virtual node that every exit
    /// block (no successors) feeds. Near-linear in blocks plus edges.
    fn compute(func: &LinFunction) -> Self {
        let n = func.blocks.len();
        let mut index: HashMap<BlockId, usize> = HashMap::with_capacity(n);
        for (i, b) in func.blocks.iter().enumerate() {
            index.entry(b.id).or_insert(i);
        }
        let root = n;
        let mut succs: Vec<Vec<usize>> = Vec::with_capacity(n);
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
        for (i, b) in func.blocks.iter().enumerate() {
            let mut s: Vec<usize> = terminator_successors(&b.terminator)
                .iter()
                .filter_map(|id| index.get(id).copied())
                .collect();
            if s.is_empty() {
                s.push(root);
            }
            for &t in &s {
                preds[t].push(i);
            }
            succs.push(s);
        }

        // Reverse-graph postorder from the virtual root (edges follow `preds`).
        let mut order: Vec<usize> = Vec::with_capacity(n + 1);
        let mut po = vec![Self::NONE; n + 1];
        let mut visited = vec![false; n + 1];
        let mut stack: Vec<(usize, usize)> = vec![(root, 0)];
        visited[root] = true;
        while let Some(&mut (node, ref mut next)) = stack.last_mut() {
            if *next < preds[node].len() {
                let m = preds[node][*next];
                *next += 1;
                if !visited[m] {
                    visited[m] = true;
                    stack.push((m, 0));
                }
            } else {
                po[node] = order.len();
                order.push(node);
                stack.pop();
            }
        }

        let mut idom = vec![Self::NONE; n + 1];
        idom[root] = root;
        let intersect = |idom: &[usize], mut a: usize, mut b: usize| {
            while a != b {
                while po[a] < po[b] {
                    a = idom[a];
                }
                while po[b] < po[a] {
                    b = idom[b];
                }
            }
            a
        };
        let mut changed = true;
        while changed {
            changed = false;
            for &b in order.iter().rev() {
                if b == root {
                    continue;
                }
                let mut new_idom = Self::NONE;
                for &s in &succs[b] {
                    if idom[s] == Self::NONE {
                        continue;
                    }
                    new_idom = if new_idom == Self::NONE { s } else { intersect(&idom, s, new_idom) };
                }
                if new_idom != idom[b] {
                    idom[b] = new_idom;
                    changed = true;
                }
            }
        }

        let mut children: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
        for b in 0..n {
            if visited[b] {
                children[idom[b]].push(b);
            }
        }
        let mut tin = vec![0u32; n + 1];
        let mut tout = vec![0u32; n + 1];
        let mut clock = 0u32;
        let mut stack: Vec<(usize, usize)> = vec![(root, 0)];
        tin[root] = clock;
        while let Some(&mut (node, ref mut next)) = stack.last_mut() {
            if *next < children[node].len() {
                let c = children[node][*next];
                *next += 1;
                clock += 1;
                tin[c] = clock;
                stack.push((c, 0));
            } else {
                clock += 1;
                tout[node] = clock;
                stack.pop();
            }
        }

        let idom_out = (0..n).map(|b| if visited[b] && idom[b] != root { idom[b] } else { Self::NONE }).collect();
        PostDom {
            index,
            idom: idom_out,
            tin: tin[..n].to_vec(),
            tout: tout[..n].to_vec(),
            reaches_exit: visited[..n].to_vec(),
            ids: func.blocks.iter().map(|b| b.id).collect(),
        }
    }

    /// True if `p` post-dominates `b` (every path from `b` to an exit goes
    /// through `p`). An unknown `b` returns false: we never elide on the basis of
    /// unreachable info.
    fn post_dominates(&self, p: BlockId, b: BlockId) -> bool {
        let Some(&bi) = self.index.get(&b) else { return false };
        if !self.reaches_exit[bi] {
            return true;
        }
        let Some(&pi) = self.index.get(&p) else { return false };
        self.reaches_exit[pi] && self.tin[pi] <= self.tin[bi] && self.tout[bi] <= self.tout[pi]
    }

    /// Returns the immediate post-dominator of `b`, or `None` for exit blocks.
    fn idom(&self, b: BlockId) -> Option<BlockId> {
        let bi = *self.index.get(&b)?;
        match self.idom[bi] {
            Self::NONE => None,
            p => Some(self.ids[p]),
        }
    }
}

/// Does any block on a path from `from` to `to` (every block reachable from `from` without passing through `to`,
/// off the post-dominator chain included, and `from` itself when a loop re-enters it) hold an instruction that may
/// assign the mutable module slot / cell `temp` borrows, or change its container? The post-dominator walk only
/// inspects the blocks every path crosses, so a loop body or a branch arm between a read and its release is invisible
/// to it, yet an assignment there frees the value the elided reference was keeping alive.
fn region_clobbers_borrowed_read(func: &LinFunction, from: BlockId, to: BlockId, temp: Temp) -> bool {
    let succs: HashMap<BlockId, Vec<BlockId>> =
        func.blocks.iter().map(|b| (b.id, terminator_successors(&b.terminator))).collect();
    let by_id: HashMap<BlockId, &BasicBlock> = func.blocks.iter().map(|b| (b.id, b)).collect();
    let mut seen: HashSet<BlockId> = HashSet::new();
    let mut stack: Vec<BlockId> = succs.get(&from).cloned().unwrap_or_default();
    while let Some(b) = stack.pop() {
        if b == to || !seen.insert(b) {
            continue;
        }
        if let Some(blk) = by_id.get(&b) {
            if blk.instructions.iter().any(|i| slot_read_clobbered(temp, i) || view_call_clobbered(temp, i)) {
                return true;
            }
        }
        if let Some(ss) = succs.get(&b) {
            stack.extend(ss.iter().copied());
        }
    }
    false
}

/// Whether `instr` may drop the reference a list or record is held by, which no use of a name of a value read out of
/// it shows. [`instr_is_interference`] says so of every release and store, but it is only asked of the blocks on the
/// post-dominator chain; this is asked of the arms and loop bodies that chain steps over. A store counts whichever
/// container it writes: it may drop the one the value was read from along with its holder. (A call which may do so is
/// one of [`VIEW_CALLS`].)
fn may_drop_a_holder(func: &LinFunction, instr: &Instruction) -> bool {
    let frees_none = |ty: &Type| crate::rc_insert::frees_no_container(ty);
    match instr {
        Instruction::CellSet { ty, .. } | Instruction::GlobalValSet { ty, .. } | Instruction::FreeCell { ty, .. } | Instruction::CopyInto { ty, .. } => !frees_none(ty),
        Instruction::IndexSet { obj_ty, .. } => match obj_ty {
            Type::Array(element) => !frees_none(element),
            Type::Map { value, .. } => !frees_none(value),
            _ => true,
        },
        Instruction::FieldSet { .. } => !crate::rc_insert::writes_scalar_field(instr),
        // (a push replaces nothing)
        Instruction::CallIntrinsic { intrinsic: Intrinsic::Push | Intrinsic::ArrayPush | Intrinsic::FlatArrayPush(_), .. } => false,
        Instruction::CallIntrinsic { intrinsic, args, .. } => intrinsic_conventions(intrinsic).is_none_or(|c| {
            args.iter().enumerate().any(|(k, a)| c.params.get(k).copied().or(c.vararg) == Some(Convention::Inout) && !func.temp_types.get(a).is_some_and(frees_none_within))
        }),
        Instruction::Release { val, .. } | Instruction::ReleaseIfDistinct { val, .. } | Instruction::ReleaseRawIfDistinct { val, .. } => {
            strict_views() && STRICT_TAKEN.with(|t| t.borrow().contains(val)) && !func.temp_types.get(val).is_some_and(frees_none)
        }
        _ => false,
    }
}

/// Whether a container of this type holds nothing but strings and scalars, so that writing it frees no container.
fn frees_none_within(ty: &Type) -> bool {
    matches!(ty, Type::Array(element) if crate::rc_insert::frees_no_container(element))
}

/// Extract successor BlockIds from a terminator.
/// True when `release_block` is reachable from the function entry along a path that does NOT pass
/// through `retain_block` (and the two blocks differ). Eliding a cross-block Retain/Release pair is
/// only balanced on every path when the Retain's block DOMINATES the Release's block; otherwise the
/// Release's decrement is also needed by the bypassing path, which has no Retain to cancel it.
fn release_reachable_bypassing(func: &LinFunction, retain_block: BlockId, release_block: BlockId) -> bool {
    if retain_block == release_block {
        return false;
    }
    let Some(entry) = func.blocks.first().map(|b| b.id) else { return false };
    if entry == retain_block {
        return false;
    }
    let succs: HashMap<BlockId, Vec<BlockId>> =
        func.blocks.iter().map(|b| (b.id, terminator_successors(&b.terminator))).collect();
    let mut seen: HashSet<BlockId> = HashSet::new();
    let mut stack = vec![entry];
    while let Some(b) = stack.pop() {
        if b == retain_block || !seen.insert(b) {
            continue;
        }
        if b == release_block {
            return true;
        }
        if let Some(ss) = succs.get(&b) {
            stack.extend(ss.iter().copied());
        }
    }
    false
}

/// Who copies, uses and redefines each value of a function, gathered once for [`Flow::taken_between`].
struct Flow {
    succs: HashMap<BlockId, Vec<BlockId>>,
    copies: HashMap<Temp, Vec<Temp>>,
    /// `(block, instruction)` of every instruction naming the value but a `Phi` and a copy.
    sites: HashMap<Temp, Vec<(usize, usize)>>,
    /// `(block of the Phi, predecessor)` of every edge carrying the value.
    edges: HashMap<Temp, Vec<(BlockId, BlockId)>>,
    /// Blocks whose terminator returns the value or hands it to a tail call.
    leaves: HashMap<Temp, Vec<BlockId>>,
    /// [`Flow::between`] of the `(Retain, Release)` block pairs asked about so far.
    regions: RefCell<HashMap<(BlockId, BlockId), Rc<Region>>>,
}

struct Region {
    blocks: HashSet<BlockId>,
    /// The Retain's block can be reached again without passing the Release's.
    repeats: bool,
}

impl Flow {
    fn of(func: &LinFunction) -> Flow {
        let mut flow = Flow {
            succs: func.blocks.iter().map(|b| (b.id, terminator_successors(&b.terminator))).collect(),
            copies: HashMap::new(),
            sites: HashMap::new(),
            edges: HashMap::new(),
            leaves: HashMap::new(),
            regions: RefCell::default(),
        };
        for (at, block) in func.blocks.iter().enumerate() {
            for (k, instr) in block.instructions.iter().enumerate() {
                match instr {
                    Instruction::Phi { incomings, .. } => {
                        for (t, from) in incomings {
                            flow.edges.entry(*t).or_default().push((block.id, *from));
                        }
                    }
                    Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => {
                        flow.copies.entry(*dst).or_default().push(*src);
                        flow.copies.entry(*src).or_default().push(*dst);
                    }
                    _ => {
                        if let Instruction::Coerce { dst, src, .. } = instr {
                            flow.copies.entry(*dst).or_default().push(*src);
                            flow.copies.entry(*src).or_default().push(*dst);
                        }
                        let (uses, defs) = crate::liveness::instr_use_def(instr);
                        for t in uses.into_iter().chain(defs) {
                            flow.sites.entry(t).or_default().push((at, k));
                        }
                    }
                }
            }
            match &block.terminator {
                Terminator::Return(Some(t)) => flow.leaves.entry(*t).or_default().push(block.id),
                Terminator::TailCall { args, .. } => {
                    for t in args {
                        flow.leaves.entry(*t).or_default().push(block.id);
                    }
                }
                _ => {}
            }
        }
        flow
    }

    /// The blocks on a path from the Retain's block to the Release's, neither end included.
    fn between(&self, retain_block: BlockId, release_block: BlockId) -> Rc<Region> {
        let region = || {
            let mut region = Region { blocks: HashSet::new(), repeats: false };
            let mut stack = vec![retain_block];
            while let Some(b) = stack.pop() {
                for &next in self.succs.get(&b).into_iter().flatten() {
                    if next == retain_block {
                        region.repeats = true;
                    } else if next != release_block && region.blocks.insert(next) {
                        stack.push(next);
                    }
                }
            }
            Rc::new(region)
        };
        self.regions.borrow_mut().entry((retain_block, release_block)).or_insert_with(region).clone()
    }

    /// A Retain/Release pair may be cancelled only if nothing on any path from the Retain to the
    /// Release consumes, releases or overwrites the value, under any of its names. The search for the
    /// Release follows the post-dominator chain, so this looks at what that steps over (loop bodies,
    /// branch and match arms) as well as both end blocks, and at the values `Phi` edges, returns and
    /// tail calls take with them. `retain` and `release` are `(block index, instruction index)`.
    fn taken_between(
        &self,
        func: &LinFunction,
        retain: (usize, usize),
        release: (usize, usize),
        temp: Temp,
        conv_map: &HashMap<FuncId, Vec<Convention>>,
        named_conv_map: &HashMap<String, Vec<Convention>>,
    ) -> bool {
        let (retain_block, release_block) = (func.blocks[retain.0].id, func.blocks[release.0].id);
        // The value under its other names: one reference, whichever name takes it.
        let mut names = vec![temp];
        let mut seen = HashSet::from([temp]);
        let mut at = 0;
        while at < names.len() {
            for &other in self.copies.get(&names[at]).into_iter().flatten() {
                if seen.insert(other) {
                    names.push(other);
                }
            }
            at += 1;
        }
        // Where a name could be taken at all; most values are taken nowhere else.
        let left: Vec<BlockId> = names.iter().flat_map(|t| self.leaves.get(t).into_iter().flatten().copied()).collect();
        let mut takes: Vec<(usize, usize)> = Vec::new();
        for t in &names {
            for &(b, k) in self.sites.get(t).into_iter().flatten() {
                if (b == retain.0 && k == retain.1) || (b == release.0 && k == release.1) {
                    continue;
                }
                let instr = &func.blocks[b].instructions[k];
                let (uses, defs) = crate::liveness::instr_use_def(instr);
                let adds = matches!(instr, Instruction::Retain { .. }) && *t != temp;
                if defs.contains(&temp)
                    || (!adds && uses.contains(t) && instr_is_interference(*t, instr, conv_map, named_conv_map))
                {
                    takes.push((b, k));
                }
            }
        }
        let edges: Vec<(BlockId, BlockId)> = names.iter().flat_map(|t| self.edges.get(t).into_iter().flatten().copied()).collect();
        if left.is_empty() && takes.is_empty() && edges.is_empty() {
            return false;
        }
        let region = self.between(retain_block, release_block);
        // Round a loop to the Retain again with no Release on the way.
        region.repeats
            || left.iter().any(|b| region.blocks.contains(b))
            || takes.iter().any(|&(b, k)| {
                region.blocks.contains(&func.blocks[b].id)
                    || (b == retain.0 && k > retain.1)
                    || (b == release.0 && k < release.1)
            })
            || edges.iter().any(|(to, from)| {
                (*to == release_block || region.blocks.contains(to))
                    && (*from == retain_block || region.blocks.contains(from))
            })
    }
}

fn terminator_successors(term: &Terminator) -> Vec<BlockId> {
    match term {
        Terminator::Jump(b) => vec![*b],
        Terminator::CondJump { then_block, else_block, .. } => vec![*then_block, *else_block],
        Terminator::Switch { cases, default, .. } => {
            let mut v: Vec<BlockId> = cases.iter().map(|(_, b)| *b).collect();
            v.push(*default);
            v
        }
        Terminator::Return(_) | Terminator::TailCall { .. } | Terminator::Unreachable => vec![],
    }
}

/// Check that instructions in the range `(start_exclusive, end_exclusive)` of
/// `instrs` contain no interference for `temp`.
///
/// Special case: when `start_exclusive == usize::MAX`, the check starts from
/// instruction 0 (used for a block prefix starting at the beginning).
fn path_has_no_interference(
    temp: Temp,
    start_exclusive: usize,
    end_exclusive: usize,
    instrs: &[Instruction],
    conv_map: &HashMap<FuncId, Vec<Convention>>,
    named_conv_map: &HashMap<String, Vec<Convention>>,
) -> bool {
    let start = if start_exclusive == usize::MAX { 0 } else { start_exclusive + 1 };
    let end = end_exclusive.min(instrs.len());
    for i in start..end {
        if instr_is_interference(temp, &instrs[i], conv_map, named_conv_map) {
            return false;
        }
    }
    true
}

// ===========================================================================
// CloneBox-read elision
// ===========================================================================
//
// Eliminates `CloneBox { dst, src }` / `Release { val: dst }` pairs where
// `dst` is ONLY consumed by Borrow-convention instructions (comparisons,
// unbox-to-scalar, equality tests — all tagged_eq/unbox callers) and `src`
// (the borrowed interior pointer that `lin_map_get` / `lin_object_get`
// returns) remains valid throughout the span.
//
// The transformation:
//   before:  CloneBox { dst, src }  ...uses of dst at Borrow positions...  Release { dst }
//   after:   ...uses with dst replaced by src...
//
// Soundness requirements (all checked before eliding):
//   1. All uses of `dst` in every block where `dst` is live are at verified
//      Borrow-convention positions — the existing interference predicate
//      rejects Own-convention uses, escapes, stores, and non-Borrow calls.
//   2. `src` is not released or redefined in any block where `dst` is live —
//      the borrowed pointer stays valid for all reads.
//   3. The Release block post-dominates the CloneBox block — the Release is
//      reached on every execution path through the CloneBox.
//
// Why this is sound for `lin_map_get` / `lin_object_get` results:
//   Both return a pointer into the map/object's key-value backing store. That
//   pointer remains valid as long as the container is not mutated or freed.
//   The interference check rejects any `IndexSet`, `FieldSet`, `CellSet`,
//   `GlobalValSet`, or any non-Borrow call — exactly the set that could
//   mutate the backing store or drop the container.
//
// Cross-block support:
//   The CloneBox is typically in one block and the Release in a downstream
//   merge block (post-dominator). Uses of `dst` appear in intermediate
//   if-then/else blocks. The pass collects all live blocks for `dst`, checks
//   ALL of them, and applies the substitution in every live block.

/// A CloneBox/Release pair that is safe to elide (cross-block).
struct CloneBoxElision {
    /// The block containing the CloneBox.
    clone_block_idx: usize,
    clone_instr_idx: usize,
    /// The block containing the Release.
    release_block_idx: usize,
    release_instr_idx: usize,
    dst: Temp,
    src: Temp,
    /// All (block_idx, instr_idx) pairs where `dst` must be substituted by `src`.
    /// Does NOT include the CloneBox or Release themselves (those are removed).
    substitutions: Vec<(usize, usize)>,
}

/// Which functions of a module may assign a mutable module slot (`GlobalValSet`) or a captured `var` cell
/// (`CellSet`), directly or by calling something that does. It decides whether an elided `CloneBox` of a
/// borrowed read of such a variable can still be read after a call. A callee that cannot reach a writer
/// (no direct or transitive call to a function that assigns the variable, and no closure that assigns it
/// can be run) leaves the read valid; any other callee may free the old value.
///
/// Reachability follows direct calls (a `Named` call resolved to a function of this module too). When a function
/// that may write the variable has callers this module does not show (`LinModule::callers_unseen`: a function
/// value of it exists, or another module can call it), any indirect call may run it, and so may a call of another
/// module's function, which may have been given the value earlier. A slot this module never assigns may be an import's `export var`,
/// which any imported function can assign: every call is a write for it.
#[derive(Default)]
pub(crate) struct Writes {
    by_name: HashMap<String, FuncId>,
    /// per variable (slot, or [`Writes::CELL`]): the functions that may assign it, closed over callers
    may_write: HashMap<usize, HashSet<FuncId>>,
    /// per variable: a function that assigns it has callers this module does not show, so an opaque call may run it
    outside_writer: HashMap<usize, bool>,
    /// the functions that may mutate or free heap memory a borrowed view could point into (a field or element store,
    /// a module-slot or cell write, a mutating or unaudited intrinsic, an opaque or unresolved call), closed over callers
    heap_mutators: HashSet<FuncId>,
    /// the mutators that do nothing to the heap but store into the containers of some of their parameters, and
    /// which parameters those are
    stores_into: HashMap<FuncId, BTreeSet<usize>>,
    /// the functions which may replace what a list or record holds ([`crate::rc_exact::may_replace`]), or call code
    /// this module does not show, closed over callers
    holder_droppers: HashSet<FuncId>,
    /// the mutators whose only effect on the heap is to freeze values which can hold no list of records
    /// ([`crate::rc_exact::may_hold_record_list`]): freezing such a list repacks it and frees its records
    only_freeze: HashSet<FuncId>,
    /// the functions of the module the analysis ran over
    known: HashSet<FuncId>,
    /// symbols of OTHER modules (imports) the whole-program analysis found unable to mutate the heap; empty unless the
    /// program is a closed world
    imported_pure: HashSet<String>,
    /// the program's immutable layouts (`LinModule::immutable`)
    immutable: Option<std::sync::Arc<crate::immut::Facts>>,
}

impl Writes {
    /// Whether an element borrowed from a list stays in it, whatever other threads do (`immut::Facts::elements_kept`).
    pub(crate) fn elements_kept(&self) -> bool {
        self.immutable.as_ref().is_some_and(|f| f.elements_kept)
    }

    /// Whether a value of static type `ty` is a record or sum node no instruction of the program writes a field of.
    pub(crate) fn immutable_value(&self, ty: &Type) -> bool {
        self.immutable.as_ref().is_some_and(|f| f.immutable_value(ty))
    }

    pub(crate) const CELL: usize = usize::MAX;

    /// The facts for `module` alone, or with the whole-program facts `rc_insert::run` recorded on it (`heap_facts`).
    pub(crate) fn build(module: &LinModule) -> Writes {
        match &module.heap_facts {
            Some(f) => Self::build_with(module, f, true),
            None => Self::build_with(module, &HashMap::new(), false),
        }
    }

    /// `imported` holds the whole-program facts of `box_shell::whole_program_alias_facts`: the `HEAP_FACT_PREFIX` keys say
    /// which functions of other modules provably mutate nothing (`false`). A symbol absent from the facts, such as a runtime
    /// symbol, is never trusted by name. Only used when `closed_world`.
    pub(crate) fn build_with(module: &LinModule, imported: &HashMap<String, bool>, closed_world: bool) -> Writes {
        let imported_pure: HashSet<String> = if closed_world {
            imported.iter().filter_map(|(k, v)| (!*v).then(|| k.strip_prefix(crate::box_shell::HEAP_FACT_PREFIX)).flatten().map(|n| n.to_string())).collect()
        } else {
            HashSet::new()
        };
        // A name two functions share names no single callee: leave it out, so a `Named` call to it is unresolved (and so
        // conservative everywhere below) instead of silently meaning whichever function was collected last.
        let mut name_count: HashMap<&str, usize> = HashMap::new();
        for f in &module.functions {
            if let Some(n) = &f.name {
                *name_count.entry(n.as_str()).or_default() += 1;
            }
        }
        let by_name: HashMap<String, FuncId> = module.functions.iter().filter_map(|f| f.name.clone().filter(|n| name_count[n.as_str()] == 1).map(|n| (n, f.id))).collect();
        let resolve = |c: &CallTarget| match c {
            CallTarget::Direct(id) => Some(*id),
            CallTarget::Named(n) => by_name.get(n).copied(),
            CallTarget::Indirect(_) => None,
        };
        let mut direct: HashMap<usize, HashSet<FuncId>> = HashMap::new();
        let mut callers: HashMap<FuncId, Vec<FuncId>> = HashMap::new();
        let mut opaque: HashSet<FuncId> = HashSet::new();
        let callers_unseen = module.callers_unseen();
        // another module can call a function of this one, but only a function value reaches a cell of an earlier call
        let function_values = module.function_values();
        let mut heap_seed: HashSet<FuncId> = HashSet::new();
        let mut drop_seed: HashSet<FuncId> = HashSet::new();
        let mut unfrozen_seed: HashSet<FuncId> = HashSet::new();
        for f in &module.functions {
            for i in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
                let unknown = matches!(i, Instruction::Call { callee, .. } if resolve(callee).is_none() && !matches!(callee, CallTarget::Named(n) if imported_pure.contains(n.as_str())) && !crate::rc_insert::leaf_runtime_call(&f.temp_types, i));
                if unknown || crate::rc_exact::may_replace(f, i) {
                    drop_seed.insert(f.id);
                }
                match i {
                    Instruction::FieldSet { .. } | Instruction::IndexSet { .. } | Instruction::GlobalValSet { .. } | Instruction::CellSet { .. } => {
                        heap_seed.insert(f.id);
                    }
                    Instruction::CallIntrinsic { .. } if crate::rc_insert::clobbers(&f.temp_types, i) => {
                        heap_seed.insert(f.id);
                    }
                    // (a closure handed to a resolved callee can only run through an opaque call or an intrinsic inside it, which seed it)
                    Instruction::Call { callee, .. } if resolve(callee).is_none() && !matches!(callee, CallTarget::Named(n) if imported_pure.contains(n.as_str())) && !crate::rc_insert::leaf_runtime_call(&f.temp_types, i) => {
                        heap_seed.insert(f.id);
                    }
                    _ => {}
                }
                let harmless_freeze = matches!(i, Instruction::CallIntrinsic { intrinsic: Intrinsic::Freeze, args, .. }
                    if !args.iter().any(|a| f.temp_types.get(a).is_none_or(crate::rc_exact::may_hold_record_list)));
                if !harmless_freeze {
                    let writes = matches!(i, Instruction::FieldSet { .. } | Instruction::IndexSet { .. } | Instruction::GlobalValSet { .. } | Instruction::CellSet { .. });
                    let clobbers = matches!(i, Instruction::CallIntrinsic { .. }) && crate::rc_insert::clobbers(&f.temp_types, i);
                    let unknown = matches!(i, Instruction::Call { callee, .. } if resolve(callee).is_none() && !matches!(callee, CallTarget::Named(n) if imported_pure.contains(n.as_str())) && !crate::rc_insert::leaf_runtime_call(&f.temp_types, i));
                    if writes || clobbers || unknown {
                        unfrozen_seed.insert(f.id);
                    }
                }
                match i {
                    Instruction::GlobalValSet { slot, .. } => {
                        let writers = direct.entry(*slot).or_default();
                        // the definition a once-guarded initialiser binds is stored before any read of the slot, never
                        // under one; any other store it makes is a reassignment
                        if !module.initialises.get(&f.id).is_some_and(|bound| bound.contains(slot)) {
                            writers.insert(f.id);
                        }
                    }
                    Instruction::CellSet { .. } => {
                        direct.entry(Self::CELL).or_default().insert(f.id);
                    }
                    Instruction::Call { callee, args, .. } => {
                        let code_arg = args.iter().any(|a| f.temp_types.get(a).is_some_and(crate::rc_insert::can_hold_code));
                        match resolve(callee) {
                            Some(g) => callers.entry(g).or_default().push(f.id),
                            // another module's function may run a function value it was given earlier
                            None if code_arg || !matches!(callee, CallTarget::Named(n) if n.starts_with("lin_") || imported_pure.contains(n.as_str())) => {
                                opaque.insert(f.id);
                            }
                            None => {}
                        }
                    }
                    Instruction::CallIntrinsic { args, .. } if args.iter().any(|a| f.temp_types.get(a).is_some_and(crate::rc_insert::can_hold_code)) => {
                        opaque.insert(f.id);
                    }
                    _ => {}
                }
            }
        }
        let close = |seed: HashSet<FuncId>| {
            let mut set = seed;
            let mut work: Vec<FuncId> = set.iter().copied().collect();
            while let Some(g) = work.pop() {
                for c in callers.get(&g).into_iter().flatten() {
                    if set.insert(*c) {
                        work.push(*c);
                    }
                }
            }
            set
        };
        let holder_droppers = close(drop_seed);
        let unfrozen = close(unfrozen_seed);
        let heap_mutators = close(heap_seed);
        let only_freeze = heap_mutators.difference(&unfrozen).copied().collect();
        let stores_into = Self::param_stores(module, &resolve, &heap_mutators, &imported_pure);
        let mut may_write = HashMap::new();
        let mut outside_writer = HashMap::new();
        for (key, seed) in direct {
            let set = close(seed);
            let outside = if key == Self::CELL { &function_values } else { &callers_unseen };
            let flag = set.iter().any(|g| outside.contains(g));
            // a writer may be run from outside: so may any function that makes an opaque call
            let set = if flag { close(set.union(&opaque).copied().collect()) } else { set };
            may_write.insert(key, set);
            outside_writer.insert(key, flag);
        }
        Writes { by_name, may_write, outside_writer, heap_mutators, stores_into, holder_droppers, only_freeze, known: module.functions.iter().map(|f| f.id).collect(), imported_pure, immutable: module.immutable.clone() }
    }

    /// The functions among `mutators` whose every effect on the heap is a store into a parameter's container
    /// ([`crate::rc_insert::written_container`]), directly or through a call of another such function.
    fn param_stores(module: &LinModule, resolve: &dyn Fn(&CallTarget) -> Option<FuncId>, mutators: &HashSet<FuncId>, imported_pure: &HashSet<String>) -> HashMap<FuncId, BTreeSet<usize>> {
        let mut found: HashMap<FuncId, BTreeSet<usize>> = HashMap::new();
        loop {
            let before = found.len();
            for f in module.functions.iter().filter(|f| mutators.contains(&f.id)) {
                if found.contains_key(&f.id) {
                    continue;
                }
                let instrs = || f.blocks.iter().flat_map(|b| b.instructions.iter());
                let mut params: HashMap<Temp, usize> = f.params.iter().enumerate().map(|(i, (t, _))| (*t, i)).collect();
                for i in instrs() {
                    if let Instruction::Copy { dst, src, .. } | Instruction::Bind { dst, src, .. } = i {
                        if let Some(p) = params.get(src).copied() {
                            params.insert(*dst, p);
                        }
                    }
                }
                let mut stored = BTreeSet::new();
                // a tail call may pass the parameters round, and store into others on its next turn
                let tail_calls = f.blocks.iter().any(|b| matches!(b.terminator, Terminator::TailCall { .. }));
                let only_stores = !tail_calls && instrs().all(|i| match i {
                    Instruction::GlobalValSet { .. } | Instruction::CellSet { .. } => false,
                    Instruction::Call { callee, args, .. } => match resolve(callee) {
                        Some(g) if !mutators.contains(&g) => true,
                        Some(g) => found.get(&g).is_some_and(|ps| {
                            ps.iter().all(|p| args.get(*p).and_then(|a| params.get(a)).map(|own| stored.insert(*own)).is_some())
                        }),
                        None => matches!(callee, CallTarget::Named(n) if imported_pure.contains(n.as_str())) || crate::rc_insert::leaf_runtime_call(&f.temp_types, i),
                    },
                    _ => match crate::rc_insert::written_container(i) {
                        Some(t) => params.get(&t).map(|p| stored.insert(*p)).is_some(),
                        None => !matches!(i, Instruction::CallIntrinsic { .. }) || !crate::rc_insert::clobbers(&f.temp_types, i),
                    },
                });
                if only_stores {
                    found.insert(f.id, stored);
                }
            }
            if found.len() == before {
                return found;
            }
        }
    }

    /// The containers `instr` stores into, when storing is all it does to the heap: a store instruction, or a
    /// call of a function that only stores into its arguments.
    pub(crate) fn stored_containers(&self, instr: &Instruction) -> Vec<Temp> {
        if let Some(t) = crate::rc_insert::written_container(instr) {
            return vec![t];
        }
        let Instruction::Call { callee, args, .. } = instr else { return Vec::new() };
        let target = match callee {
            CallTarget::Direct(id) => Some(*id),
            CallTarget::Named(n) => self.by_name.get(n).copied(),
            CallTarget::Indirect(_) => None,
        };
        target.and_then(|g| self.stores_into.get(&g)).map_or_else(Vec::new, |ps| ps.iter().filter_map(|p| args.get(*p).copied()).collect())
    }

    /// Can this call neither mutate nor free memory a borrowed view into a container points at? A call of a function of
    /// this module that (transitively) stores no field, element, slot or cell, runs no unaudited intrinsic and makes no
    /// opaque call; a call of another module's function (or a runtime symbol) the whole-program facts proved the same of
    /// (`imported_pure`, closed world only); or a call of an audited read-only runtime symbol on scalar / string arguments
    /// (`rc_insert::leaf_runtime_call`).
    pub(crate) fn call_leaves_heap(&self, types: &HashMap<Temp, Type>, instr: &Instruction) -> bool {
        if crate::rc_insert::leaf_runtime_call(types, instr) {
            return true;
        }
        match instr {
            Instruction::Call { callee, .. } => {
                let target = match callee {
                    CallTarget::Direct(id) => Some(*id),
                    CallTarget::Named(n) => {
                        if !self.by_name.contains_key(n) && self.imported_pure.contains(n.as_str()) {
                            return true;
                        }
                        self.by_name.get(n).copied()
                    }
                    CallTarget::Indirect(_) => None,
                };
                target.is_some_and(|g| self.known.contains(&g) && !self.heap_mutators.contains(&g))
            }
            _ => false,
        }
    }

    /// Is this a call of a function which changes the heap only by freezing values with no list of records?
    pub(crate) fn call_only_freezes(&self, instr: &Instruction) -> bool {
        let Instruction::Call { callee, .. } = instr else { return false };
        let target = match callee {
            CallTarget::Direct(id) => Some(*id),
            CallTarget::Named(n) => self.by_name.get(n).copied(),
            CallTarget::Indirect(_) => None,
        };
        target.is_some_and(|g| self.only_freeze.contains(&g))
    }

    /// May `instr` drop the reference a list or record is held by, whichever container that is?
    pub(crate) fn may_replace(&self, func: &LinFunction, instr: &Instruction) -> bool {
        match instr {
            Instruction::Call { callee, .. } => {
                let target = match callee {
                    CallTarget::Direct(id) => Some(*id),
                    CallTarget::Named(n) => self.by_name.get(n).copied(),
                    CallTarget::Indirect(_) => None,
                };
                !self.call_leaves_heap(&func.temp_types, instr) && !target.is_some_and(|g| self.known.contains(&g) && !self.holder_droppers.contains(&g))
            }
            _ => crate::rc_exact::may_replace(func, instr),
        }
    }

    /// May `instr` assign variable `key`, or run code that does? `types` are the temp types of its function.
    pub(crate) fn may_write(&self, types: &HashMap<Temp, Type>, instr: &Instruction, key: usize) -> bool {
        let local = self.may_write.contains_key(&key);
        let flag = self.outside_writer.get(&key).copied().unwrap_or(false);
        let code_arg = |args: &[Temp]| args.iter().any(|a| types.get(a).is_some_and(crate::rc_insert::can_hold_code));
        match instr {
            Instruction::GlobalValSet { slot, .. } => *slot == key,
            Instruction::CellSet { .. } => key == Self::CELL,
            Instruction::Call { .. } if crate::rc_insert::leaf_runtime_call(types, instr) => false,
            // a variable nothing in this module assigns may belong to an import: any call that is not
            // provably pure can write it
            Instruction::Call { .. } | Instruction::CallIntrinsic { .. } if !local => match instr {
                Instruction::CallIntrinsic { .. } => crate::rc_insert::clobbers(types, instr),
                _ => true,
            },
            Instruction::Call { callee, args, .. } => {
                let target = match callee {
                    CallTarget::Direct(id) => Some(*id),
                    CallTarget::Named(n) => self.by_name.get(n).copied(),
                    CallTarget::Indirect(_) => return flag,
                };
                match target {
                    Some(g) => self.may_write[&key].contains(&g),
                    // An imported function (or a runtime symbol). Once a closure that assigns the variable
                    // exists, an import may have stored it (`lib.on(f)` ... `lib.fire()`) and run it from a
                    // call with no code argument at all; only the runtime's own `lin_*` symbols are known
                    // not to call stored closures without being handed one.
                    None => flag && (code_arg(args) || !matches!(callee, CallTarget::Named(n) if n.starts_with("lin_"))),
                }
            }
            Instruction::CallIntrinsic { args, .. } => flag && code_arg(args),
            _ => false,
        }
    }
}

thread_local! {
    /// The function being elided: temps (every alias of the read) that hold the borrowed value of a mutable
    /// module slot or a captured cell, mapped to that variable, with the module's [`Writes`] and the temp types.
    static SLOT_CTX: std::cell::RefCell<Option<SlotCtx>> = const { std::cell::RefCell::new(None) };
    /// The module's [`Writes`], for the call effects a borrowed read's container must survive.
    static VIEW_WRITES: std::cell::RefCell<Option<std::rc::Rc<Writes>>> = const { std::cell::RefCell::new(None) };
    /// The function being elided: each retained borrowed read (a field / element view), mapped to the `dst` of every
    /// call or intrinsic that may change its container (`rc_insert::may_change_container`).
    static VIEW_CALLS: std::cell::RefCell<HashMap<Temp, HashSet<Temp>>> = std::cell::RefCell::new(HashMap::new());
}

/// The temp that names `instr` among the instructions that may change a container: a call by its result, a store by
/// the object it writes (two stores into one object share a key, which only makes the answer more cautious).
fn clobber_key(instr: &Instruction) -> Option<Temp> {
    match instr {
        Instruction::Call { dst, .. } | Instruction::CallIntrinsic { dst, .. } => Some(*dst),
        Instruction::IndexSet { object, .. } | Instruction::FieldSet { object, .. } => Some(*object),
        _ => None,
    }
}

/// Record, for `func`, which calls may change the container of a retained borrowed read ([`VIEW_CALLS`]): across such
/// a call the read's own reference is what keeps the value alive (#519), so the Retain/Release pair stays.
fn set_view_calls(func: &LinFunction, writes: &Writes) {
    let retained: HashSet<Temp> = func.blocks.iter().flat_map(|b| b.instructions.iter()).filter_map(|i| match i {
        Instruction::Retain { val, .. } => Some(*val),
        _ => None,
    }).collect();
    let mut views: Vec<(Temp, Temp)> = Vec::new();
    for i in func.blocks.iter().flat_map(|b| b.instructions.iter()) {
        let v = match i {
            Instruction::FieldGet { dst, object, .. } => Some((*dst, *object)),
            Instruction::SealedArrayFieldGet { dst, array, .. } | Instruction::BoxedArrayFieldGet { dst, array, .. } => Some((*dst, *array)),
            Instruction::Index { dst, object, obj_ty, key_ty, result_ty, .. } if !crate::rc_exact::index_instr_fresh(func, *object, obj_ty, key_ty, result_ty) => Some((*dst, *object)),
            _ => None,
        };
        if let Some((d, c)) = v {
            if retained.contains(&d) {
                views.push((d, c));
            }
        }
    }
    let mut out: HashMap<Temp, HashSet<Temp>> = HashMap::new();
    if !views.is_empty() {
        let calls: Vec<&Instruction> = func.blocks.iter().flat_map(|b| b.instructions.iter()).filter(|i| matches!(i, Instruction::Call { .. } | Instruction::CallIntrinsic { .. } | Instruction::IndexSet { .. } | Instruction::FieldSet { .. })).collect();
        let facts = Facts::new(func);
        for (v, c) in views {
            if crate::rc_insert::immutable_pinned(&facts, writes, c) {
                continue;
            }
            let hit: HashSet<Temp> = calls.iter().filter(|i| crate::rc_insert::may_change_container(&facts, writes, c, i)).filter_map(|i| clobber_key(i)).collect();
            if !hit.is_empty() {
                out.insert(v, hit);
            }
        }
    }
    VIEW_CALLS.with(|c| *c.borrow_mut() = out);
}

/// The retained borrowed reads of [`VIEW_CALLS`] that are live at (or used by) a call that may change their container.
fn views_live_across_a_clobber(func: &LinFunction, live: &OnceCell<Liveness>) -> HashSet<Temp> {
    VIEW_CALLS.with(|c| {
        let c = c.borrow();
        let mut out = HashSet::new();
        if c.is_empty() {
            return out;
        }
        let liveness = live.get_or_init(|| Liveness::compute(func));
        for b in &func.blocks {
            for (k, i) in b.instructions.iter().enumerate() {
                for (v, calls) in c.iter() {
                    if !out.contains(v) && view_call_hits(calls, i) && liveness.is_live_before(b.id, k, *v) {
                        out.insert(*v);
                    }
                }
            }
        }
        out
    })
}

fn view_call_hits(calls: &HashSet<Temp>, instr: &Instruction) -> bool {
    clobber_key(instr).is_some_and(|k| calls.contains(&k))
}

/// Does `instr` (a call) possibly change the container `temp` is a retained borrowed read of?
fn view_call_clobbered(temp: Temp, instr: &Instruction) -> bool {
    let Some(dst) = clobber_key(instr) else { return false };
    VIEW_CALLS.with(|c| c.borrow().get(&temp).is_some_and(|s| s.contains(&dst)))
}

struct SlotCtx {
    writes: std::rc::Rc<Writes>,
    keys: HashMap<Temp, usize>,
    types: HashMap<Temp, Type>,
}

/// Record, for `func`, which temps are (aliases of) a read of a mutable module slot or a cell.
fn set_slot_ctx(func: &LinFunction, writes: &std::rc::Rc<Writes>) {
    VIEW_WRITES.with(|c| *c.borrow_mut() = Some(writes.clone()));
    set_view_calls(func, writes);
    let roots = alias_roots(func);
    let root = |t: Temp| roots.get(&t).copied().unwrap_or(t);
    let mut by_root: HashMap<Temp, usize> = HashMap::new();
    for i in func.blocks.iter().flat_map(|b| b.instructions.iter()) {
        match i {
            Instruction::GlobalValGet { dst, slot, immutable, .. } if !*immutable => {
                by_root.insert(root(*dst), *slot);
            }
            Instruction::CellGet { dst, .. } => {
                by_root.insert(root(*dst), Writes::CELL);
            }
            _ => {}
        }
    }
    let keys: HashMap<Temp, usize> = if by_root.is_empty() {
        HashMap::new()
    } else {
        func.temp_types.keys().filter_map(|t| by_root.get(&root(*t)).map(|k| (*t, *k))).collect()
    };
    SLOT_CTX.with(|c| *c.borrow_mut() = if keys.is_empty() { None } else { Some(SlotCtx { writes: writes.clone(), keys, types: func.temp_types.clone() }) });
}

/// Does `instr` possibly assign the mutable variable `temp` is (an alias of) a read of?
fn slot_read_clobbered(temp: Temp, instr: &Instruction) -> bool {
    SLOT_CTX.with(|c| {
        c.borrow().as_ref().is_some_and(|ctx| ctx.keys.get(&temp).is_some_and(|k| ctx.writes.may_write(&ctx.types, instr, *k)))
    })
}

/// Is `instr` a field or element store whose container is `temp`, a read of a mutable variable, storing neither
/// `temp` itself nor under it?
fn store_into_slot_read(temp: Temp, instr: &Instruction) -> bool {
    let into = match instr {
        Instruction::IndexSet { object, key, value, .. } => *object == temp && *key != temp && *value != temp,
        Instruction::FieldSet { object, value, .. } => *object == temp && *value != temp,
        _ => false,
    };
    into && SLOT_CTX.with(|c| c.borrow().as_ref().is_some_and(|ctx| ctx.keys.contains_key(&temp)))
}

/// Blocks (by index) from which a REAL read of `dst` is still reachable after the block: a use other than the
/// clone's own `Release`, which is removed when the clone is elided and so reads nothing. An instruction that
/// invalidates the borrowed source after the clone's last real read cannot make the elided read dangle, which
/// is exactly the shape of `val cur = m[k]; match cur ... m[k] = cur + 1` (the write comes after the last use
/// of `cur`; the Release in the join block is not a use).
fn blocks_needing(func: &LinFunction, succs: &[Vec<usize>], dst: Temp, def_block: usize) -> HashSet<usize> {
    let mut need: Vec<bool> = func
        .blocks
        .iter()
        .map(|b| {
            b.instructions.iter().any(|i| !matches!(i, Instruction::Release { val, .. } if *val == dst) && instr_uses_temp(i, dst))
                || terminator_uses(&b.terminator, dst)
        })
        .collect();
    need[def_block] = false;
    loop {
        let mut changed = false;
        for b in 0..need.len() {
            // the defining block kills the value: a read in a later iteration is of a new clone
            if b != def_block && !need[b] && succs[b].iter().any(|&s| need[s]) {
                need[b] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    (0..need.len()).filter(|&b| succs[b].iter().any(|&s| need[s])).collect()
}

/// Temps that flow into another name: the source of a `Copy` / `Bind` / identity `Coerce`, or an incoming of a
/// `Phi`. A read through such an alias (`val y = x; ...; print(y)`) is a read of the clone that the direct-use
/// window cannot see, and a phi in the defining block can carry the clone around a loop back edge, so a clone
/// that has any alias keeps the conservative window (the Release counts as a use up to the Release).
fn aliased_temps(func: &LinFunction) -> HashSet<Temp> {
    let mut out = HashSet::new();
    for i in func.blocks.iter().flat_map(|b| b.instructions.iter()) {
        match i {
            Instruction::Copy { src, .. } | Instruction::Bind { src, .. } => {
                out.insert(*src);
            }
            Instruction::Coerce { src, from_ty, to_ty, .. } if crate::lower::aliases_source(from_ty, to_ty) => {
                out.insert(*src);
            }
            Instruction::Phi { incomings, .. } => {
                out.extend(incomings.iter().map(|(t, _)| *t));
            }
            _ => {}
        }
    }
    out
}

fn block_successors(t: &Terminator) -> Vec<BlockId> {
    match t {
        Terminator::Jump(b) => vec![*b],
        Terminator::CondJump { then_block, else_block, .. } => vec![*then_block, *else_block],
        Terminator::Switch { cases, default, .. } => cases.iter().map(|(_, b)| *b).chain(std::iter::once(*default)).collect(),
        _ => vec![],
    }
}

/// Can the clone still be really read at or after instruction `i` of block `bi` (within `i..end`, or later)?
fn dst_read_from(func: &LinFunction, tight: bool, need_out: &HashSet<usize>, bi: usize, i: usize, end: usize, dst: Temp) -> bool {
    if !tight {
        return true;
    }
    let b = &func.blocks[bi];
    if need_out.contains(&bi) || terminator_uses(&b.terminator, dst) {
        return true;
    }
    b.instructions[i..end.max(i)].iter().any(|ins| !matches!(ins, Instruction::Release { val, .. } if *val == dst) && instr_uses_temp(ins, dst))
}

fn terminator_uses(t: &Terminator, temp: Temp) -> bool {
    match t {
        Terminator::Return(Some(x)) => *x == temp,
        Terminator::CondJump { cond, .. } => *cond == temp,
        Terminator::Switch { val, .. } => *val == temp,
        Terminator::TailCall { args, .. } => args.contains(&temp),
        _ => false,
    }
}

/// Alias root of every temp joined by a `Copy` / `Bind` / identity `Coerce` (the temps then name one
/// object whatever their static types say).
fn alias_roots(func: &LinFunction) -> HashMap<Temp, Temp> {
    fn find(p: &mut HashMap<Temp, Temp>, t: Temp) -> Temp {
        let mut r = t;
        while let Some(&n) = p.get(&r) {
            if n == r {
                break;
            }
            r = n;
        }
        r
    }
    let mut p: HashMap<Temp, Temp> = HashMap::new();
    for i in func.blocks.iter().flat_map(|b| b.instructions.iter()) {
        let (a, b) = match i {
            Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => (*dst, *src),
            Instruction::Coerce { dst, src, from_ty, to_ty } if crate::lower::aliases_source(from_ty, to_ty) => (*dst, *src),
            _ => continue,
        };
        let (ra, rb) = (find(&mut p, a), find(&mut p, b));
        if ra != rb {
            p.insert(ra, rb);
        }
    }
    let keys: Vec<Temp> = p.keys().copied().collect();
    keys.into_iter().map(|t| (t, find(&mut p, t))).collect()
}

fn elide_clonebox_reads_fn(func: &mut LinFunction, postdom: &PostDom, live: &OnceCell<Liveness>, conv_map: &HashMap<FuncId, Vec<Convention>>, named_conv_map: &HashMap<String, Vec<Convention>>) -> bool {
    let roots = alias_roots(func);
    let aliased = aliased_temps(func);
    let succs: Vec<Vec<usize>> = {
        let index: HashMap<BlockId, usize> = func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
        func.blocks.iter().map(|b| block_successors(&b.terminator).iter().filter_map(|s| index.get(s).copied()).collect()).collect()
    };
    // clones already elided in this function: a chain (`t2 = CloneBox t1; t1 = CloneBox t0`) would substitute
    // through an elided clone, and the outer window never saw the reads of the inner source, so a clone whose
    // source is another elided clone (or whose result is the source of one) keeps its box
    let mut elided_dsts: HashSet<Temp> = HashSet::new();
    let mut elided_srcs: HashSet<Temp> = HashSet::new();
    let flow = OnceCell::new();
    let block_index: HashMap<BlockId, usize> = func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();

    let mut elisions: Vec<CloneBoxElision> = Vec::new();
    let facts = Facts::new(func);

    // For each block, scan for CloneBox instructions.
    for clone_block_idx in 0..func.blocks.len() {
        let clone_block_id = func.blocks[clone_block_idx].id;
        let instrs = func.blocks[clone_block_idx].instructions.clone();

        for (clone_instr_idx, instr) in instrs.iter().enumerate() {
            let (dst, src) = match instr {
                Instruction::CloneBox { dst, src, ty } if is_union_clonebox_ty(ty) => (*dst, *src),
                _ => continue,
            };
            // substituting `src` for `dst` must not put a boxed temp where a flat `Scalar | Null` is expected (or the
            // reverse): the flat decision is made before this pass, and a clone between the two is a representation change
            if func.repr_of(dst).is_flat_nullable() != func.repr_of(src).is_flat_nullable()
                || func.repr_of(dst).is_flat_box() != func.repr_of(src).is_flat_box()
            {
                continue;
            }

            // STEP 1: Find the Release for `dst` using the idom chain (same as cross-block
            // Retain/Release search). The Release must post-dominate the CloneBox block.
            let release_loc = find_clonebox_release_cross_block(
                dst,
                clone_block_idx,
                clone_instr_idx,
                func,
                &block_index,
                postdom,
                conv_map,
                named_conv_map,
                &flow,
            );
            let (release_block_idx, release_instr_idx) = match release_loc {
                Some(x) => x,
                None => continue,
            };
            let release_block_id = func.blocks[release_block_idx].id;

            // STEP 2: Collect all blocks where `dst` is live (live_in or live_out).
            // These are the blocks that have uses of `dst` and need checking.
            // We only need blocks that are between the CloneBox and the Release:
            // those dominated by clone_block and that post-dom from which release
            // is reachable. Using liveness is sufficient: `dst` is live in exactly
            // those blocks.
            //
            // Special cases:
            // - Clone block: live from clone_instr_idx+1 to end of block (may flow out).
            // - Release block: live from start to release_instr_idx (exclusive).
            // - Intermediate blocks: `dst ∈ live_in`.

            // Collect all block_indices where dst is live_in (intermediate blocks):
            let liveness = live.get_or_init(|| Liveness::compute(func));
            let live_blocks: Vec<usize> = func.blocks.iter().enumerate().filter_map(|(bi, b)| {
                if liveness.live_in.get(&b.id).map_or(false, |s| s.contains(&dst)) {
                    Some(bi)
                } else {
                    None
                }
            }).collect();

            let tight = !aliased.contains(&dst);
            let need_out = if tight { blocks_needing(func, &succs, dst, clone_block_idx) } else { HashSet::new() };
            // STEP 3: Check all blocks for sound elision.
            // For each block where dst is live, verify:
            //   (a) all uses of dst are at Borrow positions (no interference),
            //   (b) src is not invalidated.
            let mut all_clean = true;
            let mut substitutions: Vec<(usize, usize)> = Vec::new();

            // Check clone block (after clone_instr_idx).
            {
                let instrs_cb = &func.blocks[clone_block_idx].instructions;
                let start = clone_instr_idx + 1;
                let end = if clone_block_idx == release_block_idx {
                    release_instr_idx
                } else {
                    instrs_cb.len()
                };
                for i in start..end {
                    let instr = &instrs_cb[i];
                    if instr_uses_temp(instr, dst) {
                        if instr_is_interference(dst, instr, conv_map, named_conv_map) {
                            all_clean = false;
                            break;
                        }
                        substitutions.push((clone_block_idx, i));
                    }
                    if dst_read_from(func, tight, &need_out, clone_block_idx, i, end, dst) && clonebox_src_invalidates(&facts, &roots, src, instr) {
                        all_clean = false;
                        break;
                    }
                }
            }
            if !all_clean { continue; }

            // Check intermediate blocks (live_in blocks that are not the clone/release block).
            for &bi in &live_blocks {
                if bi == clone_block_idx || bi == release_block_idx { continue; }
                let instrs_b = &func.blocks[bi].instructions;
                let end = instrs_b.len();
                for i in 0..end {
                    let instr = &instrs_b[i];
                    if instr_uses_temp(instr, dst) {
                        if instr_is_interference(dst, instr, conv_map, named_conv_map) {
                            all_clean = false;
                            break;
                        }
                        substitutions.push((bi, i));
                    }
                    if dst_read_from(func, tight, &need_out, bi, i, end, dst) && clonebox_src_invalidates(&facts, &roots, src, instr) {
                        all_clean = false;
                        break;
                    }
                }
                if !all_clean { break; }
            }
            if !all_clean { continue; }

            // Check release block (before release_instr_idx), if different from clone block.
            if release_block_idx != clone_block_idx {
                let instrs_rb = &func.blocks[release_block_idx].instructions;
                for i in 0..release_instr_idx {
                    let instr = &instrs_rb[i];
                    if instr_uses_temp(instr, dst) {
                        if instr_is_interference(dst, instr, conv_map, named_conv_map) {
                            all_clean = false;
                            break;
                        }
                        substitutions.push((release_block_idx, i));
                    }
                    if dst_read_from(func, tight, &need_out, release_block_idx, i, release_instr_idx, dst) && clonebox_src_invalidates(&facts, &roots, src, instr) {
                        all_clean = false;
                        break;
                    }
                }
                if !all_clean { continue; }
            }

            // STEP 4: Verify Bm (release block) post-dominates B0 (clone block).
            if !postdom.post_dominates(release_block_id, clone_block_id)
                || release_reachable_bypassing(func, clone_block_id, release_block_id)
            {
                continue;
            }

            if elided_dsts.contains(&src) || elided_srcs.contains(&dst) {
                continue;
            }
            elided_dsts.insert(dst);
            elided_srcs.insert(src);
            elisions.push(CloneBoxElision {
                clone_block_idx,
                clone_instr_idx,
                release_block_idx,
                release_instr_idx,
                dst,
                src,
                substitutions,
            });
        }
    }

    if elisions.is_empty() {
        return false;
    }

    // Apply elisions: substitute dst→src in all collected sites, remove CloneBox + Release.
    // Sort substitutions by (block_idx, instr_idx) ascending; removals descending per block.
    let mut to_remove: HashSet<(usize, usize)> = HashSet::new();
    let mut all_subs: Vec<(usize, usize, Temp, Temp)> = Vec::new(); // (bi, ii, old, new)

    for e in &elisions {
        to_remove.insert((e.clone_block_idx, e.clone_instr_idx));
        to_remove.insert((e.release_block_idx, e.release_instr_idx));
        for &(bi, ii) in &e.substitutions {
            all_subs.push((bi, ii, e.dst, e.src));
        }
    }

    // Apply substitutions (forward order within each block; index shifts from removals
    // happen AFTER substitution, so indices are still valid here).
    for (bi, ii, old, new) in &all_subs {
        substitute_temp_in_instr(&mut func.blocks[*bi].instructions[*ii], *old, *new);
    }

    // Remove in descending order per block.
    remove_marked(func, &to_remove);
    true
}

/// Returns true for union-typed CloneBox — the case where a fresh box is
/// allocated by `lin_tagged_clone`. Concrete-RC CloneBox degrades to a plain
/// Retain (no allocation), so the Retain/Release pass already handles it.
fn is_union_clonebox_ty(ty: &Type) -> bool {
    lin_check::classify::classify(ty).is_union_shaped()
}

// ===========================================================================
// FieldGet/Index-result Retain elision
// ===========================================================================
//
// Eliminates `Retain { val: dst }` / `Release { val: dst }` pairs where `dst`
// is the result of a `FieldGet { dst, object }` whose `result_ty` is a
// concrete-RC collection type (Array, Object, Map, Str, etc.) AND:
//   1. `dst` is ONLY consumed at Borrow-convention positions across its live
//      range — the existing `instr_is_interference` predicate rejects Own-
//      convention uses, escapes, and non-Borrow calls.
//   2. `object` (the container that holds the field) is not released or
//      redefined in any block where `dst` is live — the container's owner
//      outlives all reads of `dst`.
//   3. The Release block post-dominates the Retain block — the Release is
//      reached on every execution path through the Retain.
//
// Why this is sound:
//   A `FieldGet` extracts a raw interior pointer from a sealed struct (a
//   constant-offset load from the struct's heap allocation). That pointer is
//   valid as long as the container is alive and not mutated. The interference
//   check rejects any `IndexSet`, `FieldSet`, `CellSet`, `GlobalValSet`, or
//   any non-Borrow call — exactly the instructions that could mutate the
//   backing store or drop the container. The container-liveness check
//   (`src_instr_invalidates`) rejects any Release or redefinition of `object`.
//   Together these guarantee the interior pointer remains valid for all reads.
//
// Unlike CloneBox elision, NO substitution is needed: the FieldGet instruction
// itself stays (it performs the actual field load). We only remove the
// Retain and its matching Release, leaving `dst` in place but without an RC
// count increment. The FieldGet yields a borrowed interior pointer; the
// container's reference covers it for the duration of the live range.
//
// Cross-block support mirrors the CloneBox pass exactly: uses of `dst` may
// span multiple basic blocks; all live blocks are checked; the Release is
// located via the idom post-dominator chain.

/// A FieldGet Retain/Release pair that is safe to elide.
struct FieldGetElision {
    /// The block/index of the Retain instruction to remove.
    retain_block_idx: usize,
    retain_instr_idx: usize,
    /// The block/index of the Release instruction to remove.
    release_block_idx: usize,
    release_instr_idx: usize,
}

fn elide_fieldget_retain_fn(func: &mut LinFunction, postdom: &PostDom, live: &OnceCell<Liveness>, conv_map: &HashMap<FuncId, Vec<Convention>>, named_conv_map: &HashMap<String, Vec<Convention>>) {
    let flow = OnceCell::new();
    let block_index: HashMap<BlockId, usize> = func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();

    let mut elisions: Vec<FieldGetElision> = Vec::new();

    for retain_block_idx in 0..func.blocks.len() {
        let retain_block_id = func.blocks[retain_block_idx].id;
        let instrs = func.blocks[retain_block_idx].instructions.clone();

        for (retain_instr_idx, instr) in instrs.iter().enumerate() {
            // Looking for: Retain { val: dst } where dst came from a FieldGet
            // in the same block at the immediately preceding instruction.
            let (dst, retain_ty) = match instr {
                Instruction::Retain { val, ty } if is_concrete_rc_ty(ty) => (*val, ty.clone()),
                _ => continue,
            };

            // The FieldGet must immediately precede this Retain in the same block.
            let container = if retain_instr_idx == 0 {
                continue; // No preceding instruction in this block.
            } else {
                match &instrs[retain_instr_idx - 1] {
                    Instruction::FieldGet { dst: fget_dst, object, result_ty, .. }
                        if *fget_dst == dst && is_concrete_rc_ty(result_ty) =>
                    {
                        *object
                    }
                    _ => continue, // Preceding instruction is not a FieldGet for this dst.
                }
            };

            // STEP 1: Find the Release for `dst` via the idom chain.
            let release_loc = find_clonebox_release_cross_block(
                dst,
                retain_block_idx,
                retain_instr_idx, // scan from retain_instr_idx+1
                func,
                &block_index,
                postdom,
                conv_map,
                named_conv_map,
                &flow,
            );
            let (release_block_idx, release_instr_idx) = match release_loc {
                Some(x) => x,
                None => continue,
            };
            let release_block_id = func.blocks[release_block_idx].id;

            // STEP 2: Collect all blocks where `dst` is live_in (intermediate blocks).
            let liveness = live.get_or_init(|| Liveness::compute(func));
            let live_blocks: Vec<usize> = func.blocks.iter().enumerate().filter_map(|(bi, b)| {
                if liveness.live_in.get(&b.id).map_or(false, |s| s.contains(&dst)) {
                    Some(bi)
                } else {
                    None
                }
            }).collect();

            // STEP 3: Check all blocks in `dst`'s live range.
            // For each block where dst is live, verify:
            //   (a) all uses of dst are at Borrow positions (no interference),
            //   (b) container is not invalidated (released or redefined).
            let mut all_clean = true;

            // Check retain block (after retain_instr_idx, i.e., the uses after the Retain).
            {
                let instrs_rb = &func.blocks[retain_block_idx].instructions;
                let start = retain_instr_idx + 1;
                let end = if retain_block_idx == release_block_idx {
                    release_instr_idx
                } else {
                    instrs_rb.len()
                };
                for i in start..end {
                    let instr = &instrs_rb[i];
                    if instr_uses_temp(instr, dst) && instr_is_interference(dst, instr, conv_map, named_conv_map) {
                        all_clean = false;
                        break;
                    }
                    if fieldget_src_invalidates(container, instr) || view_call_clobbered(dst, instr) {
                        all_clean = false;
                        break;
                    }
                }
            }
            if !all_clean { continue; }

            // Check intermediate blocks (live_in blocks that are not the retain/release block).
            for &bi in &live_blocks {
                if bi == retain_block_idx || bi == release_block_idx { continue; }
                let instrs_b = &func.blocks[bi].instructions;
                for i in 0..instrs_b.len() {
                    let instr = &instrs_b[i];
                    if instr_uses_temp(instr, dst) && instr_is_interference(dst, instr, conv_map, named_conv_map) {
                        all_clean = false;
                        break;
                    }
                    if fieldget_src_invalidates(container, instr) || view_call_clobbered(dst, instr) {
                        all_clean = false;
                        break;
                    }
                }
                if !all_clean { break; }
            }
            if !all_clean { continue; }

            // Check release block (before release_instr_idx), if different from retain block.
            if release_block_idx != retain_block_idx {
                let instrs_relb = &func.blocks[release_block_idx].instructions;
                for i in 0..release_instr_idx {
                    let instr = &instrs_relb[i];
                    if instr_uses_temp(instr, dst) && instr_is_interference(dst, instr, conv_map, named_conv_map) {
                        all_clean = false;
                        break;
                    }
                    if fieldget_src_invalidates(container, instr) || view_call_clobbered(dst, instr) {
                        all_clean = false;
                        break;
                    }
                }
                if !all_clean { continue; }
            }

            // STEP 4: Verify release block post-dominates retain block.
            if !postdom.post_dominates(release_block_id, retain_block_id)
                || release_reachable_bypassing(func, retain_block_id, release_block_id)
            {
                continue;
            }

            let _ = retain_ty; // silence unused warning
            elisions.push(FieldGetElision {
                retain_block_idx,
                retain_instr_idx,
                release_block_idx,
                release_instr_idx,
            });
        }
    }

    if elisions.is_empty() {
        return;
    }

    // Collect all (block_idx, instr_idx) pairs to remove.
    let mut to_remove: HashSet<(usize, usize)> = HashSet::new();
    for e in &elisions {
        to_remove.insert((e.retain_block_idx, e.retain_instr_idx));
        to_remove.insert((e.release_block_idx, e.release_instr_idx));
    }

    // Remove in descending order per block (same pattern as other passes).
    remove_marked(func, &to_remove);
}

/// Returns true if `instr` uses `temp` in any position (use, def, or otherwise).
/// We use this to enumerate substitution sites.
fn instr_uses_temp(instr: &Instruction, temp: Temp) -> bool {
    let (uses, _) = crate::liveness::instr_use_def(instr);
    uses.contains(&temp)
}

/// Returns true if `instr` invalidates the borrowed source pointer `src`.
/// A source is invalidated when it is Released (container freed) or Redefined
/// (the slot now points to something else). We do NOT flag ownership-transferring
/// calls here because `src` is the borrowed result of `lin_map_get` (an interior
/// pointer); only releasing the CONTAINER that produced `src` would dangle it,
/// which the interference check on `dst` already prevents (any Own-convention use
/// of the container in a call is interference). Being conservative: release or
/// def of `src` itself invalidates it.
fn src_instr_invalidates(src: Temp, instr: &Instruction) -> bool {
    match instr {
        Instruction::Release { val, .. } if *val == src => return true,
        _ => {}
    }
    let (_, defs) = crate::liveness::instr_use_def(instr);
    defs.contains(&src)
}

/// Eliding a `CloneBox` of a borrowed read makes the clone's uses reads of the container's interior. Under
/// the insertion pass the container is kept alive until the last use of the clone (`rc_insert` extends it
/// through the clone), so only a WRITE into a container (which drops or moves what the read points at)
/// invalidates; the hand-placed form needs nothing more than [`src_instr_invalidates`].
fn clonebox_src_invalidates(facts: &Facts, roots: &HashMap<Temp, Temp>, src: Temp, instr: &Instruction) -> bool {
    let func = facts.func;
    // The source is the borrowed value of a MUTABLE module slot or a captured `var` cell: an instruction that
    // may assign it (directly, or by running code that does) replaces it and frees the old value the read
    // points at, with no use of the clone or of the slot in this function to show for it.
    if slot_read_clobbered(src, instr) {
        return true;
    }
    // The end of a cell frees the box a read of it points at, and a block's value can be read after that.
    if let Instruction::FreeCell { cell: freed, .. } = instr {
        if facts.defs(src).iter().any(|i| matches!(i, Instruction::CellGet { dst, cell, .. } if *dst == src && cell == freed)) {
            return true;
        }
    }
    // A call that may write the heap can store over the slot the read points at (`m["a"] = n` in a callee or a
    // closure), freeing the value the clone would have kept (#519). It is harmless only when the call provably leaves
    // the heap alone, or the container is local to this function and not handed to the call.
    if matches!(instr, Instruction::Call { .. } | Instruction::CallIntrinsic { .. }) {
        // (a read of a module slot or a cell is kept alive by the slot itself: only an assignment of that variable,
        // `slot_read_clobbered` above, frees it)
        let container = func.read_parent.get(&src).copied().or_else(|| {
            facts.defs(src).iter().find_map(|i| match i {
                Instruction::Index { dst, object, .. } | Instruction::FieldGet { dst, object, .. } if *dst == src => Some(*object),
                Instruction::SealedArrayFieldGet { dst, array, .. } | Instruction::BoxedArrayFieldGet { dst, array, .. } if *dst == src => Some(*array),
                _ => None,
            })
        });
        let hit = container.is_some_and(|container| {
            VIEW_WRITES.with(|c| match c.borrow().as_ref() {
                Some(w) => !crate::rc_insert::immutable_pinned(facts, w, container) && crate::rc_insert::may_change_container(facts, w, container, instr),
                None => crate::rc_insert::clobbers(&func.temp_types, instr),
            })
        });
        if hit {
            return true;
        }
    }
    if strict_views() {
        // a clone of a mutable module slot's value: only a store to that same slot replaces the value
        let slot = facts.defs(src).iter().find_map(|i| match i {
            Instruction::GlobalValGet { dst, slot, .. } if *dst == src => Some(*slot),
            _ => None,
        });
        if let Some(slot) = slot {
            if matches!(instr, Instruction::GlobalValSet { slot: s2, .. } if *s2 == slot) {
                return true;
            }
            return src_instr_invalidates(src, instr);
        }
        let container = func.read_parent.get(&src).copied();
        let container_ty = container.and_then(|c| func.temp_types.get(&c));
        let root = |t: Temp| roots.get(&t).copied().unwrap_or(t);
        let hit = match instr {
            _ if crate::rc_insert::writes_scalar_field(instr) => false,
            // a write that MAY target the container the read points into: the same alias class (an
            // identity `Coerce` / `Bind` can change the static type), equal static types, or either side
            // unresolved; without a recorded container, any write
            Instruction::FieldSet { object, obj_ty, .. } | Instruction::IndexSet { object, obj_ty, .. } => match (container, container_ty) {
                (Some(c), Some(cty)) => {
                    root(*object) == root(c) || obj_ty == cty || crate::rc_insert::writes_element(cty, obj_ty) || is_unresolved(obj_ty) || is_unresolved(cty)
                }
                _ => true,
            },
            Instruction::CellSet { .. } | Instruction::GlobalValSet { .. } => true,
            _ => false,
        };
        if hit {
            return true;
        }
    }
    src_instr_invalidates(src, instr)
}

fn is_unresolved(t: &Type) -> bool {
    matches!(t, Type::TypeVar(_) | Type::Named(_) | Type::Union(_))
}

/// The stricter form used when eliding a borrowed FieldGet read's Retain/Release pair: besides what
/// [`src_instr_invalidates`] rejects, a write into a container drops the slot's previous value, and a
/// release of ANY other value can free the container the read points into (the insertion pass releases
/// a parent as soon as its last use is over). Neither mentions the read's result, so the use-based
/// interference check cannot see them.
fn fieldget_src_invalidates(src: Temp, instr: &Instruction) -> bool {
    (strict_views() && matches!(
        instr,
        Instruction::Release { .. }
            | Instruction::ReleaseIfDistinct { .. }
            | Instruction::ReleaseRawIfDistinct { .. }
            | Instruction::FreeBoxShell { .. }
            | Instruction::FreeBoxShellIfDistinct { .. }
            | Instruction::FieldSet { .. }
            | Instruction::IndexSet { .. }
            | Instruction::CellSet { .. }
            | Instruction::GlobalValSet { .. }
    ) && !overwrites_only_scalars(instr)) || src_instr_invalidates(src, instr)
}

/// Whether `instr` stores into a variable or record field that holds only scalars, which releases nothing.
fn overwrites_only_scalars(instr: &Instruction) -> bool {
    match instr {
        Instruction::CellSet { ty, .. } | Instruction::GlobalValSet { ty, .. } => crate::rc_insert::scalar_only_slot(ty),
        _ => crate::rc_insert::writes_scalar_field(instr),
    }
}

/// Find the Release for `dst` using the idom post-dominator chain, starting from
/// the clone block. Returns `(release_block_idx, release_instr_idx)` when a clean,
/// post-dominating Release is found; `None` otherwise.
///
/// Mirrors `find_paired_release_cross_block` for Retain/Release, extended to:
///   - start the idom walk from the clone block itself (same-block release falls
///     through to the idom chain as well),
///   - scan from `clone_instr_idx+1` within the clone block (not from 0).
fn find_clonebox_release_cross_block(
    dst: Temp,
    clone_block_idx: usize,
    clone_instr_idx: usize,
    func: &LinFunction,
    block_index: &HashMap<BlockId, usize>,
    postdom: &PostDom,
    conv_map: &HashMap<FuncId, Vec<Convention>>,
    named_conv_map: &HashMap<String, Vec<Convention>>,
    flow: &OnceCell<Flow>,
) -> Option<(usize, usize)> {
    let clone_block_id = func.blocks[clone_block_idx].id;

    // Check same block first (scan from clone_instr_idx+1).
    let tail_instrs = &func.blocks[clone_block_idx].instructions;
    for i in (clone_instr_idx + 1)..tail_instrs.len() {
        match &tail_instrs[i] {
            Instruction::Release { val, .. } if *val == dst => {
                return Some((clone_block_idx, i));
            }
            other => {
                let (_, defs) = crate::liveness::instr_use_def(other);
                if defs.contains(&dst) {
                    return None; // dst redefined
                }
            }
        }
    }

    // Walk the idom chain from the clone block's immediate post-dominator.
    let mut current_id = clone_block_id;
    let mut visited: HashSet<BlockId> = HashSet::new();
    visited.insert(clone_block_id);

    loop {
        let Some(next_id) = postdom.idom(current_id) else { break };
        if visited.contains(&next_id) { break; }
        visited.insert(next_id);

        let Some(&idx) = block_index.get(&next_id) else { break };
        let block = &func.blocks[idx];

        // Search for the Release at the start of this block.
        if let Some(release_pos) = find_release_at_block_start(dst, block, |_| false) {
            if region_clobbers_borrowed_read(func, clone_block_id, next_id, dst)
                || flow.get_or_init(|| Flow::of(func)).taken_between(func, (clone_block_idx, clone_instr_idx), (idx, release_pos), dst, conv_map, named_conv_map)
            {
                return None;
            }
            return Some((idx, release_pos));
        }

        // If this block is tainted for `dst` or redefs it, stop.
        if !block_is_clean_for(dst, block, conv_map, named_conv_map) || !block_temp_survives(dst, block) {
            break;
        }

        current_id = next_id;
    }

    None
}

/// Substitute `old_temp` → `new_temp` in all USE positions of `instr`.
/// Only replaces USE occurrences (input operands), never DEF positions
/// (which are outputs / destinations). This is safe because elision removes
/// the instruction that defined `old_temp`, so no instruction after the
/// CloneBox should define it — but we guard conservatively anyway.
pub(crate) fn substitute_temp_in_instr(instr: &mut Instruction, old: Temp, new: Temp) {
    macro_rules! sub {
        ($t:expr) => { if *$t == old { *$t = new; } };
    }
    match instr {
        Instruction::Copy { src, .. } => { sub!(src); }
        Instruction::Phi { incomings, .. } => {
            for (t, _) in incomings.iter_mut() { sub!(t); }
        }
        Instruction::Unary { operand, .. } => { sub!(operand); }
        Instruction::Binary { lhs, rhs, .. } => { sub!(lhs); sub!(rhs); }
        Instruction::Coerce { src, .. } => { sub!(src); }
        Instruction::Call { callee, args, .. } => {
            for a in args.iter_mut() { sub!(a); }
            if let CallTarget::Indirect(t) = callee { sub!(t); }
        }
        Instruction::CallIntrinsic { args, .. } => {
            for a in args.iter_mut() { sub!(a); }
        }
        Instruction::MakeClosure { captures, .. } => {
            for c in captures.iter_mut() { sub!(c); }
        }
        Instruction::MakeObject { fields, spreads, computed_fields, .. } => {
            for (_, v) in fields.iter_mut() { sub!(v); }
            for s in spreads.iter_mut() { sub!(s); }
            for (k, v) in computed_fields.iter_mut() { sub!(k); sub!(v); }
        }
        Instruction::MakeArray { elements, spreads, .. } => {
            for e in elements.iter_mut() { sub!(e); }
            for (_, t) in spreads.iter_mut() { sub!(t); }
        }
        Instruction::Index { object, key, .. } => { sub!(object); sub!(key); }
        Instruction::RangeInBounds { list, first, bound, add, sub: subtracted, .. } => {
            sub!(list);
            sub!(first);
            sub!(bound);
            for t in add.iter_mut().chain(subtracted.iter_mut()) { sub!(t); }
        }
        Instruction::IndexSet { object, key, value, .. } => { sub!(object); sub!(key); sub!(value); }
        Instruction::FieldGet { object, .. } => { sub!(object); }
        Instruction::FieldSet { object, value, .. } => { sub!(object); sub!(value); }
        Instruction::SealedArrayFieldGet { array, index, .. } => { sub!(array); sub!(index); }
        Instruction::BoxedArrayFieldGet { array, index, .. } => { sub!(array); sub!(index); }
        Instruction::EnvCapture { env, .. } => { sub!(env); }
        Instruction::ArrayLenCheck { val, .. } => { sub!(val); }
        Instruction::ObjectRest { src, .. } => { sub!(src); }
        Instruction::GlobalValSet { value, .. } => { sub!(value); }
        Instruction::MakeCell { init, .. } => { sub!(init); }
        Instruction::CellGet { cell, .. } => { sub!(cell); }
        Instruction::CellSet { cell, value, .. } => { sub!(cell); sub!(value); }
        Instruction::FreeCell { cell, .. } => { sub!(cell); }
        Instruction::Retain { val, .. } => { sub!(val); }
        Instruction::Release { val, .. } => { sub!(val); }
        Instruction::CloneBox { src, .. } => { sub!(src); }  // dst is a def — not substituted
        Instruction::FreeBoxShell { val } => { sub!(val); }
        Instruction::FreeBoxShellIfDistinct { val, other } => { sub!(val); sub!(other); }
        Instruction::ReleaseIfDistinct { val, other } => { sub!(val); sub!(other); }
        Instruction::ReleaseRawIfDistinct { val, other, .. } => { sub!(val); sub!(other); }
        Instruction::IsType { val, .. } => { sub!(val); }
        Instruction::SumTagEq { val, .. } => { sub!(val); }
        Instruction::HasPattern { val, .. } => { sub!(val); }
        Instruction::MatchesSchema { val, .. } => { sub!(val); }
        Instruction::Box { val, .. } => { sub!(val); }
        Instruction::Unbox { val, .. } => { sub!(val); }
        Instruction::Bind { src, .. } => { sub!(src); }
        Instruction::CopyOut { src, .. } => { sub!(src); }
        Instruction::CopyInto { dest, src, .. } => { sub!(dest); sub!(src); }
        Instruction::Panic { msg } => { sub!(msg); }
        // No-use instructions: Const, GlobalValGet, MakeNamedClosure, DebugDeclare
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a single-block function with the given instructions.
    fn make_fn(id: FuncId, instrs: Vec<Instruction>) -> LinFunction {
        make_fn_with_term(id, instrs, Terminator::Return(None))
    }

    fn make_fn_with_term(id: FuncId, instrs: Vec<Instruction>, term: Terminator) -> LinFunction {
        let block = BasicBlock {
            id: BlockId(0),
            label: None,
            instructions: instrs,
            terminator: term,
            span: None,
            instr_spans: Vec::new(),
        };
        let mut temp_types = std::collections::HashMap::new();
        temp_types.insert(Temp(0), Type::Str);
        temp_types.insert(Temp(1), Type::Str);
        temp_types.insert(Temp(2), Type::Str);
        LinFunction {
            id,
            name: None,
            params: vec![],
            is_closure: false,
            ret_ty: Type::Null,
            boxed_return: false,
            param_conventions: Vec::new(),
            ret_convention: Convention::Own,
            blocks: vec![block],
            temp_types,
            temp_count: 3,
            intrinsic_slots: std::collections::HashMap::new(),
            repr: Vec::new(),
            coverage_origin: None,
            substr_fuse: std::collections::HashMap::new(),
            getset_fuse: Default::default(),
            rc_inserted: false,
            read_parent: std::collections::HashMap::new(),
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

    /// Build a two-block function:
    ///   block 0 → instrs0, terminates with Jump(BlockId(1))
    ///   block 1 → instrs1, terminates with Return(None)
    fn make_two_block_fn(
        id: FuncId,
        instrs0: Vec<Instruction>,
        instrs1: Vec<Instruction>,
    ) -> LinFunction {
        let block0 = BasicBlock {
            id: BlockId(0),
            label: None,
            instructions: instrs0,
            terminator: Terminator::Jump(BlockId(1)),
            span: None,
            instr_spans: Vec::new(),
        };
        let block1 = BasicBlock {
            id: BlockId(1),
            label: None,
            instructions: instrs1,
            terminator: Terminator::Return(None),
            span: None,
            instr_spans: Vec::new(),
        };
        let mut temp_types = std::collections::HashMap::new();
        temp_types.insert(Temp(0), Type::Str);
        temp_types.insert(Temp(1), Type::Str);
        temp_types.insert(Temp(2), Type::Str);
        LinFunction {
            id,
            name: None,
            params: vec![],
            is_closure: false,
            ret_ty: Type::Null,
            boxed_return: false,
            param_conventions: Vec::new(),
            ret_convention: Convention::Own,
            blocks: vec![block0, block1],
            temp_types,
            temp_count: 3,
            intrinsic_slots: std::collections::HashMap::new(),
            repr: Vec::new(),
            coverage_origin: None,
            substr_fuse: std::collections::HashMap::new(),
            getset_fuse: Default::default(),
            rc_inserted: false,
            read_parent: std::collections::HashMap::new(),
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

    /// Build a three-block function:
    ///   block 0 → instrs0, terminates with Jump(BlockId(1))
    ///   block 1 → instrs1, terminates with Jump(BlockId(2))
    ///   block 2 → instrs2, terminates with Return(None)
    fn make_three_block_fn(
        id: FuncId,
        instrs0: Vec<Instruction>,
        instrs1: Vec<Instruction>,
        instrs2: Vec<Instruction>,
    ) -> LinFunction {
        let block0 = BasicBlock {
            id: BlockId(0),
            label: None,
            instructions: instrs0,
            terminator: Terminator::Jump(BlockId(1)),
            span: None,
            instr_spans: Vec::new(),
        };
        let block1 = BasicBlock {
            id: BlockId(1),
            label: None,
            instructions: instrs1,
            terminator: Terminator::Jump(BlockId(2)),
            span: None,
            instr_spans: Vec::new(),
        };
        let block2 = BasicBlock {
            id: BlockId(2),
            label: None,
            instructions: instrs2,
            terminator: Terminator::Return(None),
            span: None,
            instr_spans: Vec::new(),
        };
        let mut temp_types = std::collections::HashMap::new();
        temp_types.insert(Temp(0), Type::Str);
        temp_types.insert(Temp(1), Type::Str);
        temp_types.insert(Temp(2), Type::Str);
        LinFunction {
            id,
            name: None,
            params: vec![],
            is_closure: false,
            ret_ty: Type::Null,
            boxed_return: false,
            param_conventions: Vec::new(),
            ret_convention: Convention::Own,
            blocks: vec![block0, block1, block2],
            temp_types,
            temp_count: 3,
            intrinsic_slots: std::collections::HashMap::new(),
            repr: Vec::new(),
            coverage_origin: None,
            substr_fuse: std::collections::HashMap::new(),
            getset_fuse: Default::default(),
            rc_inserted: false,
            read_parent: std::collections::HashMap::new(),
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

    fn make_module(func: LinFunction) -> LinModule {
        LinModule {
            functions: vec![func],
            global_fn_slots: std::collections::HashMap::new(),
            intrinsics: std::collections::HashMap::new(),
            default_descriptors: std::collections::HashMap::new(),
            heap_facts: None, immutable: None, imported: false, initialises: Default::default(),
            reading_params: Default::default(), foreign_symbols: Default::default(),
        }
    }

    /// One long function that reads, writes and renames containers `steps` times.
    fn long_function(steps: usize) -> LinFunction {
        let mut instrs = Vec::new();
        let mut types = std::collections::HashMap::new();
        for k in 0..steps {
            let [object, renamed, read, key] = [0, 1, 2, 3].map(|n| Temp((4 * k + n) as u32));
            for t in [object, renamed, read, key] {
                types.insert(t, Type::Str);
            }
            instrs.extend([
                Instruction::Coerce { dst: renamed, src: object, from_ty: Type::Str, to_ty: Type::Str },
                Instruction::FieldGet { dst: read, object: renamed, field: "f".into(), obj_ty: Type::Str, result_ty: Type::Str },
                Instruction::Retain { val: read, ty: Type::Str },
                Instruction::IndexSet { object: renamed, key, value: read, obj_ty: Type::Str, key_ty: Type::Str, val_ty: Type::Str, nonneg: false, proven_inbounds: false },
                Instruction::Release { val: read, ty: Type::Str },
            ]);
        }
        let mut func = make_fn(FuncId(0), instrs);
        func.temp_types = types;
        func.temp_count = 4 * steps as u32;
        func
    }

    /// Questions about a container are answered from facts gathered once for the function, so the work
    /// grows with its length and not with its square.
    #[test]
    fn a_long_function_is_walked_once_for_its_alias_facts() {
        let steps = 200;
        let mut module = make_module(long_function(steps));
        crate::rc_insert::ALIAS_COERCE_QUESTIONS.with(|c| c.set(0));
        elide_rc(&mut module, &HashMap::new());
        let asked = crate::rc_insert::ALIAS_COERCE_QUESTIONS.with(|c| c.get());
        assert!(asked > 0 && asked <= 4 * steps, "{asked} for {steps} coercions");
    }

    // -------------------------------------------------------------------------
    // Existing single-block tests (regression)
    // -------------------------------------------------------------------------

    #[test]
    fn elides_adjacent_retain_release_with_no_interference() {
        // Retain(t0) followed immediately by Release(t0) with t0 still live = elide both.
        let instrs = vec![
            Instruction::Retain { val: Temp(0), ty: Type::Str },
            // Some use of t0 that keeps it live.
            Instruction::Copy { dst: Temp(1), src: Temp(0) },
            Instruction::Release { val: Temp(0), ty: Type::Str },
        ];
        let mut module = make_module(make_fn(FuncId(0), instrs));
        elide_rc(&mut module, &HashMap::new());
        let remaining = &module.functions[0].blocks[0].instructions;
        assert!(
            !remaining.iter().any(|i| matches!(i, Instruction::Retain { .. })),
            "Retain should be elided"
        );
        assert!(
            !remaining.iter().any(|i| matches!(i, Instruction::Release { .. })),
            "Release should be elided"
        );
    }

    /// Two Retains and two Releases of the same temp in one block (e.g. a heap parameter read
    /// twice) must elide ONE-TO-ONE: exactly one Retain/Release pair removed, one of each kept.
    /// Regression for the flat-array-arg-used-twice use-after-free, where both Retains paired to
    /// the first Release — eliding two Retains but (set-deduped) only one Release, leaving an
    /// unbalanced extra Release.
    #[test]
    fn elides_one_to_one_for_double_retain_double_release() {
        // Retain(t0), Copy, Retain(t0), Copy, Release(t0), Release(t0) — net balanced.
        let instrs = vec![
            Instruction::Retain { val: Temp(0), ty: Type::Str },
            Instruction::Copy { dst: Temp(1), src: Temp(0) },
            Instruction::Retain { val: Temp(0), ty: Type::Str },
            Instruction::Copy { dst: Temp(2), src: Temp(0) },
            Instruction::Release { val: Temp(0), ty: Type::Str },
            Instruction::Release { val: Temp(0), ty: Type::Str },
        ];
        let mut module = make_module(make_fn(FuncId(0), instrs));
        elide_rc(&mut module, &HashMap::new());
        let remaining = &module.functions[0].blocks[0].instructions;
        let retains = remaining.iter().filter(|i| matches!(i, Instruction::Retain { .. })).count();
        let releases = remaining.iter().filter(|i| matches!(i, Instruction::Release { .. })).count();
        // Balance must be preserved: equal counts of Retain and Release survive.
        assert_eq!(
            retains, releases,
            "retain/release counts must stay balanced (got {retains} retains, {releases} releases)"
        );
    }

    #[test]
    fn keeps_retain_release_with_call_in_between() {
        // Retain(t0) + Call + Release(t0): cannot elide because the call may alias.
        let instrs = vec![
            Instruction::Retain { val: Temp(0), ty: Type::Str },
            Instruction::Call {
                dst: Temp(1),
                callee: CallTarget::Named("foo".into()),
                args: vec![],
                ret_ty: Type::Null,
            },
            Instruction::Release { val: Temp(0), ty: Type::Str },
        ];
        let mut module = make_module(make_fn(FuncId(0), instrs));
        elide_rc(&mut module, &HashMap::new());
        let remaining = &module.functions[0].blocks[0].instructions;
        assert!(
            remaining.iter().any(|i| matches!(i, Instruction::Retain { .. })),
            "Retain should be kept"
        );
        assert!(
            remaining.iter().any(|i| matches!(i, Instruction::Release { .. })),
            "Release should be kept"
        );
    }

    // -------------------------------------------------------------------------
    // New cross-block tests
    // -------------------------------------------------------------------------

    /// Retain in block 0, Release in block 1 (direct successor), no interference
    /// anywhere — elide both.
    #[test]
    fn cross_block_elides_retain_release_clean_path() {
        // block 0: Retain(t0), Copy(t1, t0)  → Jump block 1
        // block 1: Release(t0)               → Return
        let instrs0 = vec![
            Instruction::Retain { val: Temp(0), ty: Type::Str },
            Instruction::Copy { dst: Temp(1), src: Temp(0) },
        ];
        let instrs1 = vec![
            Instruction::Release { val: Temp(0), ty: Type::Str },
        ];
        let mut module = make_module(make_two_block_fn(FuncId(0), instrs0, instrs1));
        elide_rc(&mut module, &HashMap::new());
        let b0 = &module.functions[0].blocks[0].instructions;
        let b1 = &module.functions[0].blocks[1].instructions;
        assert!(
            !b0.iter().any(|i| matches!(i, Instruction::Retain { .. })),
            "Retain in block 0 should be elided"
        );
        assert!(
            !b1.iter().any(|i| matches!(i, Instruction::Release { .. })),
            "Release in block 1 should be elided"
        );
    }

    /// Retain in block 0 with a Call also in block 0, Release in block 1 —
    /// path is tainted by the call, so keep both.
    #[test]
    fn cross_block_keeps_when_call_in_retain_block() {
        // block 0: Retain(t0), Call(t1, "foo", [])  → Jump block 1
        // block 1: Release(t0)                       → Return
        let instrs0 = vec![
            Instruction::Retain { val: Temp(0), ty: Type::Str },
            Instruction::Call {
                dst: Temp(1),
                callee: CallTarget::Named("foo".into()),
                args: vec![],
                ret_ty: Type::Null,
            },
        ];
        let instrs1 = vec![
            Instruction::Release { val: Temp(0), ty: Type::Str },
        ];
        let mut module = make_module(make_two_block_fn(FuncId(0), instrs0, instrs1));
        elide_rc(&mut module, &HashMap::new());
        let b0 = &module.functions[0].blocks[0].instructions;
        let b1 = &module.functions[0].blocks[1].instructions;
        assert!(
            b0.iter().any(|i| matches!(i, Instruction::Retain { .. })),
            "Retain should be kept (call in path)"
        );
        assert!(
            b1.iter().any(|i| matches!(i, Instruction::Release { .. })),
            "Release should be kept (call in path)"
        );
    }

    /// Retain in block 0, intermediate block 1 has a call, Release in block 2 —
    /// path through block 1 is tainted, so keep both.
    #[test]
    fn cross_block_keeps_when_call_in_intermediate_block() {
        // block 0: Retain(t0)                        → Jump block 1
        // block 1: Call(t1, "bar", [])               → Jump block 2
        // block 2: Release(t0)                        → Return
        let instrs0 = vec![
            Instruction::Retain { val: Temp(0), ty: Type::Str },
        ];
        let instrs1 = vec![
            Instruction::Call {
                dst: Temp(1),
                callee: CallTarget::Named("bar".into()),
                args: vec![],
                ret_ty: Type::Null,
            },
        ];
        let instrs2 = vec![
            Instruction::Release { val: Temp(0), ty: Type::Str },
        ];
        let mut module =
            make_module(make_three_block_fn(FuncId(0), instrs0, instrs1, instrs2));
        elide_rc(&mut module, &HashMap::new());
        let b0 = &module.functions[0].blocks[0].instructions;
        let b2 = &module.functions[0].blocks[2].instructions;
        assert!(
            b0.iter().any(|i| matches!(i, Instruction::Retain { .. })),
            "Retain should be kept (call in intermediate block)"
        );
        assert!(
            b2.iter().any(|i| matches!(i, Instruction::Release { .. })),
            "Release should be kept (call in intermediate block)"
        );
    }

    /// Retain in block 0, Release in block 1, temp NOT in live_out of block 1
    /// (last-use scenario). Path is clean. Both Retain and Release are elided.
    ///
    /// Note: because t0 is not returned and is not used in any successor after
    /// block 1 (block 1 terminates with Return), it is not in live_out of block 1.
    /// The liveness analysis confirms this, but elision logic is symmetric with
    /// the clean-path case — we elide both when the path is clean.
    #[test]
    fn cross_block_last_use_elides_retain_and_release() {
        // block 0: Retain(t0)    → Jump block 1
        // block 1: Release(t0)   → Return(None)
        // t0 is NOT in live_out of block 1 (last use).
        let instrs0 = vec![
            Instruction::Retain { val: Temp(0), ty: Type::Str },
        ];
        let instrs1 = vec![
            Instruction::Release { val: Temp(0), ty: Type::Str },
        ];
        let func = make_two_block_fn(FuncId(0), instrs0, instrs1);

        // Verify liveness: t0 should NOT be in live_out of block 1.
        let liveness = Liveness::compute(&func);
        let live_out_b1 = liveness.live_out.get(&BlockId(1)).cloned().unwrap_or_default();
        assert!(
            !live_out_b1.contains(&Temp(0)),
            "t0 should not be live_out of block 1 (last use)"
        );

        let mut module = make_module(func);
        elide_rc(&mut module, &HashMap::new());
        let b0 = &module.functions[0].blocks[0].instructions;
        let b1 = &module.functions[0].blocks[1].instructions;
        assert!(
            !b0.iter().any(|i| matches!(i, Instruction::Retain { .. })),
            "Retain should be elided on last-use clean path"
        );
        assert!(
            !b1.iter().any(|i| matches!(i, Instruction::Release { .. })),
            "Release should be elided on last-use clean path"
        );
    }

    // -------------------------------------------------------------------------
    // Soundness regression tests for the two RC-elision holes (fix/rc-elide-liveness)
    // -------------------------------------------------------------------------

    /// Blocks numbered in order over `t0`, run through the elision pass: what is left of its pair.
    fn pair_after_elision(blocks: Vec<(Vec<Instruction>, Terminator)>) -> (usize, usize) {
        let mut func = make_fn(FuncId(0), vec![]);
        func.blocks = blocks
            .into_iter()
            .enumerate()
            .map(|(i, (instructions, terminator))| BasicBlock {
                id: BlockId(i as u32),
                label: None,
                instructions,
                terminator,
                span: None,
                instr_spans: Vec::new(),
            })
            .collect();
        let mut module = make_module(func);
        elide_rc(&mut module, &HashMap::new());
        count_rc(&module.functions[0], Temp(0))
    }

    #[test]
    fn a_pair_is_kept_where_anything_between_takes_the_value() {
        let retain = || Instruction::Retain { val: Temp(0), ty: Type::Str };
        let release = || Instruction::Release { val: Temp(0), ty: Type::Str };
        let store = || Instruction::CellSet { cell: Temp(1), value: Temp(0), ty: Type::Str };
        let alias = || Instruction::Copy { dst: Temp(2), src: Temp(0) };
        let release_alias = || Instruction::Release { val: Temp(2), ty: Type::Str };
        let phi = |from: u32| Instruction::Phi { dst: Temp(2), ty: Type::Str, incomings: vec![(Temp(0), BlockId(from))] };
        let jump = |b: u32| Terminator::Jump(BlockId(b));
        let branch = |a: u32, b: u32| Terminator::CondJump { cond: Temp(1), then_block: BlockId(a), else_block: BlockId(b) };
        let end = || Terminator::Return(None);
        let cases: Vec<(&str, Vec<(Vec<Instruction>, Terminator)>)> = vec![
            ("a phi on the next block", vec![(vec![retain()], jump(1)), (vec![phi(0)], jump(2)), (vec![release()], end())]),
            ("a phi on the release block", vec![(vec![retain()], jump(1)), (vec![phi(0), release()], end())]),
            (
                "a phi on the retain block, along the back edge",
                vec![(vec![], jump(1)), (vec![phi(2), retain()], branch(2, 3)), (vec![], jump(1)), (vec![release()], end())],
            ),
            ("a loop body", vec![(vec![retain()], jump(1)), (vec![], branch(2, 3)), (vec![store()], jump(1)), (vec![release()], end())]),
            ("one arm", vec![(vec![retain()], branch(1, 2)), (vec![store()], jump(3)), (vec![], jump(3)), (vec![release()], end())]),
            ("the retain block's tail", vec![(vec![retain(), store()], jump(1)), (vec![release()], end())]),
            ("the release block's prefix", vec![(vec![retain()], jump(1)), (vec![store(), release()], end())]),
            (
                "an alias released in the retain block's tail",
                vec![(vec![retain(), alias(), release_alias()], jump(1)), (vec![release()], end())],
            ),
            ("an alias released before the Release", vec![(vec![retain(), alias()], jump(1)), (vec![release_alias(), release()], end())]),
        ];
        for (name, blocks) in cases {
            assert_eq!(pair_after_elision(blocks), (1, 1), "{name}");
        }
        let quiet = vec![(vec![retain()], branch(1, 2)), (vec![], jump(3)), (vec![], jump(3)), (vec![release()], end())];
        assert_eq!(pair_after_elision(quiet), (0, 0), "arms that take nothing");
    }

    /// Count remaining Retain/Release of a temp in a whole function.
    fn count_rc(func: &LinFunction, temp: Temp) -> (usize, usize) {
        let mut retains = 0;
        let mut releases = 0;
        for block in &func.blocks {
            for instr in &block.instructions {
                match instr {
                    Instruction::Retain { val, .. } if *val == temp => retains += 1,
                    Instruction::Release { val, .. } if *val == temp => releases += 1,
                    _ => {}
                }
            }
        }
        (retains, releases)
    }

    /// HOLE 1: an intervening SECOND Retain of the same temp between an outer
    /// Retain and the single Release. The temp is retained TWICE but released
    /// ONCE (net +1 — e.g. the second retain balances an escape/return that is
    /// off the modelled path). RC elision must preserve the net refcount: it may
    /// only remove a *balanced* pair, never change the net count.
    #[test]
    fn does_not_unbalance_with_intervening_same_temp_retain() {
        // Retain(t0); Copy(t1,t0); Retain(t0); Copy(t2,t0); Release(t0)
        // 2 retains, 1 release (net +1).
        let instrs = vec![
            Instruction::Retain { val: Temp(0), ty: Type::Str },
            Instruction::Copy { dst: Temp(1), src: Temp(0) },
            Instruction::Retain { val: Temp(0), ty: Type::Str },
            Instruction::Copy { dst: Temp(2), src: Temp(0) },
            Instruction::Release { val: Temp(0), ty: Type::Str },
        ];
        let mut module = make_module(make_fn(FuncId(0), instrs));
        let before = count_rc(&module.functions[0], Temp(0));
        assert_eq!(before, (2, 1), "precondition: input is net +1");
        elide_rc(&mut module, &HashMap::new());
        let (retains, releases) = count_rc(&module.functions[0], Temp(0));
        let net_before = before.0 as i64 - before.1 as i64;
        let net_after = retains as i64 - releases as i64;
        assert_eq!(
            net_after, net_before,
            "RC elision must preserve net refcount (before net {net_before}, after net {net_after}); \
             got {retains} retains, {releases} releases"
        );
    }

    /// HOLE 1 (balanced variant): Retain; Retain; Copy; Release; Release — two of
    /// each, net 0. The pass may elide pairs but must keep retains == releases.
    #[test]
    fn balanced_double_retain_adjacent_stays_balanced() {
        let instrs = vec![
            Instruction::Retain { val: Temp(0), ty: Type::Str },
            Instruction::Retain { val: Temp(0), ty: Type::Str },
            Instruction::Copy { dst: Temp(1), src: Temp(0) },
            Instruction::Release { val: Temp(0), ty: Type::Str },
            Instruction::Release { val: Temp(0), ty: Type::Str },
        ];
        let mut module = make_module(make_fn(FuncId(0), instrs));
        elide_rc(&mut module, &HashMap::new());
        let (retains, releases) = count_rc(&module.functions[0], Temp(0));
        assert_eq!(
            retains, releases,
            "retain/release counts must stay balanced (got {retains} retains, {releases} releases)"
        );
    }

    /// HOLE 3: cross-block Release that does NOT post-dominate the Retain.
    /// block0 retains t0 then CondJumps to block1 (releases t0) or block2 (does
    /// NOT release t0). Eliding the Retain against the block1 Release leaks on the
    /// block2 path. The pass must NOT elide unless the Release post-dominates the
    /// Retain — here it does not, so both must survive.
    #[test]
    fn cross_block_keeps_when_release_does_not_postdominate() {
        let block0 = BasicBlock {
            id: BlockId(0),
            label: None,
            instructions: vec![Instruction::Retain { val: Temp(0), ty: Type::Str }],
            terminator: Terminator::CondJump {
                cond: Temp(1),
                then_block: BlockId(1),
                else_block: BlockId(2),
            },
            span: None,
            instr_spans: Vec::new(),
        };
        let block1 = BasicBlock {
            id: BlockId(1),
            label: None,
            instructions: vec![Instruction::Release { val: Temp(0), ty: Type::Str }],
            terminator: Terminator::Return(None),
            span: None,
            instr_spans: Vec::new(),
        };
        let block2 = BasicBlock {
            id: BlockId(2),
            label: None,
            instructions: vec![],
            terminator: Terminator::Return(None),
            span: None,
            instr_spans: Vec::new(),
        };
        let mut temp_types = std::collections::HashMap::new();
        temp_types.insert(Temp(0), Type::Str);
        temp_types.insert(Temp(1), Type::Bool);
        let func = LinFunction {
            id: FuncId(0),
            name: None,
            params: vec![],
            is_closure: false,
            ret_ty: Type::Null,
            boxed_return: false,
            param_conventions: Vec::new(),
            ret_convention: Convention::Own,
            blocks: vec![block0, block1, block2],
            temp_types,
            temp_count: 2,
            intrinsic_slots: std::collections::HashMap::new(),
            repr: Vec::new(),
            coverage_origin: None,
            substr_fuse: std::collections::HashMap::new(),
            getset_fuse: Default::default(),
            rc_inserted: false,
            read_parent: std::collections::HashMap::new(),
            tco_exact_slots: Vec::new(),
            consumed_global_slots: Vec::new(),
            alias_boxes: Default::default(),
            borrowed_record_lists: Default::default(),
            ret_may_alias: false,
            rc_taken: Default::default(),
            never_frozen: Default::default(),
            checked_writes: Default::default(),
            interleaved_loops: Default::default(),
        };
        let mut module = make_module(func);
        elide_rc(&mut module, &HashMap::new());
        let func = &module.functions[0];
        let (retains, releases) = count_rc(func, Temp(0));
        assert_eq!(retains, 1, "Retain must be kept (release does not post-dominate)");
        assert_eq!(releases, 1, "Release must be kept (release does not post-dominate)");
    }

    /// Cross-block POSITIVE control: the Release DOES post-dominate (single
    /// successor chain), so eliding the pair is sound and must still happen.
    #[test]
    fn cross_block_elides_when_release_postdominates() {
        let instrs0 = vec![Instruction::Retain { val: Temp(0), ty: Type::Str }];
        let instrs1 = vec![Instruction::Release { val: Temp(0), ty: Type::Str }];
        let mut module = make_module(make_two_block_fn(FuncId(0), instrs0, instrs1));
        elide_rc(&mut module, &HashMap::new());
        let (retains, releases) = count_rc(&module.functions[0], Temp(0));
        assert_eq!((retains, releases), (0, 0), "clean post-dominating pair should elide");
    }

    /// Build an N-block linear chain:
    ///   block 0 → instrs0, Jump(1)
    ///   block 1 → [],       Jump(2)
    ///   ...
    ///   block N-1 → instrsN, Return
    fn make_linear_chain_fn(
        id: FuncId,
        instrs_first: Vec<Instruction>,
        depth: usize,
        instrs_last: Vec<Instruction>,
    ) -> LinFunction {
        let mut blocks = Vec::new();
        let total = depth + 2; // first + `depth` intermediates + last
        for i in 0..total {
            let instructions = if i == 0 {
                instrs_first.clone()
            } else if i == total - 1 {
                instrs_last.clone()
            } else {
                vec![]
            };
            let terminator = if i + 1 < total {
                Terminator::Jump(BlockId((i + 1) as u32))
            } else {
                Terminator::Return(None)
            };
            blocks.push(BasicBlock {
                id: BlockId(i as u32),
                label: None,
                instructions,
                terminator,
                span: None,
                instr_spans: Vec::new(),
            });
        }
        let mut temp_types = std::collections::HashMap::new();
        temp_types.insert(Temp(0), Type::Str);
        LinFunction {
            id,
            name: None,
            params: vec![],
            is_closure: false,
            ret_ty: Type::Null,
            boxed_return: false,
            param_conventions: Vec::new(),
            ret_convention: Convention::Own,
            blocks,
            temp_types,
            temp_count: 1,
            intrinsic_slots: std::collections::HashMap::new(),
            repr: Vec::new(),
            coverage_origin: None,
            substr_fuse: std::collections::HashMap::new(),
            getset_fuse: Default::default(),
            rc_inserted: false,
            read_parent: std::collections::HashMap::new(),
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

    /// Retain in block 0, Release in block 11 (10 clean intermediate blocks).
    /// Old BFS_BLOCK_LIMIT=8 would stop before reaching the Release; the
    /// post-dominator chain walk finds it because the chain post-dominates.
    #[test]
    fn deep_idom_chain_elides_beyond_old_bfs_limit() {
        let instrs_first = vec![Instruction::Retain { val: Temp(0), ty: Type::Str }];
        let instrs_last = vec![Instruction::Release { val: Temp(0), ty: Type::Str }];
        // 10 intermediate clean blocks → release is 11 idom hops away
        let func = make_linear_chain_fn(FuncId(0), instrs_first, 10, instrs_last);
        let mut module = make_module(func);
        elide_rc(&mut module, &HashMap::new());
        let (retains, releases) = count_rc(&module.functions[0], Temp(0));
        assert_eq!(
            (retains, releases),
            (0, 0),
            "deep idom chain (>8 blocks) should still elide"
        );
    }

    /// Retain in block 0, interference in block 5 (a call), Release in block 11.
    /// The idom chain walk stops at the interference block; both must be kept.
    #[test]
    fn deep_idom_chain_stops_at_interference() {
        // Build a 12-block chain manually: Retain at 0, Call at block 5, Release at 11.
        let total = 12usize;
        let mut blocks = Vec::new();
        for i in 0..total {
            let instructions = match i {
                0 => vec![Instruction::Retain { val: Temp(0), ty: Type::Str }],
                5 => vec![Instruction::Call {
                    dst: Temp(0), // reuse slot (won't matter, path is blocked)
                    callee: CallTarget::Named("side_effect".into()),
                    args: vec![],
                    ret_ty: Type::Null,
                }],
                11 => vec![Instruction::Release { val: Temp(0), ty: Type::Str }],
                _ => vec![],
            };
            let terminator = if i + 1 < total {
                Terminator::Jump(BlockId((i + 1) as u32))
            } else {
                Terminator::Return(None)
            };
            blocks.push(BasicBlock {
                id: BlockId(i as u32),
                label: None,
                instructions,
                terminator,
                span: None,
                instr_spans: Vec::new(),
            });
        }
        let mut temp_types = std::collections::HashMap::new();
        temp_types.insert(Temp(0), Type::Str);
        let func = LinFunction {
            id: FuncId(0),
            name: None,
            params: vec![],
            is_closure: false,
            ret_ty: Type::Null,
            boxed_return: false,
            param_conventions: Vec::new(),
            ret_convention: Convention::Own,
            blocks,
            temp_types,
            temp_count: 1,
            intrinsic_slots: std::collections::HashMap::new(),
            repr: Vec::new(),
            coverage_origin: None,
            substr_fuse: std::collections::HashMap::new(),
            getset_fuse: Default::default(),
            rc_inserted: false,
            read_parent: std::collections::HashMap::new(),
            tco_exact_slots: Vec::new(),
            consumed_global_slots: Vec::new(),
            alias_boxes: Default::default(),
            borrowed_record_lists: Default::default(),
            ret_may_alias: false,
            rc_taken: Default::default(),
            never_frozen: Default::default(),
            checked_writes: Default::default(),
            interleaved_loops: Default::default(),
        };
        let mut module = make_module(func);
        elide_rc(&mut module, &HashMap::new());
        let (retains, releases) = count_rc(&module.functions[0], Temp(0));
        assert_eq!(retains, 1, "Retain must be kept (interference in intermediate block)");
        assert_eq!(releases, 1, "Release must be kept (interference in intermediate block)");
    }

    // -------------------------------------------------------------------------
    // CloneBox-read elision tests
    // -------------------------------------------------------------------------

    /// Count CloneBox instructions in a function (for a specific dst temp).
    fn count_clonebox(func: &LinFunction, dst: Temp) -> usize {
        func.blocks.iter().flat_map(|b| &b.instructions).filter(|i| {
            matches!(i, Instruction::CloneBox { dst: d, .. } if *d == dst)
        }).count()
    }

    /// Count Release instructions for a specific temp in a function.
    fn count_release(func: &LinFunction, temp: Temp) -> usize {
        func.blocks.iter().flat_map(|b| &b.instructions).filter(|i| {
            matches!(i, Instruction::Release { val, .. } if *val == temp)
        }).count()
    }

    /// Returns true if any instruction in the function uses `new_temp` in a Borrow position
    /// where `old_temp` was used before elision.
    fn any_uses_of(func: &LinFunction, temp: Temp) -> bool {
        func.blocks.iter().flat_map(|b| &b.instructions).any(|i| {
            let (uses, _) = crate::liveness::instr_use_def(i);
            uses.contains(&temp)
        })
    }

    /// Build a helper function with a union type for the dst temp.
    fn make_clonebox_fn(id: FuncId, instrs: Vec<Instruction>) -> LinFunction {
        // Temp(0) = src (borrowed map-get result, e.g. Union type)
        // Temp(1) = dst (CloneBox output)
        // Temp(2) = scratch result of intrinsic
        let union_ty = Type::Union(vec![Type::Int32, Type::Null]);
        let mut temp_types = std::collections::HashMap::new();
        temp_types.insert(Temp(0), union_ty.clone());
        temp_types.insert(Temp(1), union_ty.clone());
        temp_types.insert(Temp(2), Type::Int32);
        let block = BasicBlock {
            id: BlockId(0),
            label: None,
            instructions: instrs,
            terminator: Terminator::Return(None),
            span: None,
            instr_spans: Vec::new(),
        };
        LinFunction {
            id,
            name: None,
            params: vec![],
            is_closure: false,
            ret_ty: Type::Null,
            boxed_return: false,
            param_conventions: Vec::new(),
            ret_convention: Convention::Own,
            blocks: vec![block],
            temp_types,
            temp_count: 3,
            intrinsic_slots: std::collections::HashMap::new(),
            repr: Vec::new(),
            coverage_origin: None,
            substr_fuse: std::collections::HashMap::new(),
            getset_fuse: Default::default(),
            rc_inserted: false,
            read_parent: std::collections::HashMap::new(),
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

    fn make_clonebox_two_block_fn(
        id: FuncId,
        instrs0: Vec<Instruction>,
        instrs1: Vec<Instruction>,
    ) -> LinFunction {
        let union_ty = Type::Union(vec![Type::Int32, Type::Null]);
        let mut temp_types = std::collections::HashMap::new();
        temp_types.insert(Temp(0), union_ty.clone());
        temp_types.insert(Temp(1), union_ty.clone());
        temp_types.insert(Temp(2), Type::Int32);
        let block0 = BasicBlock {
            id: BlockId(0),
            label: None,
            instructions: instrs0,
            terminator: Terminator::Jump(BlockId(1)),
            span: None,
            instr_spans: Vec::new(),
        };
        let block1 = BasicBlock {
            id: BlockId(1),
            label: None,
            instructions: instrs1,
            terminator: Terminator::Return(None),
            span: None,
            instr_spans: Vec::new(),
        };
        LinFunction {
            id,
            name: None,
            params: vec![],
            is_closure: false,
            ret_ty: Type::Null,
            boxed_return: false,
            param_conventions: Vec::new(),
            ret_convention: Convention::Own,
            blocks: vec![block0, block1],
            temp_types,
            temp_count: 3,
            intrinsic_slots: std::collections::HashMap::new(),
            repr: Vec::new(),
            coverage_origin: None,
            substr_fuse: std::collections::HashMap::new(),
            getset_fuse: Default::default(),
            rc_inserted: false,
            read_parent: std::collections::HashMap::new(),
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

    /// Positive: CloneBox(dst, src) + UnboxInt32(dst) [Borrow] + Release(dst) in one block.
    /// All uses are Borrow-convention → elide CloneBox and Release, substitute dst→src.
    #[test]
    fn clonebox_same_block_borrow_use_elided() {
        let union_ty = Type::Union(vec![Type::Int32, Type::Null]);
        let instrs = vec![
            Instruction::CloneBox { dst: Temp(1), src: Temp(0), ty: union_ty.clone() },
            Instruction::CallIntrinsic {
                dst: Temp(2),
                intrinsic: Intrinsic::UnboxInt32,
                args: vec![Temp(1)],
                ret_ty: Type::Int32,
            },
            Instruction::Release { val: Temp(1), ty: union_ty.clone() },
        ];
        let mut module = make_module(make_clonebox_fn(FuncId(0), instrs));
        elide_rc(&mut module, &HashMap::new());
        let func = &module.functions[0];
        assert_eq!(count_clonebox(func, Temp(1)), 0, "CloneBox should be elided");
        assert_eq!(count_release(func, Temp(1)), 0, "Release(dst) should be elided");
        // The UnboxInt32 call should now reference Temp(0) (src), not Temp(1) (dst).
        let uses_dst = any_uses_of(func, Temp(1));
        assert!(!uses_dst, "No instruction should reference dst after elision");
    }

    /// Positive: CloneBox in block 0, Borrow use (UnboxInt32) in block 0,
    /// Release in block 1 (the direct successor = post-dominator).
    /// Cross-block elision should fire.
    #[test]
    fn clonebox_cross_block_borrow_use_elided() {
        let union_ty = Type::Union(vec![Type::Int32, Type::Null]);
        let instrs0 = vec![
            Instruction::CloneBox { dst: Temp(1), src: Temp(0), ty: union_ty.clone() },
            Instruction::CallIntrinsic {
                dst: Temp(2),
                intrinsic: Intrinsic::UnboxInt32,
                args: vec![Temp(1)],
                ret_ty: Type::Int32,
            },
        ];
        let instrs1 = vec![
            Instruction::Release { val: Temp(1), ty: union_ty.clone() },
        ];
        let mut module = make_module(make_clonebox_two_block_fn(FuncId(0), instrs0, instrs1));
        elide_rc(&mut module, &HashMap::new());
        let func = &module.functions[0];
        assert_eq!(count_clonebox(func, Temp(1)), 0, "CloneBox should be elided (cross-block)");
        assert_eq!(count_release(func, Temp(1)), 0, "Release(dst) should be elided (cross-block)");
        let uses_dst = any_uses_of(func, Temp(1));
        assert!(!uses_dst, "No instruction should reference dst after elision");
    }

    /// Negative: CloneBox + CallTarget::Named call passing dst (unknown convention = Own).
    /// Must NOT elide: the call transfers ownership of dst.
    #[test]
    fn clonebox_kept_when_own_use() {
        let union_ty = Type::Union(vec![Type::Int32, Type::Null]);
        let instrs = vec![
            Instruction::CloneBox { dst: Temp(1), src: Temp(0), ty: union_ty.clone() },
            // Named call = unknown convention = Own for all args → interference
            Instruction::Call {
                dst: Temp(2),
                callee: CallTarget::Named("some_fn".into()),
                args: vec![Temp(1)],
                ret_ty: Type::Null,
            },
            Instruction::Release { val: Temp(1), ty: union_ty.clone() },
        ];
        let mut module = make_module(make_clonebox_fn(FuncId(0), instrs));
        elide_rc(&mut module, &HashMap::new());
        let func = &module.functions[0];
        assert_eq!(count_clonebox(func, Temp(1)), 1, "CloneBox must be kept (Own use)");
        assert_eq!(count_release(func, Temp(1)), 1, "Release must be kept (Own use)");
    }

    // -------------------------------------------------------------------------
    // named_conv_map — Named call Borrow-convention elision tests
    // -------------------------------------------------------------------------

    /// Positive: Retain(t0) + Named call where t0 is passed as a Borrow-convention
    /// arg + Release(t0) in the same block.  With a non-empty named_conv_map recording
    /// Borrow for position 0, the Named call is NOT interference → pair elided.
    #[test]
    fn named_borrow_call_elides_retain_release() {
        // named_conv_map: "borrow_fn" param 0 = Borrow.
        let mut named_conv_map = HashMap::new();
        named_conv_map.insert("borrow_fn".to_string(), vec![Convention::Borrow]);

        let instrs = vec![
            Instruction::Retain { val: Temp(0), ty: Type::Str },
            Instruction::Call {
                dst: Temp(1),
                callee: CallTarget::Named("borrow_fn".into()),
                args: vec![Temp(0)],
                ret_ty: Type::Null,
            },
            Instruction::Release { val: Temp(0), ty: Type::Str },
        ];
        let mut module = make_module(make_fn(FuncId(0), instrs));
        elide_rc(&mut module, &named_conv_map);
        let remaining = &module.functions[0].blocks[0].instructions;
        assert!(
            !remaining.iter().any(|i| matches!(i, Instruction::Retain { .. })),
            "Retain should be elided: call is Borrow-convention (not interference)"
        );
        assert!(
            !remaining.iter().any(|i| matches!(i, Instruction::Release { .. })),
            "Release should be elided: call is Borrow-convention (not interference)"
        );
    }

    /// Negative: same as above but the named_conv_map records Own for position 0.
    /// The call escapes t0 → NOT safe to elide.
    #[test]
    fn named_own_call_keeps_retain_release() {
        let mut named_conv_map = HashMap::new();
        named_conv_map.insert("own_fn".to_string(), vec![Convention::Own]);

        let instrs = vec![
            Instruction::Retain { val: Temp(0), ty: Type::Str },
            Instruction::Call {
                dst: Temp(1),
                callee: CallTarget::Named("own_fn".into()),
                args: vec![Temp(0)],
                ret_ty: Type::Null,
            },
            Instruction::Release { val: Temp(0), ty: Type::Str },
        ];
        let mut module = make_module(make_fn(FuncId(0), instrs));
        elide_rc(&mut module, &named_conv_map);
        let remaining = &module.functions[0].blocks[0].instructions;
        assert!(
            remaining.iter().any(|i| matches!(i, Instruction::Retain { .. })),
            "Retain must be kept: call is Own-convention (interference)"
        );
        assert!(
            remaining.iter().any(|i| matches!(i, Instruction::Release { .. })),
            "Release must be kept: call is Own-convention (interference)"
        );
    }

    /// Negative: Named call where position 0 is Borrow but t0 appears at position 1
    /// (which is Own by default/absence).  The call escapes t0 at pos 1 → keep both.
    #[test]
    fn named_borrow_at_wrong_position_keeps_retain_release() {
        // Conventions: pos 0 = Borrow, pos 1 = Own (absence → Own).
        let mut named_conv_map = HashMap::new();
        named_conv_map.insert("mixed_fn".to_string(), vec![Convention::Borrow]);

        let instrs = vec![
            Instruction::Retain { val: Temp(0), ty: Type::Str },
            Instruction::Call {
                dst: Temp(2),
                callee: CallTarget::Named("mixed_fn".into()),
                // t0 at position 1 (which has no Borrow entry) — should be Own
                args: vec![Temp(1), Temp(0)],
                ret_ty: Type::Null,
            },
            Instruction::Release { val: Temp(0), ty: Type::Str },
        ];
        let mut module = make_module(make_fn(FuncId(0), instrs));
        elide_rc(&mut module, &named_conv_map);
        let remaining = &module.functions[0].blocks[0].instructions;
        assert!(
            remaining.iter().any(|i| matches!(i, Instruction::Retain { .. })),
            "Retain must be kept: t0 at Own position 1"
        );
        assert!(
            remaining.iter().any(|i| matches!(i, Instruction::Release { .. })),
            "Release must be kept: t0 at Own position 1"
        );
    }

    // -------------------------------------------------------------------------
    // path_all_borrow — cross-block loop body elision (temp still live after release)
    // -------------------------------------------------------------------------

    /// Positive: Retain in block 0, Named Borrow-call in block 1, Release in block 1.
    /// t0 is still live after the Release (it is live_out of block 1, because block 2
    /// uses it).  Without path_all_borrow, liveness gate would block elision.  With
    /// path_all_borrow the pair is provably a no-op and must be elided.
    #[test]
    fn cross_block_path_all_borrow_elides_despite_temp_live_after_release() {
        // Build:
        //   block 0: Retain(t0)          → Jump(1)
        //   block 1: Call(t1, borrow_fn, [t0]); Release(t0)  → Jump(2)
        //   block 2: Copy(t2, t0)        → Return
        // t0 is live_out of block 1 (used in block 2) so last_use=false.
        // But path is fully clean (only Borrow call), so path_all_borrow fires.
        let mut named_conv_map = HashMap::new();
        named_conv_map.insert("borrow_fn".to_string(), vec![Convention::Borrow]);

        let block0 = BasicBlock {
            id: BlockId(0),
            label: None,
            instructions: vec![Instruction::Retain { val: Temp(0), ty: Type::Str }],
            terminator: Terminator::Jump(BlockId(1)),
            span: None,
            instr_spans: Vec::new(),
        };
        let block1 = BasicBlock {
            id: BlockId(1),
            label: None,
            instructions: vec![
                Instruction::Call {
                    dst: Temp(1),
                    callee: CallTarget::Named("borrow_fn".into()),
                    args: vec![Temp(0)],
                    ret_ty: Type::Null,
                },
                Instruction::Release { val: Temp(0), ty: Type::Str },
            ],
            terminator: Terminator::Jump(BlockId(2)),
            span: None,
            instr_spans: Vec::new(),
        };
        let block2 = BasicBlock {
            id: BlockId(2),
            label: None,
            instructions: vec![Instruction::Copy { dst: Temp(2), src: Temp(0) }],
            terminator: Terminator::Return(None),
            span: None,
            instr_spans: Vec::new(),
        };
        let mut temp_types = std::collections::HashMap::new();
        temp_types.insert(Temp(0), Type::Str);
        temp_types.insert(Temp(1), Type::Null);
        temp_types.insert(Temp(2), Type::Str);
        let func = LinFunction {
            id: FuncId(0),
            name: None,
            params: vec![],
            is_closure: false,
            ret_ty: Type::Null,
            boxed_return: false,
            param_conventions: Vec::new(),
            ret_convention: Convention::Own,
            blocks: vec![block0, block1, block2],
            temp_types,
            temp_count: 3,
            intrinsic_slots: std::collections::HashMap::new(),
            repr: Vec::new(),
            coverage_origin: None,
            substr_fuse: std::collections::HashMap::new(),
            getset_fuse: Default::default(),
            rc_inserted: false,
            read_parent: std::collections::HashMap::new(),
            tco_exact_slots: Vec::new(),
            consumed_global_slots: Vec::new(),
            alias_boxes: Default::default(),
            borrowed_record_lists: Default::default(),
            ret_may_alias: false,
            rc_taken: Default::default(),
            never_frozen: Default::default(),
            checked_writes: Default::default(),
            interleaved_loops: Default::default(),
        };

        // Verify that t0 IS live_out of block 1 (the liveness gate would block without
        // path_all_borrow).
        let liveness = Liveness::compute(&func);
        let live_out_b1 = liveness.live_out.get(&BlockId(1)).cloned().unwrap_or_default();
        assert!(
            live_out_b1.contains(&Temp(0)),
            "precondition: t0 must be live_out of block 1 so this tests the path_all_borrow bypass"
        );

        let mut module = make_module(func);
        elide_rc(&mut module, &named_conv_map);
        let (retains, releases) = count_rc(&module.functions[0], Temp(0));
        assert_eq!(retains, 0, "Retain should be elided via path_all_borrow (whole path is Borrow-only)");
        assert_eq!(releases, 0, "Release should be elided via path_all_borrow (whole path is Borrow-only)");
    }

    /// Negative: same shape as above but the named_conv_map records Own for "own_fn",
    /// so the path is NOT clean.  path_all_borrow must NOT fire; pair kept.
    #[test]
    fn cross_block_path_all_borrow_kept_when_path_has_own_call() {
        let mut named_conv_map = HashMap::new();
        named_conv_map.insert("own_fn".to_string(), vec![Convention::Own]);

        let block0 = BasicBlock {
            id: BlockId(0),
            label: None,
            instructions: vec![Instruction::Retain { val: Temp(0), ty: Type::Str }],
            terminator: Terminator::Jump(BlockId(1)),
            span: None,
            instr_spans: Vec::new(),
        };
        let block1 = BasicBlock {
            id: BlockId(1),
            label: None,
            instructions: vec![
                Instruction::Call {
                    dst: Temp(1),
                    callee: CallTarget::Named("own_fn".into()),
                    args: vec![Temp(0)],
                    ret_ty: Type::Null,
                },
                Instruction::Release { val: Temp(0), ty: Type::Str },
            ],
            terminator: Terminator::Jump(BlockId(2)),
            span: None,
            instr_spans: Vec::new(),
        };
        let block2 = BasicBlock {
            id: BlockId(2),
            label: None,
            instructions: vec![Instruction::Copy { dst: Temp(2), src: Temp(0) }],
            terminator: Terminator::Return(None),
            span: None,
            instr_spans: Vec::new(),
        };
        let mut temp_types = std::collections::HashMap::new();
        temp_types.insert(Temp(0), Type::Str);
        temp_types.insert(Temp(1), Type::Null);
        temp_types.insert(Temp(2), Type::Str);
        let func = LinFunction {
            id: FuncId(0),
            name: None,
            params: vec![],
            is_closure: false,
            ret_ty: Type::Null,
            boxed_return: false,
            param_conventions: Vec::new(),
            ret_convention: Convention::Own,
            blocks: vec![block0, block1, block2],
            temp_types,
            temp_count: 3,
            intrinsic_slots: std::collections::HashMap::new(),
            repr: Vec::new(),
            coverage_origin: None,
            substr_fuse: std::collections::HashMap::new(),
            getset_fuse: Default::default(),
            rc_inserted: false,
            read_parent: std::collections::HashMap::new(),
            tco_exact_slots: Vec::new(),
            consumed_global_slots: Vec::new(),
            alias_boxes: Default::default(),
            borrowed_record_lists: Default::default(),
            ret_may_alias: false,
            rc_taken: Default::default(),
            never_frozen: Default::default(),
            checked_writes: Default::default(),
            interleaved_loops: Default::default(),
        };
        let mut module = make_module(func);
        elide_rc(&mut module, &named_conv_map);
        let (retains, releases) = count_rc(&module.functions[0], Temp(0));
        assert_eq!(retains, 1, "Retain must be kept: Own call taints the path");
        assert_eq!(releases, 1, "Release must be kept: Own call taints the path");
    }

    /// Negative: CloneBox where the type is NOT a union (e.g. plain Str).
    /// The pass only targets union-typed boxes; non-union CloneBox degrades to Retain
    /// and is handled by the Retain/Release pass, not this one. Confirm no elision here.
    #[test]
    fn clonebox_non_union_type_not_elided_by_clonebox_pass() {
        // Use Type::Str — NOT a union type per is_union_clonebox_ty.
        let instrs = vec![
            Instruction::CloneBox { dst: Temp(1), src: Temp(0), ty: Type::Str },
            Instruction::Copy { dst: Temp(2), src: Temp(1) },
            Instruction::Release { val: Temp(1), ty: Type::Str },
        ];
        // For this test we only check that elide_clonebox_reads_fn itself doesn't fire.
        // The Retain/Release pass may or may not convert a non-union CloneBox — that is not
        // what we're testing here.
        let conv_map = HashMap::new();
        let named_conv_map = HashMap::new();
        let mut func = make_clonebox_fn(FuncId(0), instrs);
        let postdom = PostDom::compute(&func);
        elide_clonebox_reads_fn(&mut func, &postdom, &OnceCell::new(), &conv_map, &named_conv_map);
        // The CloneBox (Str-typed) must survive the CloneBox-read pass.
        assert_eq!(count_clonebox(&func, Temp(1)), 1, "Non-union CloneBox must not be touched by clonebox-read pass");
    }

    /// Review of #335 (7), default path: the clone of a mutable module slot's value is not elided across a
    /// call that may run user code (the call can assign the slot and free the value the read points at).
    #[test]
    fn clonebox_of_a_mutable_global_is_kept_across_a_call() {
        let union_ty = Type::Union(vec![Type::Int32, Type::Null]);
        for (immutable, kept) in [(false, 1), (true, 0)] {
            let instrs = vec![
                Instruction::GlobalValGet { dst: Temp(0), slot: 3, ty: union_ty.clone(), immutable },
                Instruction::CloneBox { dst: Temp(1), src: Temp(0), ty: union_ty.clone() },
                Instruction::Call { dst: Temp(2), callee: CallTarget::Direct(FuncId(9)), args: vec![], ret_ty: Type::Int32 },
                Instruction::CallIntrinsic { dst: Temp(2), intrinsic: Intrinsic::UnboxInt32, args: vec![Temp(1)], ret_ty: Type::Int32 },
                Instruction::Release { val: Temp(1), ty: union_ty.clone() },
            ];
            let mut module = make_module(make_clonebox_fn(FuncId(0), instrs));
            elide_rc(&mut module, &HashMap::new());
            assert_eq!(count_clonebox(&module.functions[0], Temp(1)), kept, "immutable={immutable}");
        }
    }

    /// Review of #335 (4): under the insertion pass a write through an alias of the read's container whose
    /// static type differs (an identity `Coerce`) still invalidates the elided clone.
    #[test]
    fn a_write_through_a_differently_typed_alias_of_the_container_blocks_the_clone_elision() {
        let union_ty = Type::Union(vec![Type::Int32, Type::Null]);
        let rec = Type::object(std::iter::once(("a".to_string(), union_ty.clone())).collect());
        let rec2 = Type::object([("a".to_string(), union_ty.clone()), ("b".to_string(), Type::Int32)].into_iter().collect());
        let instrs = vec![
            Instruction::FieldGet { dst: Temp(0), object: Temp(5), field: "a".into(), obj_ty: rec.clone(), result_ty: union_ty.clone() },
            Instruction::CloneBox { dst: Temp(1), src: Temp(0), ty: union_ty.clone() },
            Instruction::Bind { dst: Temp(6), src: Temp(5), ty: rec2.clone() },
            Instruction::FieldSet { object: Temp(6), field: "a".into(), value: Temp(7), obj_ty: rec2.clone(), val_ty: union_ty.clone() },
            Instruction::CallIntrinsic { dst: Temp(2), intrinsic: Intrinsic::UnboxInt32, args: vec![Temp(1)], ret_ty: Type::Int32 },
            Instruction::Release { val: Temp(1), ty: union_ty.clone() },
        ];
        let mut f = make_clonebox_fn(FuncId(0), instrs);
        f.temp_types.insert(Temp(5), rec.clone());
        f.temp_types.insert(Temp(6), rec2);
        f.temp_types.insert(Temp(7), union_ty);
        f.rc_inserted = true;
        f.read_parent.insert(Temp(0), Temp(5));
        let mut module = make_module(f);
        elide_rc(&mut module, &HashMap::new());
        assert_eq!(count_clonebox(&module.functions[0], Temp(1)), 1);
    }

    /// The precision of the rule above: a call that cannot reach an assignment of the slot keeps the
    /// elision (this is what keeps `dijkstra`'s `adj[i]` reads free of a clone), one that can does not.
    #[test]
    fn clonebox_of_a_mutable_global_is_elided_across_calls_that_cannot_assign_it() {
        let union_ty = Type::Union(vec![Type::Int32, Type::Null]);
        let slot = 3usize;
        // function 1 assigns the slot, function 2 does not; function 3 reaches function 1 through a call
        let writer = |id: u32, callee: Option<u32>| {
            let mut f = make_clonebox_fn(FuncId(id), vec![]);
            f.temp_types.insert(Temp(5), union_ty.clone());
            f.blocks[0].instructions = match callee {
                None => vec![Instruction::GlobalValSet { slot, value: Temp(5), ty: union_ty.clone(), immutable: false }],
                Some(c) => vec![Instruction::Call { dst: Temp(6), callee: CallTarget::Direct(FuncId(c)), args: vec![], ret_ty: Type::Null }],
            };
            f
        };
        let neutral = make_clonebox_fn(FuncId(2), vec![]);
        let reader = |callee: CallTarget, extra: Vec<Instruction>| {
            let mut instrs = vec![
                Instruction::GlobalValGet { dst: Temp(0), slot, ty: union_ty.clone(), immutable: false },
                Instruction::CloneBox { dst: Temp(1), src: Temp(0), ty: union_ty.clone() },
                Instruction::Call { dst: Temp(3), callee, args: vec![], ret_ty: Type::Null },
                Instruction::CallIntrinsic { dst: Temp(2), intrinsic: Intrinsic::UnboxInt32, args: vec![Temp(1)], ret_ty: Type::Int32 },
                Instruction::Release { val: Temp(1), ty: union_ty.clone() },
            ];
            instrs.extend(extra);
            let mut f = make_clonebox_fn(FuncId(0), instrs);
            f.temp_types.insert(Temp(3), Type::Null);
            f
        };
        let kept = |reader: LinFunction, others: Vec<LinFunction>| {
            let mut functions = vec![reader];
            functions.extend(others);
            let mut module = LinModule { functions, global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
            elide_rc(&mut module, &HashMap::new());
            count_clonebox(&module.functions[0], Temp(1))
        };
        // a callee that never reaches an assignment: elided
        assert_eq!(kept(reader(CallTarget::Direct(FuncId(2)), vec![]), vec![writer(1, None), neutral.clone()]), 0);
        // a callee that assigns the slot, or reaches one that does: kept
        assert_eq!(kept(reader(CallTarget::Direct(FuncId(1)), vec![]), vec![writer(1, None), neutral.clone()]), 1);
        assert_eq!(kept(reader(CallTarget::Direct(FuncId(3)), vec![]), vec![writer(1, None), neutral.clone(), writer(3, Some(1))]), 1);
        // an indirect call runs any closure, but only matters once a closure that assigns the slot exists
        let mut maker = make_clonebox_fn(FuncId(4), vec![Instruction::MakeClosure { dst: Temp(7), func: FuncId(1), captures: vec![], capture_kinds: vec![], ret_ty: Type::Null, thread_bound: false }]);
        maker.temp_types.insert(Temp(7), Type::Null);
        let indirect = |cl: bool| {
            let mut others = vec![writer(1, None), neutral.clone()];
            if cl {
                others.push(maker.clone());
            }
            let mut r = reader(CallTarget::Indirect(Temp(8)), vec![]);
            r.temp_types.insert(Temp(8), Type::Null);
            kept(r, others)
        };
        assert_eq!(indirect(false), 0);
        assert_eq!(indirect(true), 1);
    }

    fn slot_module(read_instrs: Vec<Instruction>, with_writer_closure: bool) -> LinModule {
        let union_ty = Type::Union(vec![Type::Int32, Type::Null]);
        let mut reader = make_clonebox_fn(FuncId(0), read_instrs);
        reader.temp_types.insert(Temp(3), Type::Null);
        reader.temp_types.insert(Temp(4), union_ty.clone());
        let mut writer = make_clonebox_fn(FuncId(1), vec![Instruction::GlobalValSet { slot: 3, value: Temp(5), ty: union_ty.clone(), immutable: false }]);
        writer.temp_types.insert(Temp(5), union_ty);
        let mut functions = vec![reader, writer];
        if with_writer_closure {
            let mut maker = make_clonebox_fn(FuncId(4), vec![Instruction::MakeClosure { dst: Temp(7), func: FuncId(1), captures: vec![], capture_kinds: vec![], ret_ty: Type::Null, thread_bound: false }]);
            maker.temp_types.insert(Temp(7), Type::Null);
            functions.push(maker);
        }
        LinModule { functions, global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() }
    }

    fn clone_read(callee: CallTarget, via_alias: bool) -> Vec<Instruction> {
        let union_ty = Type::Union(vec![Type::Int32, Type::Null]);
        let mut v = vec![Instruction::GlobalValGet { dst: Temp(0), slot: 3, ty: union_ty.clone(), immutable: false }];
        let src = if via_alias {
            v.push(Instruction::Copy { dst: Temp(4), src: Temp(0) });
            Temp(4)
        } else {
            Temp(0)
        };
        v.extend([
            Instruction::CloneBox { dst: Temp(1), src, ty: union_ty.clone() },
            Instruction::Call { dst: Temp(3), callee, args: vec![], ret_ty: Type::Null },
            Instruction::CallIntrinsic { dst: Temp(2), intrinsic: Intrinsic::UnboxInt32, args: vec![Temp(1)], ret_ty: Type::Int32 },
            Instruction::Release { val: Temp(1), ty: union_ty },
        ]);
        v
    }

    /// Review of #336 (1): an imported function (a `Named` call with no code argument) may run a closure it
    /// stored earlier, so once a closure that assigns the slot exists it is a write; the runtime's own `lin_*`
    /// symbols and a module with no such closure are not.
    #[test]
    fn an_imported_call_may_run_a_stored_closure_that_assigns_the_slot() {
        let imported = || CallTarget::Named("lib_fire".into());
        for (closure, kept) in [(false, 0), (true, 1)] {
            let mut m = slot_module(clone_read(imported(), false), closure);
            // the slot is assigned in this module (function 1), so it is local
            elide_rc(&mut m, &HashMap::new());
            assert_eq!(count_clonebox(&m.functions[0], Temp(1)), kept, "closure={closure}");
        }
        let mut m = slot_module(clone_read(CallTarget::Named("lin_string_length".into()), false), true);
        elide_rc(&mut m, &HashMap::new());
        assert_eq!(count_clonebox(&m.functions[0], Temp(1)), 0, "a runtime symbol is not a write");
    }

    /// Review of #336 (2): a `Copy` between the read and the clone does not hide the slot read.
    #[test]
    fn an_alias_of_a_mutable_slot_read_is_still_a_slot_read() {
        let mut m = slot_module(clone_read(CallTarget::Direct(FuncId(1)), true), false);
        elide_rc(&mut m, &HashMap::new());
        assert_eq!(count_clonebox(&m.functions[0], Temp(1)), 1);
    }

    /// Review of #336 (3): the retain/release pair of the owning read of a plain refcounted mutable global
    /// is kept across a call that assigns it.
    #[test]
    fn a_retain_release_pair_around_a_mutable_global_read_is_kept_across_an_assigning_call() {
        for (callee, kept) in [(FuncId(1), 1), (FuncId(2), 0)] {
            let mut reader = make_clonebox_fn(
                FuncId(0),
                vec![
                    Instruction::GlobalValGet { dst: Temp(0), slot: 3, ty: Type::Str, immutable: false },
                    Instruction::Retain { val: Temp(0), ty: Type::Str },
                    Instruction::Call { dst: Temp(3), callee: CallTarget::Direct(callee), args: vec![], ret_ty: Type::Null },
                    Instruction::CallIntrinsic { dst: Temp(2), intrinsic: Intrinsic::StringLength, args: vec![Temp(0)], ret_ty: Type::Int32 },
                    Instruction::Release { val: Temp(0), ty: Type::Str },
                ],
            );
            reader.temp_types.insert(Temp(0), Type::Str);
            reader.temp_types.insert(Temp(3), Type::Null);
            let mut writer = make_clonebox_fn(FuncId(1), vec![Instruction::GlobalValSet { slot: 3, value: Temp(5), ty: Type::Str, immutable: false }]);
            writer.temp_types.insert(Temp(5), Type::Str);
            let neutral = make_clonebox_fn(FuncId(2), vec![]);
            let mut m = LinModule { functions: vec![reader, writer, neutral], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
            elide_rc(&mut m, &HashMap::new());
            let retains = m.functions[0].blocks[0].instructions.iter().filter(|i| matches!(i, Instruction::Retain { .. })).count();
            assert_eq!(retains, kept, "callee {callee:?}");
        }
    }

    /// Stage 9c: under the insertion pass a write into the read's container AFTER the clone's last real read
    /// does not block the elision (`val cur = m[k]; ... m[k] = cur + 1`); the clone's own Release is not a read.
    /// A write BEFORE the last read still does.
    #[test]
    fn a_write_after_the_last_read_of_the_clone_does_not_block_its_elision() {
        let union_ty = Type::Union(vec![Type::Int32, Type::Null]);
        let rec = Type::object(std::iter::once(("a".to_string(), union_ty.clone())).collect());
        for (write_first, elided) in [(false, true), (true, false)] {
            let read = Instruction::CallIntrinsic { dst: Temp(2), intrinsic: Intrinsic::UnboxInt32, args: vec![Temp(1)], ret_ty: Type::Int32 };
            let write = Instruction::FieldSet { object: Temp(5), field: "a".into(), value: Temp(7), obj_ty: rec.clone(), val_ty: union_ty.clone() };
            let mut instrs = vec![
                Instruction::FieldGet { dst: Temp(0), object: Temp(5), field: "a".into(), obj_ty: rec.clone(), result_ty: union_ty.clone() },
                Instruction::CloneBox { dst: Temp(1), src: Temp(0), ty: union_ty.clone() },
            ];
            if write_first {
                instrs.extend([write, read]);
            } else {
                instrs.extend([read, write]);
            }
            instrs.push(Instruction::Release { val: Temp(1), ty: union_ty.clone() });
            let mut f = make_clonebox_fn(FuncId(0), instrs);
            f.temp_types.insert(Temp(5), rec.clone());
            f.temp_types.insert(Temp(7), union_ty.clone());
            f.rc_inserted = true;
            f.read_parent.insert(Temp(0), Temp(5));
            let mut module = make_module(f);
            elide_rc(&mut module, &HashMap::new());
            assert_eq!(count_clonebox(&module.functions[0], Temp(1)) == 0, elided, "write_first={write_first}");
        }
    }

    /// Review of #343 (1, 2): a clone that flows into another name (a `Copy`, or a phi, which can carry it round a
    /// loop back edge) is read through that name after its last direct read; such a clone keeps the
    /// conservative window, so a write between the direct read and the aliased read still blocks the elision.
    #[test]
    fn a_clone_with_an_alias_keeps_the_conservative_window() {
        let union_ty = Type::Union(vec![Type::Int32, Type::Null]);
        let rec = Type::object(std::iter::once(("a".to_string(), union_ty.clone())).collect());
        for alias in ["copy", "phi", "none"] {
            let mut instrs = vec![
                Instruction::FieldGet { dst: Temp(0), object: Temp(5), field: "a".into(), obj_ty: rec.clone(), result_ty: union_ty.clone() },
                Instruction::CloneBox { dst: Temp(1), src: Temp(0), ty: union_ty.clone() },
                Instruction::CallIntrinsic { dst: Temp(2), intrinsic: Intrinsic::UnboxInt32, args: vec![Temp(1)], ret_ty: Type::Int32 },
            ];
            match alias {
                "copy" => instrs.push(Instruction::Copy { dst: Temp(8), src: Temp(1) }),
                "phi" => instrs.push(Instruction::Phi { dst: Temp(8), ty: union_ty.clone(), incomings: vec![(Temp(1), BlockId(0))] }),
                _ => {}
            }
            instrs.push(Instruction::FieldSet { object: Temp(5), field: "a".into(), value: Temp(7), obj_ty: rec.clone(), val_ty: union_ty.clone() });
            if alias != "none" {
                instrs.push(Instruction::CallIntrinsic { dst: Temp(9), intrinsic: Intrinsic::UnboxInt32, args: vec![Temp(8)], ret_ty: Type::Int32 });
            }
            instrs.push(Instruction::Release { val: Temp(1), ty: union_ty.clone() });
            let mut f = make_clonebox_fn(FuncId(0), instrs);
            for (t, ty) in [(5, rec.clone()), (7, union_ty.clone()), (8, union_ty.clone())] {
                f.temp_types.insert(Temp(t), ty);
            }
            f.temp_types.insert(Temp(9), Type::Int32);
            f.rc_inserted = true;
            f.read_parent.insert(Temp(0), Temp(5));
            let mut module = make_module(f);
            elide_rc(&mut module, &HashMap::new());
            assert_eq!(count_clonebox(&module.functions[0], Temp(1)) == 0, alias == "none", "alias={alias}");
        }
    }

    /// Review of #343 (3): `t2 = CloneBox t1; t1 = CloneBox t0` must not leave `t1` undefined.
    #[test]
    fn a_chain_of_clones_never_leaves_an_undefined_temp() {
        let union_ty = Type::Union(vec![Type::Int32, Type::Null]);
        let instrs = vec![
            Instruction::CloneBox { dst: Temp(1), src: Temp(0), ty: union_ty.clone() },
            Instruction::CloneBox { dst: Temp(3), src: Temp(1), ty: union_ty.clone() },
            Instruction::CallIntrinsic { dst: Temp(2), intrinsic: Intrinsic::UnboxInt32, args: vec![Temp(3)], ret_ty: Type::Int32 },
            Instruction::Release { val: Temp(3), ty: union_ty.clone() },
            Instruction::Release { val: Temp(1), ty: union_ty.clone() },
        ];
        let mut f = make_clonebox_fn(FuncId(0), instrs);
        f.temp_types.insert(Temp(3), union_ty);
        let mut module = make_module(f);
        elide_rc(&mut module, &HashMap::new());
        let f = &module.functions[0];
        let mut defined: HashSet<Temp> = std::iter::once(Temp(0)).collect();
        for i in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
            let (uses, defs) = crate::liveness::instr_use_def(i);
            for u in uses {
                assert!(defined.contains(&u), "{u:?} used but not defined:\n{f:#?}");
            }
            defined.extend(defs);
        }
    }
}
