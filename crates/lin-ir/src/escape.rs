//! Escape analysis for stack-allocating non-escaping sealed records (sealed-records Stage 4).
//!
//! # What this pass does
//!
//! It marks each `MakeObject` instruction that constructs an ALL-SCALAR sealed record
//! (`Type::Object { sealed: true }` whose fields are all unboxed scalars/Bool) with `stack = true`
//! IFF the constructed value PROVABLY does not escape its creating function frame. Codegen then
//! allocates such a record in a REUSED function-entry-block `alloca` (no `lin_sealed_alloc`, no
//! heap, no refcount churn) with an immortal-sentinel refcount so the owning model's Retain/Release
//! become safe no-ops (see `lin_runtime::sealed::lin_sealed_release`). Everything else stays heap —
//! today's behaviour, byte-for-byte.
//!
//! # Soundness (the absolute rule)
//!
//! Stack-allocating a record that actually ESCAPES (outlives its frame) is a use-after-return — a
//! silent memory-corruption class `cargo test` does NOT catch (only ASan does). Therefore the rule
//! is: stack-allocate ONLY when the record is PROVABLY non-escaping; on ANY doubt, heap-allocate.
//! The pass fails SAFE to heap.
//!
//! # The analysis
//!
//! We work over the flat IR of one function. Temps are connected into **carry classes** by
//! representation-PRESERVING aliasing edges (a value flows from one temp to another WITHOUT changing
//! its physical representation):
//!   - `Copy { dst, src }`            — dst carries src
//!   - `Phi { dst, incomings }`       — dst carries each incoming
//!   - `Bind { dst, src }`            — dst carries src
//!   - `Coerce { dst, src }` where `src`'s and `dst`'s types are the SAME sealed scalar record
//!     (a no-op coerce) — dst carries src. A REPRESENTATION-CHANGING coerce (e.g. sealed → boxed
//!     Json, or a projection that allocates a fresh struct) is NOT a carry edge: it produces a
//!     distinct value, so the chain BREAKS there.
//!   - `TailCall { args }` arg position `i` ↔ the function's parameter `i`. A self-tail-call
//!     re-enters the SAME function, so an arg flows into the corresponding param's slot for the next
//!     loop iteration. This unifies a construction-that-feeds-the-tail-call with the param it
//!     becomes — the records.lin shape. (All TailCalls in the IR are self-tail-calls; see the
//!     lowerer, which only emits `TailCall` for a direct self-recursive tail call.)
//!
//! A carry class ESCAPES if ANY member temp is used by an ESCAPING consumer. An escaping consumer is
//! ANYTHING that could make the value (or an alias of it) outlive the frame OR observe/own its heap
//! identity:
//!   - `Return(t)`                         — returned out of the frame
//!   - stored into a container: `MakeObject` field/spread, `MakeArray` elem, `IndexSet` value,
//!     `GlobalValSet` value, `MakeCell`/`CellSet` value
//!   - captured by a closure: `MakeClosure` capture
//!   - `Retain { val }`                    — someone wants an extra owner (conservative: escape)
//!   - any other use we don't explicitly know is read-only — `Call`/`CallIntrinsic` arg, `Box`,
//!     `CloneBox`, `Unbox`, `Coerce` source (repr-changing), `ObjectRest`, `IsType`,
//!     `MatchesSchema`, `HasPattern`, `ArrayLenCheck`, etc. — treated as ESCAPE (fail-safe).
//!
//! The ONLY uses that do NOT escape (a value may be a non-escaping local iff it is only ever):
//!   - read as the `object` of a `FieldGet`/`Index` (field read), or the `array` of a
//!     `SealedArrayFieldGet`,
//!   - the source of a representation-PRESERVING carry edge (handled above as carry, not escape),
//!   - dropped (`Release { val }` — the value's death; a no-op on a stack/immortal record),
//!   - passed into a self-`TailCall` arg whose corresponding param's carry class ALSO does not
//!     escape (handled by the carry-class unification: the param is in the same class, so its uses
//!     are folded in).
//!
//! Note that `Index { key }` and `FieldGet`/`Index` used as a KEY position do not arise for a
//! sealed record (its key is a literal). We classify a temp used anywhere OTHER than the listed
//! read-only positions as escaping.
//!
//! # Termination / fixpoint
//!
//! Carry classes are a union-find. The escape set is the union of classes touched by an escaping
//! use; computed in one pass after union-find is built (no iteration needed — escaping is a property
//! of the final class).

use std::collections::HashMap;

use lin_check::types::Type;

use crate::carry::{self, UnionFind};
use crate::ir::*;

/// Run the escape-analysis pass on all functions in a module, mutating `MakeObject.stack` in place.
///
/// `facts` is the whole-program fact map (`box_shell::whole_program_alias_facts`); it carries the
/// per-parameter non-escape summaries ([`param_noescape_facts`]) that let a call argument count as a
/// read when the callee provably never lets that parameter outlive the call.
pub fn analyze(module: &mut LinModule, facts: &HashMap<String, bool>) {
    let id_name = id_names(module);
    for func in &mut module.functions {
        analyze_fn(func, &CallFacts { id_name: &id_name, facts });
    }
}

/// Key prefix of the per-parameter non-escape facts in the whole-program fact map:
/// `NOESC_PREFIX + function name + "#" + parameter index`.
pub const NOESC_PREFIX: &str = "\0noesc:";

/// What a call-argument classification needs to know about callees.
struct CallFacts<'a> {
    id_name: &'a HashMap<FuncId, String>,
    facts: &'a HashMap<String, bool>,
}

impl CallFacts<'_> {
    /// True iff argument `i` of a direct or named call provably does not outlive the call.
    fn arg_is_read_only(&self, callee: &CallTarget, i: usize) -> bool {
        let name = match callee {
            CallTarget::Direct(id) => match self.id_name.get(id) {
                Some(n) => n,
                None => return false,
            },
            CallTarget::Named(n) => n,
            CallTarget::Indirect(_) => return false,
        };
        self.facts.get(&format!("{NOESC_PREFIX}{name}#{i}")).copied().unwrap_or(false)
    }
}

fn id_names(module: &LinModule) -> HashMap<FuncId, String> {
    module.functions.iter().filter_map(|f| f.name.clone().map(|n| (f.id, n))).collect()
}

/// Per-parameter non-escape summaries of a whole program (every module): for each uniquely named
/// function and each parameter whose type is a stack-eligible record, `true` when, in the function's
/// body, the parameter's carry class is never returned, stored, captured, boxed, mutated or passed to
/// a position that is not itself non-escaping. The calling convention is uniformly borrowed, so such
/// a parameter cannot outlive the call and the caller may keep the record in a stack slot.
///
/// A greatest fixed point over the direct/named call graph: every eligible parameter starts
/// non-escaping and is demoted when its class escapes, until nothing changes. A name two functions
/// share, an indirect call, an intrinsic or any use the escape classifier does not list as read-only
/// demotes the parameter, so unknown always means "escapes".
pub fn param_noescape_facts(modules: &[&LinModule]) -> HashMap<String, bool> {
    let mut count: HashMap<&str, usize> = HashMap::new();
    for m in modules {
        for f in &m.functions {
            if let Some(n) = &f.name {
                *count.entry(n.as_str()).or_default() += 1;
            }
        }
    }
    let mut facts: HashMap<String, bool> = HashMap::new();
    let mut work: Vec<(usize, usize)> = Vec::new();
    for (mi, m) in modules.iter().enumerate() {
        for (fi, f) in m.functions.iter().enumerate() {
            let Some(name) = &f.name else { continue };
            if count[name.as_str()] != 1 {
                continue;
            }
            let mut any = false;
            for (i, (_, ty)) in f.user_params().iter().enumerate() {
                if is_stack_eligible_type(ty) {
                    facts.insert(format!("{NOESC_PREFIX}{name}#{i}"), true);
                    any = true;
                }
            }
            if any {
                work.push((mi, fi));
            }
        }
    }
    let names: Vec<HashMap<FuncId, String>> = modules.iter().map(|m| id_names(m)).collect();
    loop {
        let mut changed = false;
        for &(mi, fi) in &work {
            let func = &modules[mi].functions[fi];
            let name = func.name.as_ref().unwrap();
            let demote: Vec<usize> = {
                let cf = CallFacts { id_name: &names[mi], facts: &facts };
                let (mut uf, class_escapes) = classify_function(func, &cf, &std::collections::HashSet::new());
                func.user_params()
                    .iter()
                    .enumerate()
                    .filter(|(i, (t, _))| {
                        facts.get(&format!("{NOESC_PREFIX}{name}#{i}")).copied().unwrap_or(false)
                            && class_escapes.get(&uf.find(*t)).copied().unwrap_or(false)
                    })
                    .map(|(i, _)| i)
                    .collect()
            };
            for i in demote {
                facts.insert(format!("{NOESC_PREFIX}{name}#{i}"), false);
                changed = true;
            }
        }
        if !changed {
            return facts;
        }
    }
}

/// Stack-allocate non-escaping `var` cells (`MakeCell`).
///
/// # What this pass does
///
/// A `var` mutably captured by a closure lowers to `MakeCell` — a heap `lin_alloc` (ADR-012: a
/// `var` is captured BY REFERENCE, a shared heap slot). A heap pointer is OPAQUE to LLVM's alias
/// analysis, so in a hot fused loop (`range(0,N).for(i => sum = sum + arr[i])`) the cell defeats
/// LICM, mem2reg, and bounds_elide: every iteration redundantly stores `sum` and reloads `arr`'s
/// base, keeping the bounds-check + repr-tag branches live. This pass marks a cell `stack = true`
/// (codegen → entry-block `alloca`, mem2reg-promotable) IFF it PROVABLY never escapes its frame.
///
/// # Soundness (the absolute rule)
///
/// A cell pointer escapes its frame iff a surviving closure captures it (ADR-012). That is the ONLY
/// escape route in normal lowering — cell pointers are never returned or stored into containers;
/// only their VALUE is read via `CellGet`. Stack-allocating a cell that actually escapes is a
/// use-after-return (a silent corruption class `cargo test` does NOT catch — only ASan). So the
/// rule is: stack-allocate ONLY when PROVABLY non-escaping; on ANY doubt, heap. Fail SAFE.
///
/// ## Signal classification
///
/// For cells whose type REQUIRES no refcount cleanup (flat scalars: Int*/UInt*/Float*/Bool — the
/// same set as `Type::is_flat_scalar()`), **signal 2 alone is sufficient**: if the cell pointer
/// never appears in a `MakeClosure` (or any other non-local use), the cell cannot outlive the
/// frame. Stack-allocating a scalar cell that has no `FreeCell` (e.g., a cell created in a
/// non-entry block after an RC-release continuation) is safe: the alloca is reclaimed on return,
/// and there is no owned RC value to leak.
///
/// For cells whose type IS refcount-managed (String, Array, Object, Function, union/Json), we
/// require BOTH independent signals to AGREE before promoting:
///
///   1. **FreeCell signal (the lowerer's own proof).** `lower/func.rs` emits a scope-exit
///      `FreeCell` for a cell ONLY when every closure capturing it was lowered as a synchronous,
///      non-retained combinator callback. (Since ADR-114 heap cells are refcounted and a `FreeCell` is
///      emitted for escaping cells too, so this signal no longer implies non-escaping; signal 2
///      below is what keeps a captured cell on the heap.)
///
///   2. **Direct local-use scan (independent confirmation).** Every USE of the cell pointer temp
///      must be exactly `CellGet{cell}` / `CellSet{cell}` / `FreeCell{cell}` — i.e. a local
///      load/store/teardown through the pointer. ANY other use (a `MakeClosure` capture, a `Copy`/
///      `Phi`/`Bind` alias, a `Return`, a container store, a call arg, use as another cell's init
///      or stored value, or use by a terminator) means the pointer might be aliased out or outlive
///      the frame → heap. This is deliberately stricter than (1): a non-inlined safe-combinator
///      callback DOES capture the cell via `MakeClosure` (borrow-only) yet still gets a `FreeCell`,
///      so the two signals DISAGREE there — and per the fail-safe rule we keep that cell heap.
///      The fully-inlined hot-loop case (the whole point) has no `MakeClosure` for the cell, so
///      both signals agree and it goes to the stack.
pub fn analyze_cells(module: &mut LinModule) {
    for func in &mut module.functions {
        analyze_cells_fn(func);
    }
}

fn analyze_cells_fn(func: &mut LinFunction) {
    // Collect every MakeCell site: (block_idx, instr_idx, dst_temp, value_type).
    // Also collect the set of cell temps that have a matching FreeCell (signal 1 — lowerer proof).
    let mut make_sites: Vec<(usize, usize, Temp, Type)> = Vec::new();
    let mut freed_cells: std::collections::HashSet<Temp> = std::collections::HashSet::new();
    for (bi, block) in func.blocks.iter().enumerate() {
        for (ii, instr) in block.instructions.iter().enumerate() {
            match instr {
                Instruction::MakeCell { dst, ty, .. } => make_sites.push((bi, ii, *dst, ty.clone())),
                Instruction::FreeCell { cell, .. } => {
                    freed_cells.insert(*cell);
                }
                _ => {}
            }
        }
    }
    if make_sites.is_empty() {
        return;
    }

    // For each candidate cell, decide stack-eligibility:
    //
    //  • Flat-scalar cells (Int*/UInt*/Float*/Bool): signal 2 alone suffices.
    //    Scalar values carry no RC, so a missing FreeCell is not a leak — the value dies with the
    //    frame. This path fires for cells created in non-entry blocks (e.g. after an RC-release
    //    continuation) that the lowerer does not emit FreeCell for; stack-promoting those is safe
    //    and is the key win for loops like RAPTOR's `getTrip` whose `var i`/`var lastFound` cells
    //    were heap-allocated despite never escaping.
    //
    //  • RC-managed cells (String/Array/Object/Function/union): require BOTH signal 1 AND signal 2.
    //    If FreeCell is absent the lowerer did not prove non-escape, or the cell is in a non-entry
    //    block whose FreeCell would be undominated — keep heap (fail safe).
    let mut stack_cells: std::collections::HashSet<Temp> = std::collections::HashSet::new();
    for (_, _, cell, ty) in &make_sites {
        let is_scalar = ty.is_flat_scalar() || matches!(ty, Type::Bool);
        let signal1 = freed_cells.contains(cell);
        if !is_scalar && !signal1 {
            // RC cell with no FreeCell proof → heap.
            continue;
        }
        // Signal 2: the cell pointer must be used ONLY via local CellGet/CellSet/FreeCell.
        if cell_pointer_is_local(&func.blocks, *cell) {
            stack_cells.insert(*cell);
        }
    }
    if stack_cells.is_empty() {
        return;
    }

    // Apply: set `stack = true` on the proven MakeCell and FreeCell sites.
    for block in &mut func.blocks {
        for instr in &mut block.instructions {
            match instr {
                Instruction::MakeCell { dst, stack, .. } if stack_cells.contains(dst) => {
                    *stack = true;
                }
                Instruction::FreeCell { cell, stack, .. } if stack_cells.contains(cell) => {
                    *stack = true;
                }
                _ => {}
            }
        }
    }
}

/// Signal 2: true iff EVERY use of the cell-pointer temp `c` in this function is a local read/write/
/// teardown through the pointer — `CellGet{cell:c}`, `CellSet{cell:c}`, or `FreeCell{cell:c}`. Any
/// other appearance of `c` (a closure capture, a Copy/Phi/Bind alias, a Return, a container store, a
/// call arg, use as another cell's `init`/`value`, or any terminator use) means the pointer could be
/// aliased out of the frame or outlive it → NOT local. Fail-safe: returns false on the first doubt.
fn cell_pointer_is_local(blocks: &[crate::ir::BasicBlock], c: Temp) -> bool {
    for block in blocks {
        for instr in &block.instructions {
            // The defining MakeCell does not USE `c` (it DEFINES it), so it never appears in `uses`.
            let uses = crate::liveness::instr_use_def(instr).0;
            if !uses.contains(&c) {
                continue;
            }
            let ok = match instr {
                Instruction::CellGet { cell, .. } => *cell == c,
                // `value == c` would mean the cell pointer is being STORED as another cell's value
                // (escape); that case has `cell != c` here, so the `cell == c` test rejects it.
                Instruction::CellSet { cell, value, .. } => *cell == c && *value != c,
                Instruction::FreeCell { cell, .. } => *cell == c,
                _ => false,
            };
            if !ok {
                return false;
            }
        }
        // A cell pointer must never reach a terminator (Return/TailCall arg/CondJump/Switch).
        let term_uses: Vec<Temp> = match &block.terminator {
            Terminator::Return(Some(v)) => vec![*v],
            Terminator::TailCall { args, .. } => args.clone(),
            Terminator::CondJump { cond, .. } => vec![*cond],
            Terminator::Switch { val, .. } => vec![*val],
            _ => vec![],
        };
        if term_uses.contains(&c) {
            return false;
        }
    }
    true
}

/// True iff `ty` is a sealed record whose fields are ALL unboxed scalars (Int*/UInt*/Float*/Bool).
/// This is the Stage-4 scope: heap-field sealed records are NEVER stack-allocated here (their stack
/// drop would have to release heap fields — deferred). Mirrors codegen's `sealed_fields` gate plus
/// an all-scalar restriction. Anonymous/unsealed objects, unions, Json, etc. → false.
///
/// Delegates to [`carry::is_stack_eligible_type`] so the all-scalar sealed-record gate has a single
/// definition shared with the carry-edge classifier (Stage-1 extraction; behaviour unchanged).
fn is_stack_eligible_type(ty: &Type) -> bool {
    carry::is_stack_eligible_type(ty)
}

/// Build the carry classes of `func` and the set of class roots that escape. `candidate_dsts` are the
/// stack-candidate literal definitions, which (unlike any other non-carry definition) do not make their
/// class escape.
fn classify_function(
    func: &LinFunction,
    cf: &CallFacts,
    candidate_dsts: &std::collections::HashSet<Temp>,
) -> (UnionFind, HashMap<u32, bool>) {
    let n = func.temp_count;
    let mut uf = UnionFind::new(n);
    // `escaping[t]` = temp t (specifically) is used by an escaping consumer. Folded into classes
    // after the union-find is complete.
    let mut escaping = vec![false; n as usize];

    let mark = |escaping: &mut Vec<bool>, t: Temp| {
        if (t.0 as usize) < escaping.len() {
            escaping[t.0 as usize] = true;
        }
    };

    // A class whose members include a value some OTHER instruction defined (a map / field read, a call, a projecting
    // coerce, ...) merges a heap value with the literal: the RC the suppression below would delete is that value's
    // (`m[k] ?? { "b": 0 }`, a phi of the read and the fallback literal, leaked the read's record once per call; #561).
    // Such a class is treated as escaping. A literal candidate and the carry edges (Copy / Bind / Phi / carry Coerce)
    // are not such sources; a parameter (the self-tail-call slot) is not defined by an instruction.
    for block in &func.blocks {
        for instr in &block.instructions {
            classify_instr(instr, &mut uf, &mut escaping, &mark, cf);
            let carries = match instr {
                Instruction::Copy { .. } | Instruction::Bind { .. } | Instruction::Phi { .. } => true,
                Instruction::Coerce { from_ty, to_ty, .. } => carry::coerce_is_carry(from_ty, to_ty),
                _ => false,
            };
            if !carries {
                for d in crate::liveness::instr_use_def(instr).1 {
                    if !candidate_dsts.contains(&d) {
                        mark(&mut escaping, d);
                    }
                }
            }
        }
        // Terminator handling.
        match &block.terminator {
            Terminator::Return(Some(t)) => mark(&mut escaping, *t),
            Terminator::CondJump { .. } => {}
            Terminator::Switch { val, .. } => {
                // The switch scrutinee is a tag/boxed value; a raw sealed struct is never switched
                // on directly. Treat as escape to be safe (it's read by the runtime switch).
                mark(&mut escaping, *val);
            }
            Terminator::TailCall { args, .. } => {
                // Self-tail-call: arg i flows into param i's slot for the next iteration. Unify each
                // arg with the corresponding param temp, so the param's (read-only) uses and the
                // arg's class are one. If the param's class escapes anywhere, the arg's class does
                // too — exactly the soundness we need. If there is NO corresponding param (arity
                // mismatch — shouldn't happen for a self-tail-call) we conservatively mark escape.
                let unmatched = carry::classify_tailcall_carry(args, func.user_params(), &mut uf);
                for a in unmatched {
                    mark(&mut escaping, a);
                }
            }
            Terminator::Return(None) | Terminator::Jump(_) | Terminator::Unreachable => {}
        }
    }

    // Fold per-temp escape into per-class escape.
    let mut class_escapes: HashMap<u32, bool> = HashMap::new();
    for t in 0..n {
        if escaping[t as usize] {
            let r = uf.find_raw(t);
            class_escapes.insert(r, true);
        }
    }
    (uf, class_escapes)
}

fn analyze_fn(func: &mut LinFunction, cf: &CallFacts) {
    let n = func.temp_count;
    if n == 0 {
        return;
    }

    // Collect candidate MakeObject sites (block index, instr index, dst). A candidate is a sealed
    // all-scalar record literal with NO spreads (a spread could add fields / change shape — keep
    // those heap; codegen also only stack-allocs the exact-field no-spread literal).
    let mut candidates: Vec<(usize, usize, Temp)> = Vec::new();
    for (bi, block) in func.blocks.iter().enumerate() {
        for (ii, instr) in block.instructions.iter().enumerate() {
            if let Instruction::MakeObject { dst, spreads, ty, .. } = instr {
                if spreads.is_empty() && is_stack_eligible_type(ty) {
                    candidates.push((bi, ii, *dst));
                }
            }
        }
    }
    if candidates.is_empty() {
        return;
    }

    let candidate_dsts: std::collections::HashSet<Temp> = candidates.iter().map(|(_, _, d)| *d).collect();
    let (mut uf, class_escapes) = classify_function(func, cf, &candidate_dsts);

    // A candidate is stack-eligible iff its dst's class does NOT escape. `stack_class_roots` is the
    // set of union-find ROOTS of the classes we are about to stack-allocate — every temp in such a
    // class is a stack-resident SSA copy of a stack record, so it is NEVER refcounted and we suppress
    // every Retain/Release on it (below).
    let mut stack_dsts: Vec<(usize, usize)> = Vec::new();
    let mut stack_class_roots: std::collections::HashSet<u32> = std::collections::HashSet::new();
    for (bi, ii, dst) in &candidates {
        let r = uf.find(*dst);
        if !class_escapes.get(&r).copied().unwrap_or(false) {
            stack_dsts.push((*bi, *ii));
            stack_class_roots.insert(r);
        }
    }

    // Apply the stack marks on the MakeObject sites.
    for (bi, ii) in stack_dsts {
        if let Instruction::MakeObject { stack, .. } = &mut func.blocks[bi].instructions[ii] {
            *stack = true;
        }
    }

    if stack_class_roots.is_empty() {
        return;
    }

    // RC-emission suppression (the whole point of this milestone): the owning model in `lower.rs`
    // emits per-read `Retain` and scope-exit `Release` instructions on a sealed-record value as if
    // it were heap. For a value PROVEN stack-resident (its class is a `stack_class_roots` member)
    // those Retain/Release are pure no-ops (the alloca header is immortal), but they are CALLs across
    // the non-inlinable runtime boundary that the optimizer cannot elide — which is exactly why the
    // Stage-4-without-suppression prototype was ~12% SLOWER than heap. We DELETE them here so the
    // stack record carries NO refcount traffic and the alloca SROA-promotes to registers.
    //
    // Soundness: a stack class, by construction, NEVER escapes (no Return / container store / closure
    // capture / repr-changing-coerce store / unknown-retaining call touches it — `classify_instr`
    // would have marked the class escaping and we would not have stack-allocated it). So the value
    // and ALL its SSA copies die when the frame returns; there is no owner that needs a refcount.
    // Removing the Retain/Release on it cannot unbalance any other value's RC because the class is
    // closed under representation-preserving aliasing and is disjoint from every heap value's class.
    for block in &mut func.blocks {
        // Drop the stack-resident RC instructions while keeping the parallel debug-span side-table
        // (--debug only) in lockstep. We rebuild both vectors in one index-aligned pass rather than
        // `retain`, so an entry in `instr_spans` is removed iff its instruction is removed.
        let have_spans = block.instr_spans.len() == block.instructions.len();
        let mut kept_instrs = Vec::with_capacity(block.instructions.len());
        let mut kept_spans = Vec::with_capacity(block.instr_spans.len());
        for (i, instr) in block.instructions.drain(..).enumerate() {
            let keep = match &instr {
                Instruction::Retain { val, .. } | Instruction::Release { val, .. } => {
                    // Keep the instruction UNLESS its target is in a stack-resident class.
                    !stack_class_roots.contains(&uf.find_const(*val))
                }
                _ => true,
            };
            if keep {
                if have_spans {
                    kept_spans.push(block.instr_spans[i]);
                }
                kept_instrs.push(instr);
            }
        }
        block.instructions = kept_instrs;
        if have_spans {
            block.instr_spans = kept_spans;
        }
    }
}

/// Classify one instruction: add carry edges (union) and mark escaping uses. EVERY use of a temp
/// that is not an explicit read-only / carry edge is marked ESCAPING (fail-safe).
///
/// The carry-edge UNIFICATION (Copy/Bind/Phi/Coerce-carry) is delegated to
/// [`carry::classify_carry_edges`] — the same machinery the repr pass uses — so the carry classes
/// here are byte-for-byte the historical ones. This function then layers the escape-specific marking
/// on top.
fn classify_instr(
    instr: &Instruction,
    uf: &mut UnionFind,
    escaping: &mut Vec<bool>,
    mark: &impl Fn(&mut Vec<bool>, Temp),
    cf: &CallFacts,
) {
    // Carry edges first (Copy/Bind/Phi/Coerce-carry unify; everything else no-ops here).
    carry::classify_carry_edges(instr, uf);

    match instr {
        // ---- Representation-preserving carry edges: unification already done above; do NOT mark. ----
        Instruction::Copy { .. } | Instruction::Bind { .. } | Instruction::Phi { .. } => {}
        Instruction::Coerce { dst, src, from_ty, to_ty } => {
            if carry::coerce_is_carry(from_ty, to_ty) {
                // Carry edge — unified above, no escape mark.
            } else if is_stack_eligible_type(from_ty) && Type::nullable_sealed_record(to_ty).is_some() {
                // A packed record into its own `R | Null` merge is an IDENTITY pointer cast (the same
                // struct pointer flows on): the source escapes with the result.
                mark(escaping, *src);
            } else if is_stack_eligible_type(from_ty) && to_ty.union_keep_packed_record_safe() {
                // Codegen boxes a packed record BY POINTER into any union that passes
                // `union_keep_packed_record_safe` (whatever the source's layout: `{a,b}` into
                // `{a} | String`), so the source escapes with the box. The gate is shared with
                // codegen so the two cannot disagree.
                mark(escaping, *src);
            } else if is_stack_eligible_type(from_ty)
                && !matches!(to_ty, Type::TypeVar(_))
            {
                // A representation-changing coerce whose SOURCE is a sealed scalar record and
                // whose TARGET is NOT a TypeVar (Json/AnyVal) ALWAYS goes through
                // `sealed_materialize_to_object` in codegen (compile_ir_coerce's `from_sealed`
                // arm), which COPIES each field value into a FRESH boxed `LinObject` — the source
                // struct pointer is NEVER stored in the result. So the source is only READ.
                //
                // EXCEPTION (Stage 6a, TypeVar target only): when the target IS a TypeVar
                // (Json = TypeVar(u32::MAX)), codegen emits `lin_box_record` which stores the
                // sealed struct pointer directly in the TAG_RECORD payload. The source DOES escape
                // through this coerce (the box may outlive the frame via the Json binding).
                // Mark the source as escaping ONLY for TypeVar targets to prevent stack-allocation
                // of a sealed struct whose pointer will be stored in a persistent TAG_RECORD box.
                //
                // A UNION target boxes a packed record BY POINTER since ADR-118 (`lin_box_record`, so a
                // record read back out of the union is the same record): the source escapes there too
                // (an un-annotated `{ "k": i }` returned as `AnyVal` through an `if` merge was
                // stack-allocated and released after return). Only an unsealed-object / map target
                // still materialises (content copied, pointer not stored).
                let _ = (dst, src);
            } else {
                // The source is NOT a stack-eligible sealed record (e.g. a Json/union value coerced
                // INTO a sealed record — the dst is the fresh struct, the src is some other value).
                // Mark the src escaping fail-safe; it is not in our candidate classes anyway unless
                // it carries a sealed record, in which case being conservative is correct.
                mark(escaping, *src);
            }
        }

        // ---- Read-only uses (do NOT mark escape) ----
        Instruction::FieldGet { object, .. } => {
            // The dst is the FIELD value (a fresh scalar/value), not an alias of the record. Reading
            // a field does not escape the record.
            let _ = object;
        }
        Instruction::Index { object, key, .. } => {
            // object is read; key is a literal/scalar for a sealed record. Neither escapes the record.
            let _ = (object, key);
        }
        Instruction::SealedArrayFieldGet { array, index, .. } => {
            let _ = (array, index);
        }
        Instruction::BoxedArrayFieldGet { array, index, .. } => {
            // The array is read (a borrowed element box, single field load); neither the array nor
            // the index escapes — the result is a fresh/owned scalar-or-heap field copy.
            let _ = (array, index);
        }
        // `object.field = value` stores `value` into the record's heap slot (it now outlives the
        // local), so the VALUE escapes. The `object` is only written through — not aliased out —
        // but a record that is mutated in place must stay heap-resident, so mark it escaping too
        // (fail-safe; suppresses stack allocation of a mutated record).
        Instruction::FieldSet { object, value, .. } => {
            mark(escaping, *object);
            mark(escaping, *value);
        }
        // A Release is the value's death (scope-exit drop). For a stack/immortal record it's a
        // no-op; it never makes the value escape.
        Instruction::Release { .. } => {}
        // A Retain only bumps a refcount; it does NOT store the pointer anywhere. The pointer's
        // actual destinations are tracked by the OTHER instructions that consume it. On a
        // stack/immortal record the retain is a no-op. So a Retain alone is never an escape — this
        // is what lets the owning model's per-read Retain+Release pairs on the param `s` coexist
        // with stack allocation (records.lin reads each field via an owning read that retains `s`).
        Instruction::Retain { .. } => {}

        // A direct or named call reads an argument the callee provably never lets outlive the call
        // (`param_noescape_facts`); every other argument escapes.
        Instruction::Call { callee, args, .. } => {
            for (i, a) in args.iter().enumerate() {
                if !cf.arg_is_read_only(callee, i) {
                    mark(escaping, *a);
                }
            }
            if let CallTarget::Indirect(c) = callee {
                mark(escaping, *c);
            }
        }

        // ---- Everything else: mark EVERY used temp as escaping (fail-safe) ----
        other => {
            let (uses, _defs) = crate::liveness::instr_use_def(other);
            for u in uses {
                mark(escaping, u);
            }
        }
    }
}
