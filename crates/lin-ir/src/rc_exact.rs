//! The exact ownership verifier (simplification stage 6, layer 2; PERFORMANCE.md § Exact ownership verifier).
//!
//! `rc_verify` (the older verifier) is deliberately under-approximate: any pass of an owned value to a
//! call, container or closure "escapes" it and stops it being checked, and only owning producers are
//! tracked. This pass is its exact counterpart. It models, per temp, how many references the
//! function itself holds, as an integer, along every control-flow path:
//!
//! * a producer states what it gives the function: an owned result is `Held(1)`, a borrowed read
//!   (a field/element/capture/global/cell read, a parameter, a borrowing conversion result) is
//!   `View(0)`; the conversion table (`lower::conv`) supplies `Fresh`/`Borrowed`/`Value` for
//!   `Coerce`/`Unbox`, and the intrinsic table (`ownership_verify::intrinsic_conventions`) the
//!   result convention of every runtime call;
//! * `Retain` adds one, `Release` removes one; a **consuming use** (a `Return`, a container or
//!   closure store, an `Own` intrinsic parameter, a cell/global set,
//!   a move-style `Box`) removes one;
//! * the function must end every normal path with nothing held (otherwise a **leak**), must never
//!   release or consume a reference it does not hold (**release/consume of a borrowed value**: the
//!   under-retain / double-free class), and must never touch a value it has fully released
//!   (**use after release**). Because a callee returns an owned reference and a caller treats a call
//!   result as owned, checking `Return` against the held count checks the convention across
//!   function boundaries as well.
//!
//! What it does not know it does not track (a temp is simply absent from the state), so a gap in the
//! model lowers coverage, never produces a false report; [`Coverage`] says how much is tracked.
//!
//! Rename edges (`Copy`/`Bind`/identity `Coerce`) put both temps in one alias class (they are the same
//! pointer and share one count). A `Phi` moves the incoming reference into the phi's result when the
//! incoming temp is dead afterwards, and otherwise gives the result a borrowed view.
//!
//! Several decisions are shared with `rc_insert` (and codegen) through one predicate (`scalar_only_slot`,
//! `record_literal_consumes_field`, `field_get_fresh`, `index_instr_fresh`, ...) so the pass and the verifier cannot drift.
//! The price is that a predicate that is wrong for both silences the verifier too: for those decisions the verifier is
//! no independent check, and AddressSanitizer with leak detection (and the leak-count runtime) is the backstop.
//!
//! Gate: `LIN_VERIFY_RC=exact` reports and fails the build; `exact-report` only reports.

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use lin_check::types::Type;

use crate::ir::*;
use crate::liveness::{instr_use_def, Liveness};
use crate::lower as conv;
use crate::ownership_verify::{index_result_convention, intrinsic_conventions};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExactKind {
    /// A value this function holds a reference to reaches a normal exit never having been released or
    /// handed on.
    Leak,
    /// A `Release` of a value the function holds no reference to (a borrowed read never retained, or
    /// already fully released): an over-release.
    ReleaseUnowned,
    /// A consuming use (store, return, `Own` argument, ...) of a value the function holds no
    /// reference to: it hands on a reference it does not have (an under-retain).
    ConsumeUnowned,
    /// A value is read, retained, released or consumed after being fully released on this path.
    UseAfterRelease,
    /// The held count differs between the paths that reach a merge and the value is used afterwards.
    PathDependent,
    /// A borrowed read (a view into a container, holding no reference of its own) is live, or used, at an
    /// instruction that may change its container (a store through it, or a call that may write the heap): the store
    /// frees the value the view points at.
    ViewClobbered,
    /// A `var` cell pointer is retained, released, cloned or produced as if it were a value.
    CellAsValue,
    /// A box that codegen keeps in the frame gets a second name the stack decision does not track,
    /// so it may be released or kept as if it were on the heap.
    StackBoxAliased,
    /// A `var` cell is freed a second time on a path that has not made it again.
    CellFreedTwice,
    /// A box read out of a cell is used after the cell is freed, which frees the box.
    ReadAfterCellFree,
}

impl ExactKind {
    pub fn label(self) -> &'static str {
        match self {
            ExactKind::Leak => "exact-leak",
            ExactKind::ReleaseUnowned => "exact-release-unowned",
            ExactKind::ConsumeUnowned => "exact-consume-unowned",
            ExactKind::UseAfterRelease => "exact-use-after-release",
            ExactKind::PathDependent => "exact-path-dependent",
            ExactKind::ViewClobbered => "exact-view-clobbered",
            ExactKind::CellAsValue => "exact-cell-as-value",
            ExactKind::StackBoxAliased => "exact-stack-box-aliased",
            ExactKind::CellFreedTwice => "exact-cell-freed-twice",
            ExactKind::ReadAfterCellFree => "exact-read-after-cell-free",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExactViolation {
    pub func: String,
    pub block: u32,
    pub temp: Temp,
    pub kind: ExactKind,
    pub detail: String,
}

/// How much of the module's reference-carrying temps the model tracks.
#[derive(Debug, Default, Clone, Copy)]
pub struct Coverage {
    /// Distinct alias classes of concrete-refcounted temps.
    pub heap_classes: usize,
    /// Of those, classes that received a defined initial count.
    pub tracked_classes: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Acct {
    /// The function owns the value and holds `n >= 1` references to it.
    Held(i32),
    /// The function does not own the value (a borrowed read, a parameter, a value it handed on) but
    /// holds `n >= 0` references it took itself with `Retain`.
    View(i32),
    /// A borrowed alias of the payload of the box `.0` (an unbox that took no reference), plus `.1`
    /// references the function retained itself. If the box's shell is freed without releasing its
    /// payload, the payload's reference moves to the alias (`Held(.1 + 1)`); if the box is released
    /// in full or handed on, the alias becomes an ordinary view.
    Alias(Temp, i32),
    /// A boxed union whose payload was moved out (copied into an array slot) while the 16-byte shell
    /// is still the function's to free (`FreeBoxShell`).
    Shell,
    /// Fully released on this path.
    Dead,
    /// Paths disagree.
    Conflict,
}

type State = HashMap<Temp, Acct>;

fn join_acct(a: Acct, b: Acct) -> Acct {
    use Acct::*;
    match (a, b) {
        _ if a == b => a,
        (Dead, View(0)) | (View(0), Dead) => View(0),
        // Both hold `n` references; they differ only in whether the value was originally the function's own.
        (Held(x), View(y)) | (View(x), Held(y)) if x == y && x >= 1 => View(x),
        _ => Conflict,
    }
}

fn join_into(acc: &mut State, other: &State) {
    for (t, b) in other {
        match acc.get(t).copied() {
            None => {
                acc.insert(*t, *b);
            }
            Some(a) => {
                acc.insert(*t, join_acct(a, *b));
            }
        }
    }
}

fn fname(func: &LinFunction) -> String {
    func.name.clone().unwrap_or_else(|| format!("fn#{}", func.id.0))
}

pub fn verify_module(module: &LinModule) -> Vec<ExactViolation> {
    verify_module_with_coverage(module).0
}

pub fn verify_module_with_coverage(module: &LinModule) -> (Vec<ExactViolation>, Coverage) {
    let mut out = Vec::new();
    let mut cov = Coverage::default();
    let writes = crate::rc_elide::Writes::build(module);
    let stores = Stores::build(module, &writes);
    for func in &module.functions {
        verify_fn(func, &writes, &stores, &mut out, &mut cov);
        verify_cells(func, &mut out);
        verify_cell_lifetimes(func, &mut out);
        verify_stack_boxes(func, &mut out);
    }
    (out, cov)
}

/// The counting model treats every box as a heap box, but codegen keeps those of
/// [`crate::elem_scratch`] in the frame. A conversion that hands one on unchanged must be part of that
/// decision.
fn verify_stack_boxes(func: &LinFunction, out: &mut Vec<ExactViolation>) {
    let mut boxes = crate::elem_scratch::join_scratch_temps(func);
    boxes.extend(crate::elem_scratch::elem_scratch_temps(func));
    if boxes.is_empty() {
        return;
    }
    for block in &func.blocks {
        for instr in &block.instructions {
            let Instruction::Coerce { dst, src, to_ty, .. } = instr else { continue };
            let boxed = matches!(to_ty, Type::Union(_) | Type::TypeVar(_) | Type::Named(_));
            if boxes.contains(src) && !boxes.contains(dst) && boxed {
                out.push(ExactViolation {
                    func: fname(func),
                    block: block.id.0,
                    temp: *dst,
                    kind: ExactKind::StackBoxAliased,
                    detail: format!("t{} is the stack box t{} under another name", dst.0, src.0),
                });
            }
        }
    }
}

/// A `var` cell is a handle to shared storage, not a value of its content type: nothing may take or drop
/// a reference to it through the value operations (codegen counts cells itself), and only `MakeCell`,
/// `EnvCapture` and joins of those produce one. The temps have the content's `AnyVal` type, so the
/// counting model does not see what is done to them.
fn verify_cells(func: &LinFunction, out: &mut Vec<ExactViolation>) {
    let instructions = || func.blocks.iter().flat_map(|b| b.instructions.iter().map(move |i| (b.id, i)));
    let mut cells: HashSet<Temp> = HashSet::new();
    for (_, i) in instructions() {
        match i {
            Instruction::MakeCell { dst, .. } => {
                cells.insert(*dst);
            }
            Instruction::CellGet { cell, .. } | Instruction::CellSet { cell, .. } | Instruction::FreeCell { cell, .. } => {
                cells.insert(*cell);
            }
            Instruction::MakeClosure { captures, capture_kinds, .. } => {
                cells.extend(captures.iter().zip(capture_kinds).filter(|(_, k)| matches!(k, CaptureRelease::Cell(_))).map(|(t, _)| *t));
            }
            _ => {}
        }
    }
    for (block, i) in instructions() {
        let misused = match i {
            Instruction::Retain { val, .. } | Instruction::Release { val, .. } => Some(*val),
            Instruction::CloneBox { src, .. } if cells.contains(src) => Some(*src),
            Instruction::MakeCell { .. } | Instruction::EnvCapture { .. } | Instruction::Copy { .. } | Instruction::Phi { .. } => None,
            _ => crate::liveness::instr_use_def(i).1.first().copied(),
        };
        if let Some(temp) = misused.filter(|t| cells.contains(t)) {
            out.push(ExactViolation {
                func: fname(func),
                block: block.0,
                temp,
                kind: ExactKind::CellAsValue,
                detail: format!("t{} is a `var` cell used as a value: {i:?}", temp.0),
            });
        }
    }
}

/// What may be gone at a point: the cells freed, and the boxes read out of one of them before it was.
#[derive(Clone, Default, PartialEq)]
struct Freed {
    cells: HashSet<Temp>,
    reads: HashSet<Temp>,
}

/// No cell is freed twice, and no box read out of a cell is used once the cell is. A boxed `CellGet` is a view of the
/// cell's own box, which the counting model holds no reference of and so cannot see die.
fn verify_cell_lifetimes(func: &LinFunction, out: &mut Vec<ExactViolation>) {
    let is_box = |t: Temp| is_tracked_temp(func, t) && func.temp_types.get(&t).is_some_and(|ty| !counted_rc_ty(ty));
    // the boxes read out of each cell, under every name a rename gives them
    let mut read_from: HashMap<Temp, Temp> = HashMap::new();
    loop {
        let before = read_from.len();
        for i in func.blocks.iter().flat_map(|b| b.instructions.iter()) {
            match i {
                Instruction::CellGet { dst, cell, .. } if is_box(*dst) => {
                    read_from.insert(*dst, *cell);
                }
                Instruction::Copy { dst, src, .. } | Instruction::Bind { dst, src, .. } => {
                    if let Some(cell) = read_from.get(src).copied() {
                        read_from.insert(*dst, cell);
                    }
                }
                _ => {}
            }
        }
        if read_from.len() == before {
            break;
        }
    }
    let at: HashMap<BlockId, usize> = func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
    // Run one block from `state`, reporting into `found` when there is one.
    let run = |block: &BasicBlock, mut state: Freed, mut found: Option<&mut Vec<ExactViolation>>| {
        let report = |kind, temp: Temp, detail: String, found: &mut Option<&mut Vec<ExactViolation>>| {
            if let Some(found) = found {
                found.push(ExactViolation { func: fname(func), block: block.id.0, temp, kind, detail });
            }
        };
        for i in &block.instructions {
            // (a phi reads on its edges, below; a debug declaration reads nothing)
            if !matches!(i, Instruction::Phi { .. } | Instruction::DebugDeclare { .. }) {
                for t in instr_use_def(i).0.into_iter().filter(|t| state.reads.contains(t)) {
                    report(ExactKind::ReadAfterCellFree, t, format!("t{} was read out of a cell since freed: {i:?}", t.0), &mut found);
                }
            }
            if let Instruction::FreeCell { cell, .. } = i {
                if !state.cells.insert(*cell) {
                    report(ExactKind::CellFreedTwice, *cell, format!("t{} is already freed: {i:?}", cell.0), &mut found);
                }
                state.reads.extend(read_from.iter().filter(|(_, from)| *from == cell).map(|(t, _)| *t));
            }
            for t in instr_use_def(i).1 {
                state.reads.remove(&t);
                if matches!(i, Instruction::MakeCell { .. }) {
                    state.cells.remove(&t);
                }
            }
        }
        for t in crate::liveness::terminator_uses(&block.terminator).into_iter().filter(|t| state.reads.contains(t)) {
            report(ExactKind::ReadAfterCellFree, t, format!("t{} was read out of a cell since freed: {:?}", t.0, block.terminator), &mut found);
        }
        for next in successors(&block.terminator) {
            for i in &func.blocks[at[&next]].instructions {
                let Instruction::Phi { incomings, .. } = i else { continue };
                for (t, _) in incomings.iter().filter(|(t, from)| *from == block.id && state.reads.contains(t)) {
                    report(ExactKind::ReadAfterCellFree, *t, format!("t{} was read out of a cell since freed: {i:?}", t.0), &mut found);
                }
            }
        }
        state
    };
    let mut entry: Vec<Option<Freed>> = vec![None; func.blocks.len()];
    let mut todo: Vec<usize> = Vec::new();
    if let Some(first) = entry.first_mut() {
        *first = Some(Freed::default());
        todo.push(0);
    }
    while let Some(b) = todo.pop() {
        let exit = run(&func.blocks[b], entry[b].clone().unwrap_or_default(), None);
        for next in successors(&func.blocks[b].terminator) {
            let next = at[&next];
            let mut joined = entry[next].clone().unwrap_or_default();
            joined.cells.extend(exit.cells.iter().copied());
            joined.reads.extend(exit.reads.iter().copied());
            if entry[next].as_ref() != Some(&joined) {
                entry[next] = Some(joined);
                todo.push(next);
            }
        }
    }
    for (block, state) in func.blocks.iter().zip(entry) {
        if let Some(state) = state {
            run(block, state, Some(out));
        }
    }
}

/// What a frame still owns when an instruction unwinds: release `temp` (a member of the alias class that is live
/// there) `count` times, or, for `shell`, free the 16-byte box `temp` alone (its payload is owned elsewhere).
#[derive(Debug, Clone)]
pub struct UnwindRelease {
    pub temp: Temp,
    pub ty: Type,
    pub count: u32,
    pub shell: bool,
    /// For a cell this frame made and has not freed: `Some(stack)`, and `ty` is the type of its contents. The cleanup
    /// does what `FreeCell` would.
    pub cell: Option<bool>,
    /// The instruction itself consumes this reference (an element store takes the value it stores). It is released
    /// only if the fault comes before the instruction has consumed it, which codegen arranges for the checks that
    /// precede the store; after that point the consumer owns it.
    pub before_consume: bool,
    /// `temp` is a `LinStrBuf*`, a raw handle with no reference count: the cleanup frees it.
    pub strbuf: bool,
}

/// For every instruction that may fault, the references its function still holds when the instruction unwinds: the
/// exact model's `Held`/`View` counts around the instruction, minimum of before and after (an instruction that
/// consumes a reference may fault before or after consuming it, one that retains may fault before retaining), with the
/// instruction's own results excluded (a faulting instruction defines nothing). A callee's own references are the
/// callee's to drop. Keyed by function, block and instruction index.
pub fn unwind_cleanup_sets(module: &LinModule) -> HashMap<(FuncId, BlockId, usize), Vec<UnwindRelease>> {
    unwind_cleanup_sets_capped(module, None)
}

fn unwind_cleanup_sets_capped(module: &LinModule, cap: Option<usize>) -> HashMap<(FuncId, BlockId, usize), Vec<UnwindRelease>> {
    let writes = crate::rc_elide::Writes::build(module);
    let stores = Stores::build(module, &writes);
    let mut all = HashMap::new();
    for func in &module.functions {
        let mut sets = HashMap::new();
        let mut out = Vec::new();
        let mut cov = Coverage::default();
        verify_fn_with(func, &writes, &stores, &mut out, &mut cov, Some(&mut sets), cap);
        let sums = crate::sum_unwind::unwind_sets(func, &writes);
        for ((b, i), mut v) in sets {
            v.retain(|r| !sums.owned.contains(&r.temp));
            if !v.is_empty() {
                all.insert((func.id, b, i), v);
            }
        }
        for ((b, i), v) in sums.releases {
            let at: &mut Vec<UnwindRelease> = all.entry((func.id, b, i)).or_default();
            at.extend(v);
            at.sort_by_key(|r| r.temp.0);
        }
        for ((b, i), temps) in live_strbufs(func) {
            all.entry((func.id, b, i)).or_default().extend(temps.into_iter().map(|temp| UnwindRelease {
                temp, ty: Type::Null, count: 1, shell: false, cell: None, before_consume: false, strbuf: true,
            }));
        }
    }
    all
}

/// The string buffers open at each instruction that may fault: made by `lin_strbuf_new` and not yet taken by
/// `lin_strbuf_finish`. The lowerer keeps one open while it runs a callback (`map(...).join`), and no value owns it.
fn live_strbufs(func: &LinFunction) -> Vec<((BlockId, usize), Vec<Temp>)> {
    let step = |i: &Instruction, open: &mut BTreeSet<u32>| {
        if let Instruction::Call { dst, callee: CallTarget::Named(n), args, .. } = i {
            if n == "lin_strbuf_new" {
                open.insert(dst.0);
            } else if n == "lin_strbuf_finish" {
                if let Some(buf) = args.first() {
                    open.remove(&buf.0);
                }
            }
        }
    };
    let makes_one = func.blocks.iter().flat_map(|b| &b.instructions).any(|i| {
        matches!(i, Instruction::Call { callee: CallTarget::Named(n), .. } if n == "lin_strbuf_new")
    });
    if !makes_one {
        return Vec::new();
    }
    let mut entry: HashMap<BlockId, BTreeSet<u32>> = HashMap::new();
    let mut work: Vec<BlockId> = func.blocks.first().map(|b| b.id).into_iter().collect();
    for id in &work {
        entry.insert(*id, BTreeSet::new());
    }
    while let Some(id) = work.pop() {
        let Some(block) = func.blocks.iter().find(|b| b.id == id) else { continue };
        let mut open = entry[&id].clone();
        for i in &block.instructions {
            step(i, &mut open);
        }
        for succ in successors(&block.terminator) {
            let changed = match entry.entry(succ) {
                Entry::Vacant(e) => {
                    e.insert(open.clone());
                    true
                }
                Entry::Occupied(mut e) => {
                    let before = e.get().len();
                    e.get_mut().extend(open.iter().copied());
                    e.get().len() != before
                }
            };
            if changed {
                work.push(succ);
            }
        }
    }
    let mut at = Vec::new();
    for block in &func.blocks {
        let Some(mut open) = entry.get(&block.id).cloned() else { continue };
        for (idx, i) in block.instructions.iter().enumerate() {
            if !open.is_empty() && !never_faults(i) {
                at.push(((block.id, idx), open.iter().map(|t| Temp(*t)).collect()));
            }
            step(i, &mut open);
        }
    }
    at
}

/// An instruction that never reaches a runtime call that can unwind.
pub(crate) fn never_faults(i: &Instruction) -> bool {
    matches!(
        i,
        Instruction::Const { .. }
            | Instruction::Copy { .. }
            | Instruction::Phi { .. }
            | Instruction::Unary { .. }
            | Instruction::Retain { .. }
            | Instruction::Release { .. }
            | Instruction::ReleaseIfDistinct { .. }
            | Instruction::ReleaseRawIfDistinct { .. }
            | Instruction::FreeBoxShell { .. }
            | Instruction::FreeBoxShellIfDistinct { .. }
            | Instruction::FreeCell { .. }
            | Instruction::Bind { .. }
            | Instruction::DebugDeclare { .. }
            | Instruction::EnvCapture { .. }
            | Instruction::CellGet { .. }
            | Instruction::CellSet { .. }
            | Instruction::MakeCell { .. }
            | Instruction::GlobalValGet { .. }
            | Instruction::GlobalValSet { .. }
            | Instruction::IsType { .. }
            | Instruction::SumTagEq { .. }
            | Instruction::CopyOut { .. }
            | Instruction::CopyInto { .. }
            | Instruction::CloneBox { .. }
            | Instruction::MakeClosure { .. }
            | Instruction::MakeNamedClosure { .. }
    )
}

/// The owned boxes of an untyped (`AnyVal`) value the model counts: a `Coerce` that boxes a scalar, and a phi merging
/// only such boxes. (A `CloneBox` of an `AnyVal` is not counted: following it changes the verifier's verdicts.)
fn scalar_box_temps(func: &LinFunction) -> HashSet<Temp> {
    let any = Type::TypeVar(u32::MAX);
    let mut set: HashSet<Temp> = HashSet::new();
    let mut phis: Vec<(Temp, Vec<Temp>)> = Vec::new();
    for i in func.blocks.iter().flat_map(|b| b.instructions.iter()) {
        match i {
            Instruction::Coerce { dst, from_ty, to_ty, .. }
                if (from_ty.is_numeric() || matches!(from_ty, Type::Bool))
                    && matches!(conv::plan(from_ty, to_ty), Some(conv::ConvKind::Box))
                    && matches!(func.repr_of(*dst), crate::repr::Repr::Boxed(_) | crate::repr::Repr::Unknown) =>
            {
                set.insert(*dst);
            }
            Instruction::Phi { dst, ty, incomings } if *ty == any => phis.push((*dst, incomings.iter().map(|(t, _)| *t).collect())),
            _ => {}
        }
    }
    loop {
        let before = set.len();
        for (dst, ins) in &phis {
            if !set.contains(dst) && ins.iter().all(|t| set.contains(t)) {
                set.insert(*dst);
            }
        }
        if set.len() == before {
            break;
        }
    }
    set
}

/// A temp the model counts: a tracked temp or a scalar box.
fn counted(cx: &Cx, t: Temp) -> bool {
    is_tracked_temp(cx.func, t) || cx.scalar_boxes.contains(&t)
}

fn unwind_facts<'a>(cx: &'a Cx) -> &'a UnwindFacts {
    cx.unwind_facts.get_or_init(|| {
        let func = cx.func;
        let mut released = HashSet::new();
        let mut made: Vec<(Temp, Type, bool)> = Vec::new();
        let mut freed: HashSet<Temp> = HashSet::new();
        for i in func.blocks.iter().flat_map(|b| b.instructions.iter()) {
            match i {
                Instruction::Release { val, .. } => {
                    released.insert(*val);
                }
                Instruction::MakeCell { dst, ty, stack, .. } => made.push((*dst, ty.clone(), *stack)),
                Instruction::FreeCell { cell, .. } => {
                    freed.insert(*cell);
                }
                _ => {}
            }
        }
        let cells: Vec<(Temp, Type, bool)> = made.into_iter().filter(|(c, _, _)| freed.contains(c)).collect();
        let mut members: HashMap<Temp, Vec<Temp>> = HashMap::new();
        let mut cls = cx.cls.borrow_mut();
        let keys: Vec<Temp> = cls.parent.keys().copied().collect();
        for t in keys {
            let r = cls.find(t);
            members.entry(r).or_default().push(t);
        }
        UnwindFacts { released, cells, members, live_edges: Liveness::compute(func) }
    })
}

fn record_unwind(cx: &Cx, block: &BasicBlock, k: usize, nphi: usize, pre: &[(Temp, Acct)], post: &State, instr: &Instruction) {
    let mut held: Vec<(Temp, i32, bool)> = Vec::new();
    for (rep, before) in pre {
        match (before, post.get(rep).copied()) {
            (Acct::Held(n) | Acct::View(n), Some(Acct::Held(m) | Acct::View(m))) if (*n).min(m) >= 1 => held.push((*rep, (*n).min(m), false)),
            (Acct::Shell, Some(Acct::Shell)) => held.push((*rep, 1, true)),
            _ => {}
        }
    }
    let func = cx.func;
    let facts = unwind_facts(cx);
    let mut consumed_by_store: Vec<UnwindRelease> = Vec::new();
    if let Instruction::IndexSet { value, .. } = instr {
        let rep = pre.iter().map(|(r, _)| *r).find(|r| r == value || facts.members.get(r).is_some_and(|m| m.contains(value)));
        if let Some(rep) = rep {
            let refs = |a: Option<Acct>| match a {
                Some(Acct::Held(n) | Acct::View(n)) => Some(n),
                Some(Acct::Dead) => Some(0),
                _ => None,
            };
            let before = refs(pre.iter().find(|(r, _)| *r == rep).map(|(_, a)| *a));
            // A boxed union's payload goes into the slot and the function keeps the shell: before the store both are
            // still the function's, so one release of the whole box covers them.
            let after = match post.get(&rep).copied() {
                Some(Acct::Shell) if before == Some(1) => Some(0),
                other => refs(other),
            };
            if let (Some(n), Some(after)) = (before, after) {
                if after < n {
                    consumed_by_store.push(UnwindRelease { temp: *value, ty: ty_of(func, *value), count: (n - after) as u32, shell: false, cell: None, before_consume: true, strbuf: false });
                }
            }
        }
    }
    let open_cells: Vec<(Temp, Type, bool)> =
        facts.cells.iter().filter(|(c, _, _)| cx.live.is_live_before(block.id, k, *c)).cloned().collect();
    if held.is_empty() && open_cells.is_empty() && consumed_by_store.is_empty() {
        return;
    }
    // Liveness is computed without the phis, so a value whose only later use is a successor's phi input (read on
    // the edge out of this block) looks dead here. It is still held, if it is defined before this instruction.
    let defined_from_here: HashSet<Temp> = block.instructions[nphi + k..].iter().flat_map(|i| instr_use_def(i).1).collect();
    let mut phi_inputs: HashSet<Temp> = HashSet::new();
    for succ in successors(&block.terminator) {
        if let Some(sb) = func.block(succ) {
            for i in &sb.instructions {
                if let Instruction::Phi { incomings, .. } = i {
                    phi_inputs.extend(incomings.iter().filter(|(_, p)| *p == block.id).map(|(t, _)| *t).filter(|t| !defined_from_here.contains(t)));
                }
            }
        }
    }
    let mut out = Vec::new();
    for (rep, n, shell) in held {
        let mut cands = facts.members.get(&rep).cloned().unwrap_or_default();
        cands.push(rep);
        cands.sort_by_key(|t| t.0);
        cands.dedup();
        let mut live: Vec<Temp> = cands.iter().copied().filter(|t| cx.live.is_live_before(block.id, k, *t) || phi_inputs.contains(t)).collect();
        if live.is_empty() {
            // Held for a merge further on than the next block: live only as a phi operand on a later edge.
            live = cands.into_iter().filter(|t| facts.live_edges.is_live_before(block.id, nphi + k, *t)).collect();
        }
        let pick = live.iter().copied().find(|t| facts.released.contains(t)).or_else(|| live.first().copied());
        if let Some(t) = pick {
            out.push(UnwindRelease { temp: t, ty: ty_of(func, t), count: n as u32, shell, cell: None, before_consume: false, strbuf: false });
        }
    }
    for (c, ty, stack) in open_cells {
        out.push(UnwindRelease { temp: c, ty, count: 1, shell: false, cell: Some(stack), before_consume: false, strbuf: false });
    }
    out.extend(consumed_by_store);
    if !out.is_empty() {
        out.sort_by_key(|r| (r.temp.0, r.before_consume));
        cx.unwind.borrow_mut().insert((block.id, nphi + k), out);
    }
}

/// A temp the model gives a count: a concrete refcounted value or a boxed union / `AnyVal` box.
fn is_tracked_ty(ty: &Type) -> bool {
    counted_rc_ty(ty)
        || (lin_check::classify::classify(ty).is_boxed_union() && !crate::repr::sum_type_eligible(ty) && !crate::repr::is_named_nullable_union(ty))
        || named_nullable_is_boxed(ty)
}

/// A refcounted pointer counted directly (not a `TaggedVal*` box): `is_concrete_rc_ty`, plus the raw form of a
/// `Named("T") | Null` (`classify::named_nullable_is_raw`), which is the same nullable `*T` as an inline `T | Null`.
pub(crate) fn counted_rc_ty(ty: &Type) -> bool {
    is_concrete_rc_ty(ty) || lin_check::classify::named_nullable_is_raw(ty)
}

/// The boxed form of a `Named("T") | Null` whose `T` does not resolve to a sealed record (#181): a `TaggedVal*` box,
/// tracked like any boxed union (only where the repr pass holds it boxed, see [`is_tracked_temp`]).
fn named_nullable_is_boxed(ty: &Type) -> bool {
    crate::repr::is_named_nullable_union(ty) && !lin_check::classify::named_nullable_is_raw(ty)
}

/// A temp the model gives a count: its type is tracked and, for a union-shaped type, the temp really is a boxed
/// `TaggedVal*` (`Repr::Boxed` / `Unknown`). That includes a boxed union of only scalars and literals, whose box is a
/// real allocation unless the value is in the small-int cache. A flat `Scalar | Null` (`Repr::FlatNullable`) is a plain
/// value in the IR, and a sum is a `*SumNode` with its own model.
pub(crate) fn is_tracked_temp(func: &LinFunction, t: Temp) -> bool {
    if func.is_copy_temp(t) {
        return false;
    }
    let ty = ty_of(func, t);
    if is_concrete_rc_ty(&ty) {
        return true;
    }
    // the raw `Named("T") | Null` (its alias resolves to a sealed record): counted like an inline `T | Null`
    if lin_check::classify::named_nullable_is_raw(&ty) {
        return true;
    }
    // A boxed union of only scalars, literals and `Null` is tracked too: its payload needs no release, but its box is a
    // fresh 16-byte shell unless the scalar is in the small-int cache (`lin_box_int32`). A flat `Scalar | Null`
    // (`Repr::FlatNullable`) has no box at all.
    is_tracked_ty(&ty) && matches!(func.repr_of(t), crate::repr::Repr::Boxed(_) | crate::repr::Repr::Unknown | crate::repr::Repr::FlatBox { .. })
}

fn is_heap(func: &LinFunction, t: Temp) -> bool {
    func.temp_types.get(&t).map(counted_rc_ty).unwrap_or(false)
}

/// The temps that hold one of the program's string constants (or `null`) on every path that reaches
/// them: a literal, a copy of one, a conversion between the string types, or a merge of only these.
/// A constant is immortal, so there is no count to manage for them.
pub(crate) fn constant_strings(func: &LinFunction) -> HashSet<Temp> {
    let string = |ty: &Type| matches!(ty, Type::Str | Type::StrLit(_) | Type::Null) || crate::lit_erase::is_str_lit_enum(ty);
    // Start from every temp that could be one, then strike those with a definition that is not.
    let mut found: HashSet<Temp> = HashSet::new();
    let mut struck: HashSet<Temp> = func.params.iter().map(|(t, _)| *t).collect();
    let mut sources: Vec<(Temp, Vec<Temp>)> = Vec::new();
    for i in func.blocks.iter().flat_map(|b| &b.instructions) {
        let from = match i {
            Instruction::Const { val: crate::ir::Const::Str(_) | crate::ir::Const::Null, .. } => Some(vec![]),
            Instruction::Copy { src, .. } | Instruction::Bind { src, .. } => Some(vec![*src]),
            Instruction::Coerce { src, from_ty, to_ty, .. } if string(from_ty) && string(to_ty) => Some(vec![*src]),
            Instruction::Phi { ty, incomings, .. } if string(ty) => Some(incomings.iter().map(|(t, _)| *t).collect()),
            _ => None,
        };
        for d in crate::liveness::instr_use_def(i).1 {
            match &from {
                Some(from) => {
                    found.insert(d);
                    sources.push((d, from.clone()));
                }
                None => {
                    struck.insert(d);
                }
            }
        }
    }
    found.retain(|t| !struck.contains(t));
    loop {
        let before = found.len();
        for (d, from) in &sources {
            if found.contains(d) && !from.iter().all(|t| found.contains(t)) {
                found.remove(d);
            }
        }
        if found.len() == before {
            return found;
        }
    }
}

// ---- alias classes ----------------------------------------------------------------------------

struct Classes {
    parent: HashMap<Temp, Temp>,
}

impl Classes {
    fn find(&mut self, t: Temp) -> Temp {
        let p = *self.parent.get(&t).unwrap_or(&t);
        if p == t {
            return t;
        }
        let r = self.find(p);
        self.parent.insert(t, r);
        r
    }
    fn union(&mut self, a: Temp, b: Temp) {
        let ra = self.find(a);
        let rb = self.find(b);
        if ra != rb {
            self.parent.insert(rb, ra);
        }
    }
}

/// A `Scalar | Null` crossing (`ConvKind::FlatUnionBox` out of one, `FlatUnionUnbox` into one) between two BOXED temps:
/// codegen boxes or unboxes only a flat `{ i1, i64 }` operand, so a box is carried as the same `TaggedVal*`, one alias
/// class. (The conversion table assumes the flat form; which temps are flat is `repr::mark_flat_nullable`'s decision.)
pub(crate) fn boxed_flat_union_crossing(func: &LinFunction, dst: Temp, src: Temp, from: &Type, to: &Type) -> bool {
    matches!(conv::plan(from, to), Some(conv::ConvKind::FlatUnionBox | conv::ConvKind::FlatUnionUnbox))
        && !func.repr_of(src).is_flat_nullable()
        && !func.repr_of(dst).is_flat_nullable()
        && is_tracked_temp(func, src)
        && is_tracked_temp(func, dst)
}

/// A scalar or `Null` (untracked) boxed into a boxed `Scalar | Null` temp (`ConvKind::FlatUnionUnbox` with a boxed
/// destination): a new box (`lin_box_int32`), or a cached small-int / null box whose release is a no-op.
pub(crate) fn scalar_into_boxed_flat_union(func: &LinFunction, dst: Temp, src: Temp, from: &Type, to: &Type) -> bool {
    matches!(conv::plan(from, to), Some(conv::ConvKind::FlatUnionUnbox))
        && !func.repr_of(dst).is_flat_nullable()
        && is_tracked_temp(func, dst)
        && !is_tracked_temp(func, src)
}

/// The two temps an instruction makes one alias class: a `Copy`, a `Bind`, or a `Coerce` that carries the same counted
/// value (or the same box) through.
pub(crate) fn alias_pair(func: &LinFunction, instr: &Instruction) -> Option<(Temp, Temp)> {
    match instr {
        Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => Some((*dst, *src)),
        Instruction::Coerce { dst, src, from_ty, to_ty }
            if !fills_pair(func, *dst, *src)
                && (coerce_is_one_class(func, *src, from_ty, to_ty) || boxed_flat_union_crossing(func, *dst, *src, from_ty, to_ty)) =>
        {
            Some((*dst, *src))
        }
        _ => None,
    }
}

/// Whether a `Coerce` of `src` into `dst` builds a pair from a value that is not one. The pair then has a
/// reference of its own, or holds what was built for it.
fn fills_pair(func: &LinFunction, dst: Temp, src: Temp) -> bool {
    matches!(func.repr_of(dst), crate::repr::Repr::FlatBox { .. }) && !matches!(func.repr_of(src), crate::repr::Repr::FlatBox { .. })
}

/// A `Coerce` whose result is the same counted value as its source: one alias class.
fn coerce_is_one_class(func: &LinFunction, src: Temp, from_ty: &Type, to_ty: &Type) -> bool {
    // A `S | Null` node narrowed to `S` is the same node, released through whichever of the two temps lives last.
    let node_narrowing = crate::lower::is_nullable_sum(from_ty) && crate::repr::sum_type_eligible(to_ty);
    conv::aliases_source(from_ty, to_ty)
        && is_tracked_ty(from_ty)
        && (is_tracked_ty(to_ty) || node_narrowing)
        && !conv::named_record_projection_is_fresh(from_ty, to_ty)
        && !conv::nullable_record_projection_is_fresh(&func.repr_of(src), from_ty, to_ty)
}

fn build_classes(func: &LinFunction) -> Classes {
    let mut c = Classes { parent: HashMap::new() };
    for b in &func.blocks {
        for i in &b.instructions {
            if let Some((a, b)) = alias_pair(func, i) {
                c.union(a, b);
            }
        }
    }
    c
}

/// A `S | Null` node narrowed to `S` is the same node: joins the two into one class, and returns the narrowed temps.
/// A consuming use of one takes its class's reference (see [`consumes_node`]); no other sum node is counted.
fn join_narrowed_nodes(func: &LinFunction, c: &mut Classes) -> HashSet<Temp> {
    let mut narrowed = HashSet::new();
    for i in func.blocks.iter().flat_map(|b| &b.instructions) {
        if let Instruction::Coerce { dst, src, from_ty, to_ty } = i {
            if crate::lower::is_nullable_sum(from_ty)
                && crate::repr::sum_type_eligible(to_ty)
                && conv::aliases_source(from_ty, to_ty)
                && func.repr_of(*src).nullable_sumnode_sum_ty().is_some()
            {
                c.union(*dst, *src);
                narrowed.insert(*dst);
            }
        }
    }
    narrowed
}

/// Whether a consuming use of `t` moves a counted node: a narrowed node the ownership pass took.
fn consumes_node(cx: &Cx, st: &State, t: Temp) -> bool {
    cx.narrowed_nodes.contains(&t) && cx.func.rc_taken.contains(&t) && st.contains_key(&cx.rep(t))
}

// ---- the per-function analysis ----------------------------------------------------------------

struct Cx<'a> {
    func: &'a LinFunction,
    /// The module's call effects (which calls provably leave the heap alone).
    writes: &'a crate::rc_elide::Writes,
    /// Built when a view is first found to outlive a write (`append_borrow::Keeps`).
    keeps: std::cell::OnceCell<crate::append_borrow::Keeps<'a>>,
    stores: &'a Stores,
    /// Each borrowed read out of a container: (the read, its container).
    views: Vec<(Temp, Temp)>,
    /// The same by the read's class, to follow a container which is itself a read to the one it came out of.
    holders: HashMap<Temp, Temp>,
    /// Each read of a mutable module slot that holds a managed value: (the read, the slot). The slot owns the value, so
    /// the read is only valid until something assigns that slot.
    slot_views: Vec<(Temp, usize)>,
    /// The `Copy` / `Bind` / aliasing-`Coerce` class mates of each view, by class representative: the view is still
    /// needed while any of them is live, not only the read temp itself.
    view_mates: HashMap<Temp, Vec<Temp>>,
    /// Class representatives of containers this function allocated that never leave it.
    local_containers: HashSet<Temp>,
    facts: crate::rc_insert::Facts<'a>,
    cls: std::cell::RefCell<Classes>,
    live: Liveness,
    /// Liveness with each phi kept as a bare definition of its result (its operands are uses on their own edges):
    /// what is live just after a block's phis, with the phi results themselves defined and not live around a loop.
    live_phi: Liveness,
    phis_of: HashMap<BlockId, usize>,
    /// Boxes made by a `Box` conversion of an existing value: they alias that value's payload, so
    /// freeing the shell moves nothing to an unbox of it.
    shell_boxes: HashSet<Temp>,
    /// For [`unwind_cleanup_sets`] only: the boxed-union merge results the function releases itself. The model does
    /// not otherwise follow a merged box (see `apply_phis`), which would leave a loop-carried accumulator or the
    /// value of an `if` out of the cleanup.
    released_merges: HashSet<Temp>,
    /// The `CloneBox`es handed to one of [`Cx::released_merges`], counted for the same reason.
    merged_clones: HashSet<Temp>,
    /// Computing [`unwind_cleanup_sets`] rather than verifying.
    for_unwind: bool,
    /// Boxed unions the function `Retain`s directly: a retain on a box retains its payload, which an
    /// unbox alias of that box may then consume, so such an alias is not followed.
    retained_boxes: HashSet<Temp>,
    /// Set while the final per-block pass runs for [`unwind_cleanup_sets`]: `run_block` then records, at each
    /// instruction that may fault, the references the function still holds if that instruction unwinds.
    unwind_on: std::cell::Cell<bool>,
    unwind: std::cell::RefCell<HashMap<(BlockId, usize), Vec<UnwindRelease>>>,
    unwind_facts: std::cell::OnceCell<UnwindFacts>,
    /// The boxes a `Coerce` makes of a scalar (an `AnyVal` operand): a real allocation the function owns until a
    /// `Release`, a store or a return takes it. `AnyVal` itself is not a tracked type, so these are the one kind of
    /// untyped box the model counts.
    scalar_boxes: HashSet<Temp>,
    /// See [`join_narrowed_nodes`].
    narrowed_nodes: HashSet<Temp>,
}

/// Per-function facts [`record_unwind`] looks up at every instruction.
struct UnwindFacts {
    /// Temps some `Release` takes a reference from.
    released: HashSet<Temp>,
    /// The cells a `MakeCell` makes and a `FreeCell` frees, with their content type and whether they are stack cells.
    cells: Vec<(Temp, Type, bool)>,
    /// The members of each alias class, by representative.
    members: HashMap<Temp, Vec<Temp>>,
    /// Liveness of the function as it is, where a phi operand is a use on the edge out of its predecessor.
    live_edges: Liveness,
}

impl<'a> Cx<'a> {
    fn rep(&self, t: Temp) -> Temp {
        self.cls.borrow_mut().find(t)
    }
}

struct Sink<'a> {
    out: &'a mut Vec<ExactViolation>,
    collect: bool,
}

/// A short description of the instruction that defines `t` (for the report).
fn def_desc(func: &LinFunction, t: Temp) -> String {
    for b in &func.blocks {
        for i in &b.instructions {
            if instr_use_def(i).1.contains(&t) {
                let d = format!("{i:?}");
                let head: String = d.chars().take_while(|c| c.is_alphanumeric()).collect();
                let extra = match i {
                    Instruction::Call { callee: CallTarget::Named(n), .. } => format!(" {n}"),
                    Instruction::Call { callee: CallTarget::Direct(f), .. } => format!(" #{}", f.0),
                    Instruction::CallIntrinsic { intrinsic, .. } => format!(" {}", format!("{intrinsic:?}").chars().take_while(|c| c.is_alphanumeric()).collect::<String>()),
                    Instruction::Coerce { from_ty, to_ty, .. } => format!(" {:?}", conv::plan(from_ty, to_ty)),
                    _ => String::new(),
                };
                return format!("{head}{extra}");
            }
        }
    }
    if func.params.iter().any(|(p, _)| *p == t) {
        return "param".into();
    }
    "?".into()
}

impl Sink<'_> {
    fn push(&mut self, func: &LinFunction, block: BlockId, temp: Temp, kind: ExactKind, detail: String) {
        if self.collect {
            let detail = format!("{detail} [def: {}]", def_desc(func, temp));
            self.out.push(ExactViolation { func: fname(func), block: block.0, temp, kind, detail });
        }
    }
}

pub(crate) fn successors(term: &Terminator) -> Vec<BlockId> {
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

fn verify_fn(func: &LinFunction, writes: &crate::rc_elide::Writes, stores: &Stores, out: &mut Vec<ExactViolation>, cov: &mut Coverage) {
    verify_fn_with(func, writes, stores, out, cov, None, None);
}

fn verify_fn_with(
    func: &LinFunction,
    writes: &crate::rc_elide::Writes,
    stores: &Stores,
    out: &mut Vec<ExactViolation>,
    cov: &mut Coverage,
    mut unwind_out: Option<&mut HashMap<(BlockId, usize), Vec<UnwindRelease>>>,
    cap_override: Option<usize>,
) {
    if func.blocks.is_empty() {
        return;
    }
    let mut cls0 = build_classes(func);
    // The unwind sets leave sum nodes to `sum_unwind`.
    let narrowed_nodes = if unwind_out.is_none() { join_narrowed_nodes(func, &mut cls0) } else { HashSet::new() };
    let (views, local_containers) = view_links(func, &mut cls0);
    let view_mates = {
        let reps: HashSet<Temp> = views.iter().map(|(v, _)| cls0.find(*v)).collect();
        let mut m: HashMap<Temp, Vec<Temp>> = reps.iter().map(|r| (*r, vec![*r])).collect();
        let keys: Vec<Temp> = cls0.parent.keys().copied().collect();
        for t in keys {
            let r = cls0.find(t);
            if t != r {
                if let Some(ms) = m.get_mut(&r) {
                    ms.push(t);
                }
            }
        }
        m
    };
    let slot_views: Vec<(Temp, usize)> = func
        .blocks
        .iter()
        .flat_map(|b| b.instructions.iter())
        .filter_map(|i| match i {
            Instruction::GlobalValGet { dst, slot, ty, immutable: false } if is_tracked_temp(func, *dst) && crate::rc_insert::managed_ty(ty) => Some((*dst, *slot)),
            _ => None,
        })
        .collect();
    let released_merges = if unwind_out.is_some() { released_merges(func, &mut cls0) } else { HashSet::new() };
    let merged_clones = clones_into(func, &released_merges);
    let cx = Cx {
        for_unwind: unwind_out.is_some(),
        merged_clones,
        func,
        writes,
        stores,
        holders: views.iter().map(|&(v, c)| (cls0.find(v), c)).collect(),
        views,
        slot_views,
        view_mates,
        local_containers,
        facts: crate::rc_insert::Facts::new(func),
        cls: std::cell::RefCell::new(cls0),
        released_merges,
        // Liveness with the phis removed: a phi operand is a use on its own edge, not in the merge
        // block, so counting it there makes every loop-carried incoming look live around the loop.
        live: {
            let mut f2 = func.clone();
            for b in &mut f2.blocks {
                b.instructions.retain(|i| !matches!(i, Instruction::Phi { .. }));
                b.instr_spans.clear();
            }
            Liveness::compute(&f2)
        },
        live_phi: Liveness::compute(func),
        phis_of: func
            .blocks
            .iter()
            .map(|b| (b.id, b.instructions.iter().take_while(|i| matches!(i, Instruction::Phi { .. })).count()))
            .collect(),
        retained_boxes: func
            .blocks
            .iter()
            .flat_map(|b| b.instructions.iter())
            .filter_map(|i| match i {
                Instruction::Retain { val, ty } if lin_check::classify::classify(ty).is_boxed_union() => Some(*val),
                _ => None,
            })
            .collect(),
        shell_boxes: func
            .blocks
            .iter()
            .flat_map(|b| b.instructions.iter())
            .filter_map(|i| match i {
                Instruction::Coerce { dst, from_ty, to_ty, .. }
                    if matches!(conv::plan(from_ty, to_ty), Some(conv::ConvKind::Box)) =>
                {
                    Some(*dst)
                }
                _ => None,
            })
            .collect(),
        unwind_on: std::cell::Cell::new(false),
        keeps: Default::default(),
        unwind: std::cell::RefCell::new(HashMap::new()),
        unwind_facts: std::cell::OnceCell::new(),
        scalar_boxes: scalar_box_temps(func),
        narrowed_nodes,
    };

    let entry = func.blocks[0].id;
    let mut preds: HashMap<BlockId, Vec<BlockId>> = HashMap::new();
    let mut reachable: HashSet<BlockId> = HashSet::new();
    let mut q = VecDeque::new();
    reachable.insert(entry);
    q.push_back(entry);
    while let Some(bid) = q.pop_front() {
        if let Some(b) = func.block(bid) {
            for s in successors(&b.terminator) {
                preds.entry(s).or_default().push(bid);
                if reachable.insert(s) {
                    q.push_back(s);
                }
            }
        }
    }
    let order: Vec<BlockId> = func.blocks.iter().map(|b| b.id).filter(|id| reachable.contains(id)).collect();

    // Function-entry state: every parameter is a borrow, a function-typed one included (the caller keeps its
    // reference across the call; a callee that keeps a callback retains it first).
    let mut init = State::new();
    for (t, ty) in &func.params {
        if is_tracked_ty(ty) && (counted_rc_ty(ty) || matches!(func.repr_of(*t), crate::repr::Repr::Boxed(_) | crate::repr::Repr::Unknown | crate::repr::Repr::FlatBox { .. })) {
            init.insert(cx.rep(*t), Acct::View(0));
        }
    }

    let mut entry_state: HashMap<BlockId, State> = HashMap::new();
    entry_state.insert(entry, init);
    let mut work: VecDeque<BlockId> = VecDeque::new();
    work.push_back(entry);
    let mut guard = 0usize;
    let cap = cap_override.unwrap_or_else(|| order.len().saturating_mul(64).max(256));
    let mut converged = true;
    while let Some(bid) = work.pop_front() {
        guard += 1;
        if guard > cap {
            converged = false;
            break;
        }
        let st = entry_state.get(&bid).cloned().unwrap_or_default();
        let mut sink = Sink { out: &mut Vec::new(), collect: false };
        let exit = run_block(&cx, func.block(bid).unwrap(), st, &mut sink);
        for s in successors(&func.block(bid).unwrap().terminator) {
            let edge = apply_phis(&cx, s, bid, &exit);
            let mut new = entry_state.get(&s).cloned();
            let changed = match &mut new {
                None => {
                    entry_state.insert(s, edge);
                    true
                }
                Some(cur) => {
                    let before = cur.clone();
                    join_into(cur, &edge);
                    if *cur != before {
                        entry_state.insert(s, cur.clone());
                        true
                    } else {
                        false
                    }
                }
            };
            if changed && !work.contains(&s) {
                work.push_back(s);
            }
        }
    }

    if let Some(sets) = unwind_out.as_deref_mut() {
        // Counts from a fixpoint that did not settle may be too high, and releasing a reference the frame does not
        // hold is a double free: such a function gets no cleanup (a leak is safer).
        if !converged || order.iter().any(|b| !entry_state.contains_key(b)) {
            return;
        }
        cx.unwind_on.set(true);
        for &bid in &order {
            let st = entry_state.get(&bid).cloned().unwrap_or_default();
            let mut sink = Sink { out: &mut Vec::new(), collect: false };
            let _ = run_block(&cx, func.block(bid).unwrap(), st, &mut sink);
        }
        *sets = cx.unwind.take();
        return;
    }

    let trace_fn = std::env::var("LIN_RC_EXACT_TRACE").ok();
    let mut classes_seen: HashSet<Temp> = HashSet::new();
    let mut tracked: HashSet<Temp> = HashSet::new();
    for &bid in &order {
        let st = entry_state.get(&bid).cloned().unwrap_or_default();
        if trace_fn.as_deref().is_some_and(|w| fname(func) == w) {
            let mut v: Vec<_> = st.iter().map(|(t, a)| format!("t{}={a:?}", t.0)).collect();
            v.sort();
            eprintln!("[rc-exact-trace] {} block {} entry: {}", fname(func), bid.0, v.join(" "));
        }
        let mut sink = Sink { out, collect: true };
        let _ = run_block(&cx, func.block(bid).unwrap(), st, &mut sink);
    }
    for (t, ty) in &func.temp_types {
        if counted_rc_ty(ty) {
            classes_seen.insert(cx.rep(*t));
        }
    }
    for st in entry_state.values() {
        for t in st.keys() {
            tracked.insert(*t);
        }
    }
    cov.heap_classes += classes_seen.len();
    cov.tracked_classes += classes_seen.intersection(&tracked).count();
}

/// The phi results some `Release` names, by themselves or by another name of the same reference (`classes`).
fn released_merges(func: &LinFunction, classes: &mut Classes) -> HashSet<Temp> {
    let instructions = || func.blocks.iter().flat_map(|b| b.instructions.iter());
    let released: HashSet<Temp> = instructions()
        .filter_map(|i| match i {
            Instruction::Release { val, .. } => Some(classes.find(*val)),
            _ => None,
        })
        .collect();
    instructions()
        .filter_map(|i| match i {
            Instruction::Phi { dst, .. } if released.contains(&classes.find(*dst)) => Some(*dst),
            _ => None,
        })
        .collect()
}

/// The `CloneBox` results that are incoming values of one of `merges`.
fn clones_into(func: &LinFunction, merges: &HashSet<Temp>) -> HashSet<Temp> {
    let instructions = || func.blocks.iter().flat_map(|b| b.instructions.iter());
    let incoming: HashSet<Temp> = instructions()
        .filter_map(|i| match i {
            Instruction::Phi { dst, incomings, .. } if merges.contains(dst) => Some(incomings.iter().map(|(t, _)| *t)),
            _ => None,
        })
        .flatten()
        .collect();
    instructions()
        .filter_map(|i| match i {
            Instruction::CloneBox { dst, .. } if incoming.contains(dst) => Some(*dst),
            _ => None,
        })
        .collect()
}

/// The state entering `succ` along the edge from `pred`: the `Phi`s at the top of `succ` take their
/// incoming value for this edge.
fn apply_phis(cx: &Cx, succ: BlockId, pred: BlockId, exit: &State) -> State {
    let nphi = cx.phis_of.get(&succ).copied().unwrap_or(0);
    if nphi == 0 {
        return exit.clone();
    }
    let mut st = exit.clone();
    let block = cx.func.block(succ).unwrap();
    let live_after = cx.live_phi.live_before(succ, if nphi < block.instructions.len() { nphi } else { 0 });
    // Read every incoming before writing any phi result (parallel-copy semantics).
    let mut results: Vec<(Temp, Option<Acct>, Option<Temp>)> = Vec::new();
    for i in &block.instructions[..nphi] {
        if let Instruction::Phi { dst, incomings, .. } = i {
            let inc = incomings.iter().find(|(_, b)| *b == pred).map(|(t, _)| *t);
            match inc {
                Some(t) if cx.rep(t) == cx.rep(*dst) => {
                    // A loop-carried value that comes back around as itself (`m = phi(m0, m)` over a map updated in
                    // place): the same value, so its count carries through the back edge unchanged.
                    let a = exit.get(&cx.rep(t)).copied();
                    let merge_box = !counted_rc_ty(&ty_of(cx.func, *dst)) && !cx.released_merges.contains(dst);
                    results.push((*dst, if merge_box { None } else { a }, None));
                }
                Some(t) => {
                    let r = cx.rep(t);
                    let a = exit.get(&r).copied();
                    // The incoming value stays live after the merge (its own scope still releases it):
                    // the result is a borrowed view, unless the incoming holds a spare reference (an
                    // owning read retained for the merged value), which is handed to the result.
                    // Liveness is per ALIAS CLASS: an incoming whose own temp is dead but whose class mate lives on (a
                    // narrowing `Coerce` of `m[k]` that is released after the merge, #338) does not give up the class's
                    // whole count: only the one reference the merged value is handed moves.
                    let moved = !live_after.iter().any(|x| cx.rep(x) == r) && a.is_some();
                    let given = if moved {
                        // A merged value no longer aliases a particular box: its retained references stand alone.
                        match a {
                            Some(Acct::Alias(_, n)) => Some(Acct::View(n)),
                            other => other,
                        }
                    } else {
                        match a {
                            Some(Acct::View(n)) if n >= 1 => {
                                st.insert(r, Acct::View(n - 1));
                                Some(Acct::Held(1))
                            }
                            Some(Acct::Held(n)) if n >= 2 => {
                                st.insert(r, Acct::Held(n - 1));
                                Some(Acct::Held(1))
                            }
                            Some(_) => Some(Acct::View(0)),
                            None => None,
                        }
                    };
                    // A merged boxed union is not followed through the merge: codegen forwards or clones
                    // the box per path (the lowerer then clones before returning), so the count of the
                    // merge box is not an IR fact. The incoming that was moved in is simply dropped.
                    let merge_box = !counted_rc_ty(&ty_of(cx.func, *dst))
                        && !cx.scalar_boxes.contains(dst)
                        && !cx.released_merges.contains(dst);
                    results.push((*dst, if merge_box { None } else { given }, if moved { Some(r) } else { None }));
                }
                None => results.push((*dst, None, None)),
            }
        }
    }
    for (dst, a, moved_from) in results {
        let d = cx.rep(dst);
        if let Some(r) = moved_from {
            if r != d {
                if a.is_none() {
                    st.remove(&r);
                } else {
                    st.insert(r, Acct::View(0));
                }
            }
        }
        match a {
            Some(a) => {
                st.insert(d, a);
            }
            None => {
                st.remove(&d);
            }
        }
    }
    st
}

// ---- transfer ---------------------------------------------------------------------------------

fn define(cx: &Cx, st: &mut State, dst: Temp, acct: Acct, block: &BasicBlock, sink: &mut Sink) {
    let d = cx.rep(dst);
    if let Some(Acct::Held(n) | Acct::View(n) | Acct::Alias(_, n)) = st.get(&d).copied() {
        if n > 0 {
            sink.push(
                cx.func,
                block.id,
                dst,
                ExactKind::Leak,
                format!("t{} is redefined while still holding {n} reference(s): the previous value is never released (a per-iteration leak)", dst.0),
            );
        }
    }
    st.insert(d, acct);
}

fn read(cx: &Cx, st: &State, t: Temp, block: &BasicBlock, sink: &mut Sink, what: &str) {
    if matches!(st.get(&cx.rep(t)), Some(Acct::Dead)) {
        sink.push(cx.func, block.id, t, ExactKind::UseAfterRelease, format!("t{} is read by {what} after it was fully released on this path", t.0));
    }
}

/// Take one reference from `t` (a release, or a consuming use).
fn take(cx: &Cx, st: &mut State, t: Temp, block: &BasicBlock, sink: &mut Sink, what: &str, release: bool) {
    let r = cx.rep(t);
    match st.get(&r).copied() {
        Some(Acct::Held(n)) => {
            let nn = n - 1;
            st.insert(r, if nn > 0 { Acct::Held(nn) } else if release { Acct::Dead } else { Acct::View(0) });
            if nn == 0 {
                box_gone(st, r);
            }
        }
        Some(Acct::View(n)) if n >= 1 => {
            st.insert(r, Acct::View(n - 1));
        }
        Some(Acct::Alias(b, n)) if n >= 1 => {
            st.insert(r, Acct::Alias(b, n - 1));
        }
        // A `$dps` entry releases a record it never owned a reference to: the destination the caller provided is
        // the caller's reference, which the entry may drop and rebuild into (the caller's frame owns the storage).
        Some(Acct::View(_)) | Some(Acct::Alias(_, _)) | Some(Acct::Shell)
            if release
                && cx.func.name.as_deref().is_some_and(crate::dps::is_dps_name)
                && crate::dps::is_dps_record_type(&ty_of(cx.func, t)) => {}
        Some(Acct::View(_)) | Some(Acct::Alias(_, _)) | Some(Acct::Shell) => {
            let kind = if release { ExactKind::ReleaseUnowned } else { ExactKind::ConsumeUnowned };
            sink.push(
                cx.func,
                block.id,
                t,
                kind,
                format!("t{} is {} by {what} but the function holds no reference to it (a borrowed value that was never retained)", t.0, if release { "released" } else { "consumed" }),
            );
        }
        Some(Acct::Dead) => {
            let kind = if release { ExactKind::ReleaseUnowned } else { ExactKind::UseAfterRelease };
            sink.push(cx.func, block.id, t, kind, format!("t{} is {} by {what} after it was already fully released", t.0, if release { "released again" } else { "consumed" }));
        }
        Some(Acct::Conflict) => {
            sink.push(cx.func, block.id, t, ExactKind::PathDependent, format!("t{} is {} by {what} but its held count differs between the paths reaching here", t.0, if release { "released" } else { "consumed" }));
            st.insert(r, Acct::View(0));
        }
        None => {}
    }
}

/// The box `b` no longer owns its payload reference (released in full or handed on): aliases of its
/// payload become ordinary views.
fn box_gone(st: &mut State, b: Temp) {
    for a in st.values_mut() {
        if let Acct::Alias(x, n) = *a {
            if x == b {
                *a = Acct::View(n);
            }
        }
    }
}

/// The box `b`'s 16-byte shell is freed without releasing its payload: the payload reference moves
/// to the aliases of that payload.
fn shell_free(cx: &Cx, st: &mut State, b: Temp, block: &BasicBlock, sink: &mut Sink) {
    let r = cx.rep(b);
    // A plain `*SumNode` has no shell: codegen turns its `FreeBoxShell` into a release of the temp's own
    // reference (a no-op for an identity coerce, which owns none), so model it as a (lenient) release.
    if cx.func.repr_of(b).sumnode_sum_ty().is_some() {
        lenient_drop(st, r);
        return;
    }
    match st.get(&r).copied() {
        Some(Acct::Held(_)) => {
            st.insert(r, Acct::Dead);
            for a in st.values_mut() {
                if let Acct::Alias(x, n) = *a {
                    if x == r {
                        *a = Acct::Held(n + 1);
                    }
                }
            }
        }
        Some(Acct::Shell) => {
            st.insert(r, Acct::Dead);
        }
        Some(Acct::View(_)) | Some(Acct::Alias(_, _)) => {
            sink.push(cx.func, block.id, b, ExactKind::ReleaseUnowned, format!("the shell of t{} is freed but the function does not own that box", b.0));
        }
        _ => {}
    }
}

/// Hand a reference on without judging the balance (guarded frees, tail-call transfers).
fn lenient_drop(st: &mut State, r: Temp) {
    match st.get(&r).copied() {
        Some(Acct::Held(n)) => {
            st.insert(r, if n > 1 { Acct::Held(n - 1) } else { Acct::View(0) });
            if n <= 1 {
                box_gone(st, r);
            }
        }
        Some(Acct::Alias(b, n)) => {
            st.insert(r, Acct::Alias(b, (n - 1).max(0)));
        }
        Some(Acct::View(n)) => {
            st.insert(r, Acct::View((n - 1).max(0)));
        }
        _ => {}
    }
}

fn consume_if_heap(cx: &Cx, st: &mut State, t: Temp, block: &BasicBlock, sink: &mut Sink, what: &str) {
    if is_heap(cx.func, t) || consumes_node(cx, st, t) {
        take(cx, st, t, block, sink, what, false);
    }
}

/// Whether an `Index` result is a fresh +1 (rather than an interior borrow). A boxed-union result
/// follows the intrinsic table's `index_result_convention`; a CONCRETE refcounted result is borrowed
/// (the lowerer retains and registers it itself) except where codegen projects/materialises it into a
/// new value: a packed record or record array, a sum node, a nullable record, or a union-receiver
/// string-key read (`lower::expr`, the `Index` arm: `union_str_key_owned`, `result_is_fresh_owned`).
pub(crate) fn index_result_fresh(obj_ty: &Type, key_ty: &Type, result_ty: &Type) -> bool {
    use crate::lower::{is_nullable_sealed_record, is_nullable_sum, is_sealed_scalar_array, is_sealed_scalar_repr};
    // A packed sealed record that still reaches `Index` is read through a RUNTIME key (a constant key
    // was fused to a field read): codegen reads the field by name and hands back an owned value of
    // any type. This is the TYPE-level fact, for the passes that run before representations exist
    // (lowerer, redundant-read). Passes that have `func.repr` (rc_insert, rc_exact) use
    // `index_instr_fresh`, which gates the same case on the repr codegen actually dispatches on.
    if is_sealed_scalar_repr(obj_ty) || open_object_sealed_read(obj_ty, key_ty, result_ty) || open_record_slot_read(obj_ty, result_ty) {
        return true;
    }
    if lin_check::classify::classify(result_ty).is_boxed_union() {
        // A string-key read of `R | Null` (raw or boxed receiver) hands back a fresh +1 box on every path; the
        // type-level passes (redundant-read) must not treat it as a borrowed interior pointer (#568).
        if is_nullable_sealed_record(obj_ty) && matches!(key_ty, Type::Str | Type::StrLit(_)) {
            return true;
        }
        // A sum node (or `S | Null`) read at a string key: codegen materialises the node, looks the key up
        // and clones the entry into a fresh +1 box.
        if crate::repr::sum_type_eligible(obj_ty) || is_nullable_sum(obj_ty) {
            return true;
        }
        // A sum-typed field read out of a record held as a boxed map (`cursor["node"]`): codegen's
        // `sumnode_project_from_boxed` hands back a new +1 node on both arms (it retains a stored keep-packed
        // node and projects a fresh one from a materialised map).
        if matches!(obj_ty, Type::Object { .. }) && crate::repr::sum_type_eligible(result_ty) && open_object_key_ty(key_ty) {
            return true;
        }
        return index_result_convention(obj_ty, key_ty) == Convention::Own;
    }
    (is_sealed_scalar_repr(result_ty)
        && (index_result_convention(obj_ty, key_ty) == Convention::Own
            || (matches!(obj_ty, Type::Map { .. }) && !lin_check::classify::classify(result_ty).is_boxed_union())))
        // An inner packed array read out of an OUTER ARRAY (`runs[i]` over `T[][]`) is the element
        // pointer itself, borrowed (the lowerer retains it); only a map/object receiver projects one.
        || (is_sealed_scalar_array(result_ty) && !matches!(obj_ty, Type::Array(_) | Type::FixedArray(_)))
        || is_nullable_sealed_record(result_ty)
        || is_nullable_sum(result_ty)
        || crate::repr::sum_type_eligible(result_ty)
        || (lin_check::classify::classify(obj_ty).is_boxed_union()
            && open_object_key_ty(key_ty))
        // An `AnyVal` receiver read at an integer key (`lin_union_get_int`, an owned box) at a concrete heap type: codegen's
        // `finish_owned_box_result` unboxes it and takes the payload's own +1 before dropping the box. An array pattern over
        // a boxed scrutinee reads its elements this way (`is [a, _]` over `String[]`); calling it a borrow leaked each (#539).
        // Every heap-pointer result is retained there (codegen's `result_is_heap_pointer`), and an `IntLit` key indexes too.
        || (obj_ty.is_any_val() && !crate::lower::is_union_ty(key_ty) && (key_ty.is_integer() || matches!(key_ty, Type::IntLit(_)))
            && matches!(result_ty, Type::Str | Type::StrLit(_) | Type::Array(_) | Type::FixedArray(_) | Type::Object { .. } | Type::Map { .. }
                | Type::Function { .. } | Type::Shared(_) | Type::Stream(_) | Type::Promise(_) | Type::Opaque(..)))
        || array_open_object_elem_read(obj_ty, result_ty)
        || index_tagged_open_object_field_read(obj_ty, key_ty, result_ty)
}

/// [`tagged_open_object_field_read`] for a read that reaches `Index` (the key is an expression, so only its
/// type is known): a record whose field of the result's type is held in a tagged slot, read at a string key.
pub(crate) fn index_tagged_open_object_field_read(obj_ty: &Type, key_ty: &Type, result_ty: &Type) -> bool {
    open_object_key_ty(key_ty)
        && matches!(obj_ty, Type::Object { fields, .. } if fields.values().any(|t| t == result_ty && t.is_sealed_tagged_field()))
        && open_object_result(result_ty)
}

/// An OPEN-object element read out of an array (`rs[i]` over `{ "b": Int32 }[]`): codegen reads the element box
/// and unboxes it through `lin_union_force_to_map` (`unbox_tagged_val_to_type`), which hands back a FRESH +1 map:
/// it retains a `TAG_MAP` element and builds a new map from a packed `TAG_RECORD` one (a sealed-record array boxed
/// to the open element type, #507). Modelled as a borrowed view, the map was never released: a leaked reference
/// per read, and for a `TAG_RECORD` element a whole map.
pub(crate) fn array_open_object_elem_read(obj_ty: &Type, result_ty: &Type) -> bool {
    matches!(obj_ty, Type::Array(_) | Type::FixedArray(_)) && open_object_result(result_ty)
}

/// An OPEN-object read out of a record's TAGGED slot (`r["x"]` over `{ "x": { "b": Int32 } }` with an unsealed `x`):
/// codegen unboxes the slot through `lin_union_force_to_map` (`tagged_slot_read_as` → `unbox_tagged_val_to_type`),
/// a FRESH +1 map, exactly like [`array_open_object_elem_read`]. `rc_insert` defines it owned and the exact model holds it.
pub(crate) fn tagged_open_object_field_read(obj_ty: &Type, field: &str, result_ty: &Type) -> bool {
    matches!(obj_ty, Type::Object { fields, .. } if fields.get(field).is_some_and(|t| t.is_sealed_tagged_field()))
        && open_object_result(result_ty)
}

fn open_object_result(result_ty: &Type) -> bool {
    matches!(result_ty, Type::Object { sealed: false, .. })
        && !crate::lower::is_sealed_scalar_repr(result_ty)
        && !crate::repr::sum_type_eligible(result_ty)
}

/// A `FieldGet` of a pure `IntLit`-union field out of a record: the field is stored as an `i32` and codegen boxes it
/// (`lin_box_int32`) into a FRESH `TaggedVal*` the reader owns, not a borrow of the record's slot. It follows
/// `compile_ir_field_get`'s branches: a packed or non-null nullable record (by the object's repr), or a sealed record
/// held boxed, which codegen projects, reads and releases. (A sum node is read by its own branch, and a union-typed
/// object goes through the `Index` path.) `rc_insert` depends on this agreeing with codegen.
pub(crate) fn field_get_fresh(func: &LinFunction, object: Temp, obj_ty: &Type, field: &str) -> bool {
    let r = func.repr_of(object);
    if r.sumnode_sum_ty().is_some() || r.nullable_sumnode_sum_ty().is_some() {
        return false;
    }
    let boxed_sealed = || (!lin_check::classify::classify(obj_ty).is_boxed_union_codegen()).then(|| crate::repr::sealed_fields(obj_ty)).flatten();
    r.packed_struct_fields()
        .or_else(|| r.nullable_record_fields())
        .or_else(boxed_sealed)
        .and_then(|fs| fs.get(field))
        .is_some_and(|t| t.is_pure_int_lit_union())
}

/// [`index_result_fresh`] for a concrete `Index` instruction, for the passes that run on a function with representations
/// (`rc_insert` classes, the `rc_exact` verifier). The sealed runtime-key read is fresh only when codegen takes the
/// materialise-and-clone path, which it selects from the object's REPR (`obj_repr.packed_struct_fields()`, `compile_ir_index`):
/// a sealed-typed receiver that is boxed or map-backed at runtime goes through `lin_map_get`, which BORROWS its slot, so
/// calling that fresh would have `rc_insert` free the map's own slot. `rc_insert` depends on this agreeing with codegen.
pub(crate) fn index_instr_fresh(func: &LinFunction, object: Temp, obj_ty: &Type, key_ty: &Type, result_ty: &Type) -> bool {
    use crate::lower::is_sealed_scalar_repr;
    if func.borrows_record(object, key_ty, result_ty) {
        return false;
    }
    // The receiver's static type may be narrowed from `R | Null` while its value stays the raw nullable
    // record.
    if is_sealed_scalar_repr(obj_ty) {
        let repr = func.repr_of(object);
        return repr.packed_struct_fields().is_some() || repr.nullable_record_fields().is_some();
    }
    // A `Record | Null` receiver carried as a BOX (not the raw nullable-record pointer): codegen counts the type as a
    // union (`is_boxed_union_codegen`) and takes the tag-dispatching string-key path, which normalises both the map and
    // the record arm to an OWNED box. (The type-level `index_result_convention` does not see it as a union.)
    if crate::lower::is_nullable_sealed_record(obj_ty)
        && func.repr_of(object).nullable_record_fields().is_none()
        && lin_check::classify::classify(result_ty).is_boxed_union()
        && open_object_key_ty(key_ty)
    {
        return true;
    }
    // A RAW nullable record read through a runtime string key: codegen reads the field of a present record by name
    // and hands back an owned value (`compile_ir_index`, #568).
    if crate::lower::is_nullable_sealed_record(obj_ty)
        && func.repr_of(object).nullable_record_fields().is_some()
        && matches!(key_ty, Type::Str | Type::StrLit(_))
    {
        return true;
    }
    index_result_fresh(obj_ty, key_ty, result_ty)
}

/// The key types of an OPEN-object field read: every NON-numeric key (`String`, a literal, a union of literals, `AnyVal`, a boxed
/// union). The checker accepts all of them on an open record, and codegen's concrete open-object arm (`compile_ir_index`, after
/// its numeric-key arms) projects the same way for every one of them, so the lowering, the repr seed and the exact model share
/// this one predicate.
pub(crate) fn open_object_key_ty(ty: &Type) -> bool {
    !ty.is_numeric() && !matches!(ty, Type::IntLit(_) | Type::Bool | Type::Null)
}

/// A string-keyed read of a record field of an OPEN (unsealed) object whose result type is a sealed record: the slot holds the
/// boxed map, and codegen's `unbox_tagged_val_to_type` PROJECTS it into a fresh +1 sealed struct (a generic wrapper `{ "v": T }`
/// instantiated with a record, #354). It is not a borrowed interior pointer, whatever the object/map convention says.
pub(crate) fn open_object_sealed_read(obj_ty: &Type, key_ty: &Type, result_ty: &Type) -> bool {
    matches!(obj_ty, Type::Object { .. }) && !crate::lower::is_sealed_scalar_repr(obj_ty)
        && open_object_key_ty(key_ty)
        && (crate::lower::is_sealed_scalar_repr(result_ty) || crate::lower::is_nullable_sealed_record(result_ty))
}

/// A read of a record with no packed layout out of a list, tuple, map or object slot: codegen unboxes it with `lin_union_force_to_map`, which hands
/// back a fresh +1 map.
pub(crate) fn open_record_slot_read(obj_ty: &Type, result_ty: &Type) -> bool {
    matches!(result_ty, Type::Object { .. }) && !crate::lower::is_sealed_scalar_repr(result_ty)
        && !crate::lower::is_sealed_scalar_repr(obj_ty)
}

/// Like [`consume_if_heap`] but also for boxed-union values: an array slot takes the box's payload by a
/// raw copy and leaves the 16-byte shell with the caller (`Acct::Shell` once nothing else is held).
fn consume_if_tracked(cx: &Cx, st: &mut State, t: Temp, block: &BasicBlock, sink: &mut Sink, what: &str) {
    let ty = ty_of(cx.func, t);
    if !is_tracked_ty(&ty) && !cx.scalar_boxes.contains(&t) && !consumes_node(cx, st, t) {
        return;
    }
    let r = cx.rep(t);
    let last = matches!(st.get(&r), Some(Acct::Held(1)));
    take(cx, st, t, block, sink, what, false);
    if last && !counted_rc_ty(&ty) {
        st.insert(r, Acct::Shell);
    }
}

fn ty_of(func: &LinFunction, t: Temp) -> Type {
    func.temp_types.get(&t).cloned().unwrap_or(Type::Null)
}

/// What a conversion result gives the function.
fn conv_result(cx: &Cx, st: &State, src: Temp, from: &Type, to: &Type) -> Option<Acct> {
    // `*SumNode` values (a sum, a nullable sum) have their own ownership convention that this model does
    // not follow yet: a conversion out of or into one is not tracked.
    if !is_tracked_ty(to) || crate::repr::sum_type_eligible(from) || crate::lower::is_nullable_sum(from) || crate::lower::is_nullable_sum(to) {
        return None;
    }
    // a `Named("T")` projected into its sealed record: a fresh +1 the table calls the identity (as `rc_insert` models it)
    if conv::named_record_projection_is_fresh(from, to) {
        return Some(Acct::Held(1));
    }
    // ... and so is a BOXED `T | Null` narrowed into `T` (#578)
    if conv::nullable_record_projection_is_fresh(&cx.func.repr_of(src), from, to) {
        return Some(Acct::Held(1));
    }
    if conv::aliases_source(from, to) {
        return None; // an alias class (identity, or a sealed array passed through as an `AnyVal[]`)
    }
    match conv::convert(from, to) {
        None => None, // identity: handled as an alias class
        // The table says `Borrowed` for any `M | X -> M`, but codegen returns a +1 map for every source (a retained
        // `TAG_MAP` payload, or a map `lin_to_map` materialises), as `rc_insert`'s `conv_def` models it.
        Some(p) if matches!(to, Type::Map { .. })
            && p.kind == conv::ConvKind::Unbox
            && p.result == conv::Ownership::Borrowed =>
        {
            Some(Acct::Held(1))
        }
        Some(p) => match p.result {
            // The box of a flat `Scalar | Null` is a new box (or a cached small-int / null box, whose release is a
            // no-op); a boxed source is the same box (`boxed_flat_union_crossing`, an alias class).
            conv::Ownership::Fresh if p.kind == conv::ConvKind::FlatUnionBox => {
                if cx.func.repr_of(src).is_flat_nullable() { Some(Acct::Held(1)) } else { None }
            }
            conv::Ownership::Fresh => Some(Acct::Held(1)),
            // An unbox that aliases the payload of a box this function owns: if the box's shell is
            // later freed alone, the payload reference moves here (see `Acct::Alias`).
            conv::Ownership::Borrowed => match st.get(&cx.rep(src)) {
                Some(_) if cx.retained_boxes.contains(&src) => None,
                Some(Acct::Held(_)) if !cx.shell_boxes.contains(&src) => Some(Acct::Alias(cx.rep(src), 0)),
                Some(Acct::Held(_)) => Some(Acct::View(0)),
                Some(_) => Some(Acct::View(0)),
                None => None,
            },
            conv::Ownership::Value => None,
        },
    }
}

fn move_style_box(ty: &Type) -> bool {
    matches!(ty, Type::Str | Type::StrLit(_) | Type::Array(_) | Type::FixedArray(_) | Type::Iterator(_) | Type::Map { .. })
}

/// The borrowed reads of the function (a field / element / key read out of a tracked container that takes no
/// reference) with their containers, and the containers that are local: allocated here and never handed to anything
/// (no call, closure, store, phi or return sees their class), so only a store through them changes them.
fn view_links(func: &LinFunction, cls: &mut Classes) -> (Vec<(Temp, Temp)>, HashSet<Temp>) {
    let mut views = Vec::new();
    let mut made: HashSet<Temp> = HashSet::new();
    for i in func.blocks.iter().flat_map(|b| b.instructions.iter()) {
        match i {
            Instruction::FieldGet { dst, object, obj_ty, field, result_ty, .. } if is_tracked_temp(func, *dst) && !field_get_fresh(func, *object, obj_ty, field) && !tagged_open_object_field_read(obj_ty, field, result_ty) && !crate::rc_insert::sum_read_out_of_tagged_slot(result_ty, obj_ty, field) => views.push((*dst, *object)),
            Instruction::SealedArrayFieldGet { dst, array, arr_ty, result_ty, field, .. } | Instruction::BoxedArrayFieldGet { dst, array, arr_ty, result_ty, field, .. } if is_tracked_temp(func, *dst) && !crate::rc_insert::sum_read_out_of_tagged_slot(result_ty, arr_ty, field) => views.push((*dst, *array)),
            Instruction::Index { dst, object, obj_ty, key_ty, result_ty, .. } if is_tracked_temp(func, *dst) && !index_instr_fresh(func, *object, obj_ty, key_ty, result_ty) => views.push((*dst, *object)),
            Instruction::MakeObject { dst, stack: false, .. } | Instruction::MakeArray { dst, .. } => {
                made.insert(cls.find(*dst));
            }
            _ => {}
        }
    }
    let mut escaped: HashSet<Temp> = HashSet::new();
    for b in &func.blocks {
        for i in &b.instructions {
            let (uses, _) = instr_use_def(i);
            for u in uses {
                let r = cls.find(u);
                if !made.contains(&r) {
                    continue;
                }
                let stays = match i {
                    Instruction::Copy { .. } | Instruction::Bind { .. } | Instruction::Retain { .. } | Instruction::Release { .. } => true,
                    Instruction::Index { object, key, .. } => *object == u && *key != u,
                    Instruction::FieldGet { object, .. } => *object == u,
                    Instruction::SealedArrayFieldGet { array, .. } | Instruction::BoxedArrayFieldGet { array, .. } => *array == u,
                    Instruction::IndexSet { object, key, value, .. } => *object == u && *key != u && *value != u,
                    Instruction::FieldSet { object, value, .. } => *object == u && *value != u,
                    _ => false,
                };
                if !stays {
                    escaped.insert(r);
                }
            }
        }
        for u in crate::liveness::terminator_uses(&b.terminator) {
            escaped.insert(cls.find(u));
        }
    }
    let local = made.difference(&escaped).copied().collect();
    (views, local)
}

/// The verifier's own account of which functions do nothing to the heap but store into containers they are
/// handed. It is worked out apart from `rc_elide`'s, which the insertion pass reads, so a mistake in that one is
/// still reported here.
struct Stores {
    by_name: HashMap<String, FuncId>,
    /// per such function, the parameters it stores into
    params: HashMap<FuncId, BTreeSet<usize>>,
}

/// The container a store instruction writes into.
fn store_target(instr: &Instruction) -> Option<Temp> {
    match instr {
        Instruction::IndexSet { object, .. } | Instruction::FieldSet { object, .. } => Some(*object),
        Instruction::CallIntrinsic { intrinsic, args, .. } => matches!(
            intrinsic,
            Intrinsic::Push
                | Intrinsic::ArrayPush
                | Intrinsic::FlatArrayPush(_)
                | Intrinsic::FlatArrayWrite(_)
                | Intrinsic::FlatArraySetLen
                | Intrinsic::ArraySetDyn
                | Intrinsic::ListRemoveAt
                | Intrinsic::ListMoveLast
                | Intrinsic::ObjectSet
                | Intrinsic::ObjectSetDyn
        )
        .then(|| args.first().copied())
        .flatten(),
        Instruction::Call { callee: CallTarget::Named(name), args, .. } if name == "lin_list_take" => args.first().copied(),
        _ => None,
    }
}

impl Stores {
    fn build(module: &LinModule, writes: &crate::rc_elide::Writes) -> Stores {
        let mut name_count: HashMap<&str, usize> = HashMap::new();
        for name in module.functions.iter().filter_map(|f| f.name.as_deref()) {
            *name_count.entry(name).or_default() += 1;
        }
        let by_name = module
            .functions
            .iter()
            .filter_map(|f| f.name.clone().filter(|n| name_count[n.as_str()] == 1).map(|n| (n, f.id)))
            .collect();
        let mut stores = Stores { by_name, params: HashMap::new() };
        loop {
            let found: Vec<(FuncId, BTreeSet<usize>)> = module
                .functions
                .iter()
                .filter(|f| !stores.params.contains_key(&f.id))
                .filter_map(|f| stores.of_function(f, writes).map(|p| (f.id, p)))
                .collect();
            if found.is_empty() {
                return stores;
            }
            stores.params.extend(found);
        }
    }

    /// The parameters `f` stores into, or `None` when it may do anything else to the heap.
    fn of_function(&self, f: &LinFunction, writes: &crate::rc_elide::Writes) -> Option<BTreeSet<usize>> {
        if f.blocks.iter().any(|b| matches!(b.terminator, Terminator::TailCall { .. })) {
            return None;
        }
        let mut cls = build_classes(f);
        let params: HashMap<Temp, usize> = f.params.iter().enumerate().map(|(i, (t, _))| (cls.find(*t), i)).collect();
        let mut stored = BTreeSet::new();
        for i in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
            match i {
                Instruction::GlobalValSet { .. } | Instruction::CellSet { .. } => return None,
                Instruction::Call { args, .. } => {
                    if !writes.call_leaves_heap(&f.temp_types, i) {
                        for p in self.params.get(&self.callee(i)?)? {
                            stored.insert(*params.get(&cls.find(*args.get(*p)?))?);
                        }
                    }
                }
                _ => match store_target(i) {
                    Some(t) => {
                        stored.insert(*params.get(&cls.find(t))?);
                    }
                    None => {
                        if matches!(i, Instruction::CallIntrinsic { .. }) && crate::rc_insert::clobbers(&f.temp_types, i) {
                            return None;
                        }
                    }
                },
            }
        }
        Some(stored)
    }

    fn callee(&self, instr: &Instruction) -> Option<FuncId> {
        match instr {
            Instruction::Call { callee: CallTarget::Direct(id), .. } => Some(*id),
            Instruction::Call { callee: CallTarget::Named(n), .. } => self.by_name.get(n).copied(),
            _ => None,
        }
    }

    /// The containers `instr` stores into, when storing is all it does to the heap.
    fn containers(&self, instr: &Instruction) -> Vec<Temp> {
        if let Some(t) = store_target(instr) {
            return vec![t];
        }
        let Instruction::Call { args, .. } = instr else { return Vec::new() };
        let stored = self.callee(instr).and_then(|g| self.params.get(&g));
        stored.map_or_else(Vec::new, |ps| ps.iter().filter_map(|p| args.get(*p).copied()).collect())
    }
}

/// Does `instr` do nothing but store into the view `v`? Such a store replaces no slot of the container `v` was
/// read from: were that the very object `v` is, whatever holds the container would still hold it. A store into
/// anything else might be into that container under another name. A boxed union view points into the container's
/// slot, so it is not one.
fn stores_into_view_only(cx: &Cx, v: Temp, instr: &Instruction) -> bool {
    let boxed = cx.func.temp_types.get(&v).is_none_or(|t| matches!(lin_check::classify::classify(t), lin_check::classify::TypeClass::Boxed(_)));
    let stored = cx.stores.containers(instr);
    !boxed && !stored.is_empty() && stored.iter().all(|t| cx.rep(*t) == cx.rep(v))
}

/// May `instr` change the container `c` (store over a slot a view into it points at, or run code that does)? Read
/// against codegen / the runtime, independently of the insertion pass: a store through a value that may be `c` (its
/// class, or, for a container that is not local, the same or a loose static type), a cell / module-slot store or a call
/// that may write the heap (unless `c` is local and not an argument). A call proven to leave the heap alone, and an
/// intrinsic that only borrows plain data, change nothing.
fn container_may_change(cx: &Cx, c: Temp, instr: &Instruction) -> bool {
    let func = cx.func;
    if crate::rc_insert::immutable_pinned(&cx.facts, cx.writes, c) {
        return false;
    }
    let rc = cx.rep(c);
    let local = cx.local_containers.contains(&rc) && !crate::rc_insert::holds_record_elements(&ty_of(func, c));
    let loose = |t: &Type| matches!(t, Type::TypeVar(_) | Type::Named(_) | Type::Union(_));
    let passed = |args: &[Temp]| args.iter().any(|a| cx.rep(*a) == rc);
    match instr {
        _ if crate::rc_insert::writes_scalar_field(instr) => false,
        // A freeze may free the records of any list it can reach, not only of the value it is handed.
        Instruction::CallIntrinsic { intrinsic: Intrinsic::Freeze, args, .. }
            if args.iter().any(|a| func.temp_types.get(a).is_none_or(may_hold_record_list)) && may_hold_record_list(&ty_of(func, c)) =>
        {
            true
        }
        Instruction::IndexSet { object, obj_ty, .. } | Instruction::FieldSet { object, obj_ty, .. } => {
            let cty = ty_of(func, c);
            cx.rep(*object) == rc || crate::rc_insert::writes_element(&cty, obj_ty) || (!local && (*obj_ty == cty || loose(obj_ty) || loose(&cty)))
        }
        Instruction::CellSet { ty, .. } | Instruction::GlobalValSet { ty, .. } => !local && !crate::rc_insert::frees_no_container(ty),
        Instruction::Call { args, .. } => {
            if cx.writes.call_leaves_heap(&func.temp_types, instr) || cx.writes.call_only_freezes(instr) {
                return false;
            }
            !local || passed(args)
        }
        // The runtime writes a value out as text by reading it: it calls nothing the value holds.
        Instruction::CallIntrinsic { intrinsic: Intrinsic::ToString | Intrinsic::ToJson, .. } => false,
        Instruction::CallIntrinsic { intrinsic, args, .. } => {
            // An intrinsic writes (`Inout`) or takes over (`Own`) only what it is handed; it changes anything else only by
            // running code it is handed as a callable (`rc_insert::intrinsic_arg_runs_code`: a closure, stream, iterator,
            // handle, shared cell or promise). An unaudited one may do anything.
            let Some(cv) = intrinsic_conventions(intrinsic) else { return true };
            let runs_code = args.iter().any(|a| func.temp_types.get(a).is_none_or(crate::rc_insert::intrinsic_arg_runs_code));
            let handed = args.iter().enumerate().any(|(k, a)| cx.rep(*a) == rc && cv.params.get(k).copied().or(cv.vararg).unwrap_or(Convention::Own) != Convention::Borrow);
            handed || (runs_code && (!local || passed(args)))
        }
        _ => false,
    }
}

/// Whether a value of type `ty` can be, or hold, a list of records. Freezing one which holds its records by pointer
/// repacks it and frees them. Anything not known to hold none counts.
pub(crate) fn may_hold_record_list(ty: &Type) -> bool {
    fn record(t: &Type) -> bool {
        matches!(t, Type::Object { .. }) || matches!(t, Type::Union(ms) if ms.iter().any(record))
    }
    match ty {
        t if crate::rc_insert::frees_no_container(t) => false,
        Type::Array(e) => record(e) || may_hold_record_list(e),
        Type::FixedArray(es) | Type::Union(es) => es.iter().any(may_hold_record_list),
        Type::Object { fields, sealed: true, .. } => fields.values().any(may_hold_record_list),
        Type::Map { value, .. } => may_hold_record_list(value),
        _ => true,
    }
}

/// Whether the store or intrinsic `instr` (which may run code it is handed) may replace a list, record or other container something holds: a push, a
/// number's store and a store among strings and numbers do not. The verifier's own rule, apart from the insertion
/// pass's, so that a gap in that one is not also a gap here.
pub(crate) fn may_replace(func: &LinFunction, instr: &Instruction) -> bool {
    let leaf = |t: &Type| crate::rc_insert::frees_no_container(t);
    let leaf_list = |t: &Type| matches!(t, Type::Array(e) if leaf(e));
    match instr {
        Instruction::CellSet { ty, .. } | Instruction::GlobalValSet { ty, .. } | Instruction::FreeCell { ty, .. } | Instruction::CopyInto { ty, .. } => !leaf(ty),
        Instruction::IndexSet { obj_ty, .. } => !matches!(obj_ty, Type::Array(e) | Type::Map { value: e, .. } if leaf(e)),
        Instruction::FieldSet { .. } => !crate::rc_insert::writes_scalar_field(instr),
        Instruction::CallIntrinsic { intrinsic: Intrinsic::Push | Intrinsic::ArrayPush | Intrinsic::FlatArrayPush(_), .. } => false,
        Instruction::CallIntrinsic { intrinsic, args, .. } => intrinsic_conventions(intrinsic).is_none_or(|c| {
            args.iter().enumerate().any(|(k, a)| {
                let ty = func.temp_types.get(a);
                ty.is_none_or(crate::rc_insert::intrinsic_arg_runs_code) || (c.params.get(k).copied().or(c.vararg) == Some(Convention::Inout) && !ty.is_some_and(leaf_list))
            })
        }),
        _ => false,
    }
}

/// The container, on the way from the borrowed read `v` of `c` to whatever holds it all, which `instr` may change or
/// release while nothing between it and `v` has a reference of its own: `v` then points at a value nothing keeps.
/// Beyond `c` itself only an instruction which may replace a container counts ([`may_replace`]).
fn lost_holder(cx: &Cx, st: &State, v: Temp, c: Temp, instr: &Instruction) -> Option<Temp> {
    let (mut read, mut from) = (v, c);
    let mut seen = HashSet::new();
    while seen.insert(cx.rep(from)) {
        if (read == v || cx.writes.may_replace(cx.func, instr))
            && container_may_change(cx, from, instr)
            && !stores_into_view_only(cx, read, instr)
            && !cx.keeps.get_or_init(|| crate::append_borrow::Keeps::new(cx.func, cx.writes)).keeps(read, instr)
        {
            return Some(from);
        }
        let class = cx.rep(from);
        let released = matches!(instr, Instruction::Release { val, .. } if cx.rep(*val) == class);
        let mut next = cx.holders.get(&class).copied();
        match st.get(&class).copied() {
            // its owner: the last Release frees it, and before that it keeps what it holds
            Some(Acct::Held(n)) if n >= 1 => return (released && n == 1).then_some(from),
            Some(Acct::View(n)) if n >= 1 && !(released && n == 1) => return None,
            Some(Acct::Alias(_, n)) if n >= 1 && !(released && n == 1) => return None,
            Some(Acct::Alias(boxed, _)) => next = Some(boxed),
            _ => {}
        }
        (read, from) = (from, next?);
    }
    None
}

fn run_block(cx: &Cx, block: &BasicBlock, entry: State, sink: &mut Sink) -> State {
    let func = cx.func;
    let mut st = entry;
    let nphi = cx.phis_of.get(&block.id).copied().unwrap_or(0);
    let recording = cx.unwind_on.get();
    let mut pending: Option<(usize, Vec<(Temp, Acct)>)> = None;
    for (k, instr) in block.instructions[nphi..].iter().enumerate() {
        if recording {
            if let Some((pk, pre)) = pending.take() {
                record_unwind(cx, block, pk, nphi, &pre, &st, &block.instructions[nphi + pk]);
            }
            if !never_faults(instr) {
                let pre: Vec<(Temp, Acct)> = st
                    .iter()
                    .filter_map(|(t, a)| match a {
                        Acct::Held(n) | Acct::View(n) if *n >= 1 => Some((*t, *a)),
                        Acct::Shell => Some((*t, *a)),
                        _ => None,
                    })
                    .collect();
                pending = Some((k, pre));
            }
        }
        // A view that holds no reference of its own is only valid while its container is unchanged. (Only the views of
        // the classes the insertion pass took: the lowerer's hand placement of the rest is not held to this rule, and
        // goes once every class is taken.)
        for &(v, c) in &cx.views {
            if (func.rc_taken.contains(&v) || func.rc_taken.contains(&cx.rep(v))) && matches!(st.get(&cx.rep(v)), Some(Acct::View(0))) && cx.view_mates.get(&cx.rep(v)).map_or_else(|| cx.live.is_live_before(block.id, k, v), |ms| ms.iter().any(|m| cx.live.is_live_before(block.id, k, *m))) {
                if let Some(lost) = lost_holder(cx, &st, v, c, instr) {
                    sink.push(func, block.id, v, ExactKind::ViewClobbered, format!("t{} is a borrowed read of t{} (no reference of its own) and is still needed at {instr:?}, which may change or release t{}", v.0, c.0, lost.0));
                }
            }
        }
        // A read of a mutable module slot holds no reference of its own either: assigning that slot (here, or in code
        // the instruction runs) frees the value the read points at.
        for &(v, slot) in &cx.slot_views {
            if (func.rc_taken.contains(&v) || func.rc_taken.contains(&cx.rep(v)))
                && matches!(st.get(&cx.rep(v)), Some(Acct::View(0)))
                && cx.live.is_live_before(block.id, k, v)
                && cx.writes.may_write(&func.temp_types, instr, slot)
            {
                sink.push(func, block.id, v, ExactKind::ViewClobbered, format!("t{} is a borrowed read of module slot {slot} (no reference of its own) and is still needed at {instr:?}, which may assign it", v.0));
            }
        }
        // Reads of fully released values.
        match instr {
            Instruction::Release { .. }
            | Instruction::ReleaseIfDistinct { .. }
            | Instruction::ReleaseRawIfDistinct { .. }
            | Instruction::FreeBoxShell { .. }
            | Instruction::FreeBoxShellIfDistinct { .. }
            | Instruction::FreeCell { .. }
            | Instruction::Retain { .. } => {}
            // A conversion to `Null` never looks inside its source (the value is the constant null).
            Instruction::Coerce { to_ty: Type::Null, .. } => {}
            // A rename only names the same pointer again (one class): it touches no memory, and a use of the new name
            // is checked where it happens. (A dead one can follow the class's end: `rc_insert` ends a class after its
            // last real use.)
            Instruction::Copy { .. } | Instruction::Bind { .. } => {}
            Instruction::Coerce { src, from_ty, to_ty, .. } if coerce_is_one_class(cx.func, *src, from_ty, to_ty) => {}
            other => {
                let (uses, _) = instr_use_def(other);
                for u in uses {
                    if counted(cx, u) {
                        read(cx, &st, u, block, sink, &format!("{other:?}"));
                    }
                }
            }
        }

        match instr {
            Instruction::Retain { val, .. } => {
                let r = cx.rep(*val);
                match st.get(&r).copied() {
                    Some(Acct::Held(n)) => {
                        st.insert(r, Acct::Held(n + 1));
                    }
                    Some(Acct::View(n)) => {
                        st.insert(r, Acct::View(n + 1));
                    }
                    Some(Acct::Alias(b, n)) => {
                        st.insert(r, Acct::Alias(b, n + 1));
                    }
                    // an alias box holds the shell only; retaining it takes the payload reference too
                    Some(Acct::Shell) => {
                        st.insert(r, Acct::Held(1));
                    }
                    Some(Acct::Dead) => sink.push(func, block.id, *val, ExactKind::UseAfterRelease, format!("t{} is retained after it was fully released", val.0)),
                    _ => {}
                }
            }
            Instruction::Release { val, .. } => take(cx, &mut st, *val, block, sink, "Release", true),
            // Conditional / shell-only frees are the machinery stage 9 removes; treat the guarded
            // value as handed on without judging it.
            Instruction::ReleaseIfDistinct { val, .. } | Instruction::ReleaseRawIfDistinct { val, .. } => {
                let r = cx.rep(*val);
                lenient_drop(&mut st, r);
            }
            Instruction::FreeBoxShell { val } | Instruction::FreeBoxShellIfDistinct { val, .. } => {
                shell_free(cx, &mut st, *val, block, sink)
            }
            Instruction::FreeCell { .. } => {}

            // ---- producers ----
            // String literals are immortal (a `Release` of one is a no-op and the lowerer releases some
            // and not others), so they are deliberately not tracked.
            // A destination-passing shell (`stack` with no fields) is the owned +1 the replaced call returned: it is
            // released like a heap record and must be released on unwind (its callee fills it in).
            // A destination-passing literal (`stack` with fields, in a `$dps` entry) stores its fields exactly as a heap
            // literal does, but builds into the caller's storage: the caller owns the record, so nothing is defined here.
            Instruction::MakeObject { dst, fields, spreads, computed_fields, stack, ty, .. }
                if !*stack || fields.is_empty() || crate::dps::is_dps_record_type(ty) => {
                // A record/map literal retains each field value it stores; the creator releases its own.
                // A packed-record field whose slot takes the same pointer over (`record_literal_field_moves`)
                // consumes the operand's reference instead.
                let _ = (spreads, computed_fields);
                for (i, (_, t)) in fields.iter().enumerate() {
                    if crate::rc_insert::record_literal_consumes_field(func, *dst, fields, i) {
                        consume_if_tracked(cx, &mut st, *t, block, sink, "a record literal field");
                    }
                }
                if (!*stack || fields.is_empty()) && is_tracked_temp(func, *dst) {
                    define(cx, &mut st, *dst, Acct::Held(1), block, sink);
                }
            }
            Instruction::MakeArray { dst, elements, elem_ty, .. } => {
                // The array's element SLOT decides, as codegen stores it: a packed-record slot copies the
                // element (the record keeps the caller's reference); every other slot (a raw nullable
                // record `T | Null`, a boxed `Named`, `String`, ...) takes the element's reference over.
                let copies = crate::lower::is_sealed_scalar_repr(elem_ty);
                for t in elements {
                    if !copies {
                        consume_if_tracked(cx, &mut st, *t, block, sink, "an array element store");
                    }
                }
                if is_tracked_temp(func, *dst) {
                    define(cx, &mut st, *dst, Acct::Held(1), block, sink);
                }
            }
            Instruction::MakeClosure { dst, captures, capture_kinds, .. } => {
                for (i, t) in captures.iter().enumerate() {
                    match capture_kinds.get(i).copied().unwrap_or(CaptureRelease::None) {
                        // Codegen takes the env's reference on a shared `var` cell itself (`lin_cell_retain`).
                        CaptureRelease::None | CaptureRelease::Cell(_) => {}
                        // A MOVED `Stream` hands the whole box to the env (box and payload, verbatim),
                        // so it is consumed in full, never left as a shell to free. `consume_if_heap`
                        // skipped it (a Stream is not a concrete refcounted type), so the +1 the source's
                        // suppressed scope-exit release left behind read as a leak whenever the closure
                        // was never spawned (#427).
                        CaptureRelease::Move => {
                            if counted(cx, *t) {
                                take(cx, &mut st, *t, block, sink, "a moved closure capture", false);
                            }
                        }
                        // Any other capture takes over a reference (`rc_insert` consumes it): a concrete heap
                        // value, or a boxed union whole, shell and payload (the env's release frees the box).
                        // The lowerer used to hand a union capture a `CloneBox` this model did not track.
                        _ if is_heap(func, *t) => consume_if_heap(cx, &mut st, *t, block, sink, "a closure capture"),
                        _ if counted(cx, *t) => take(cx, &mut st, *t, block, sink, "a closure capture", false),
                        _ => {}
                    }
                }
                define(cx, &mut st, *dst, Acct::Held(1), block, sink);
            }
            // A cell takes over the value it is given; a boxed union whole, shell and payload (codegen stores the box
            // pointer and releases the old box on the next store and at `FreeCell`), like a module slot below. (The
            // lowerer used to hand a union cell a `CloneBox` this model did not track; `rc_insert` consumes the value.)
            Instruction::MakeCell { init: t, .. } | Instruction::CellSet { value: t, .. } => {
                let what = if matches!(instr, Instruction::MakeCell { .. }) { "a cell init" } else { "a cell store" };
                if is_heap(func, *t) {
                    consume_if_heap(cx, &mut st, *t, block, sink, what);
                } else if counted(cx, *t) {
                    take(cx, &mut st, *t, block, sink, what, false);
                }
            }
            // A write into a PACKED record retains the new field value and releases the old one
            // (codegen `FieldSet`), so the source stays owned and is released at scope exit; only the
            // map-backed setter takes the reference over.
            Instruction::FieldSet { value, obj_ty, .. } => {
                if !crate::lower::field_set_borrows_value(obj_ty) {
                    consume_if_heap(cx, &mut st, *value, block, sink, "a field store")
                }
            }
            Instruction::IndexSet { value, key, obj_ty, val_ty, .. } => {
                let _ = key;
                // `lin_array_set` moves a union element in; the map/object setters retain it instead.
                if crate::lower::is_sealed_scalar_repr(obj_ty)
                    || (matches!(obj_ty, Type::Array(_)) && crate::lower::is_sealed_scalar_array(obj_ty))
                    || crate::lower::index_set_source_stays_owned(obj_ty, val_ty)
                {
                    // A packed record array copies the element and retains it (`lin_sealed_ptr_array_set`):
                    // the source record stays owned by the caller.
                } else if matches!(obj_ty, Type::Array(_) | Type::FixedArray(_)) {
                    consume_if_tracked(cx, &mut st, *value, block, sink, "an element store");
                } else {
                    consume_if_heap(cx, &mut st, *value, block, sink, "an element store");
                }
            }
            // A module slot takes over the value it is given (codegen is a plain store). An immutable `val` store in the
            // lowerer's own RC is never balanced by a release (the entry scope outlives the program), so it only counts as
            // a consume for a class the insertion pass took, which moves its token into the global (recorded by slot in
            // `consumed_global_slots`, so a later pass renaming the operand does not lose it).
            // A boxed union (or handle) is taken whole, shell and payload: codegen stores the box pointer and releases the
            // old box on the next store.
            Instruction::GlobalValSet { slot, value, immutable, .. } => {
                if !*immutable || func.consumed_global_slots.contains(slot) {
                    if counted(cx, *value) {
                        take(cx, &mut st, *value, block, sink, "a global store", false);
                    }
                }
            }

            Instruction::Call { dst, callee, args, ret_ty } => {
                // A Lin function (direct or through a closure) only borrows its function-typed arguments.
                // Whether a runtime symbol called by name keeps or only borrows a callback is per symbol
                // (`lin_iter` and the stream builders keep it, `lin_stream_for` does not), so a function
                // argument to one is not judged either way.
                // (`lin_stream_for` retains the body closure it calls, so it only borrows it: checked like a Lin callee)
                let runtime_symbol = matches!(callee, CallTarget::Named(n) if n.starts_with("lin_") && n != "lin_stream_for" && n != "lin_test_guard");
                // The runtime symbols the lowerer emits by name that take over a reference.
                if let CallTarget::Named(n) = callee {
                    let consumed: &[usize] = match n.as_str() {
                        "lin_strbuf_push_owned" => &[1],
                        "lin_strbuf_finish" => &[0],
                        _ => &[],
                    };
                    for &i in consumed {
                        if let Some(a) = args.get(i) {
                            consume_if_heap(cx, &mut st, *a, block, sink, &format!("an owned argument of {n}"));
                        }
                    }
                }
                for a in args {
                    if matches!(ty_of(func, *a), Type::Function { .. }) {
                        // a Lin callee only borrows a function argument (it retains what it keeps)
                        if runtime_symbol {
                            st.remove(&cx.rep(*a));
                        }
                    }
                }
                // `{key}_{name}__valref` returns a BORROWED reference to an entry-module global (#298).
                let borrowed_ret = matches!(callee, CallTarget::Named(n) if crate::lower::is_borrowed_val_wrapper(n));
                if !borrowed_ret && is_tracked_ty(ret_ty) && is_tracked_temp(func, *dst) {
                    let view = matches!(callee, CallTarget::Named(n) if crate::lower::is_map_str_borrow(n));
                    define(cx, &mut st, *dst, if view { Acct::View(0) } else { Acct::Held(1) }, block, sink);
                }
            }
            Instruction::CallIntrinsic { dst, intrinsic, args, ret_ty } => {
                let conv_ = intrinsic_conventions(intrinsic);
                if matches!(intrinsic, Intrinsic::Push)
                    && args.len() >= 2
                    && crate::rc_insert::push_takes_over_packed_elem(&func.repr_of(args[0]), &func.repr_of(args[1]))
                {
                    consume_if_tracked(cx, &mut st, args[1], block, sink, "a packed record array push");
                }
                // `lin_stream_reduce` takes its initial accumulator's box whole, a boxed union's too.
                if matches!(intrinsic, Intrinsic::StreamReduce) && args.len() == 3 && args[1] != args[0] && args[1] != args[2] {
                    if st.contains_key(&cx.rep(args[1])) {
                        take(cx, &mut st, args[1], block, sink, "a stream reduce's initial accumulator", false);
                    }
                } else if let Some(c) = &conv_ {
                    for (i, a) in args.iter().enumerate() {
                        if !crate::lower::is_sealed_scalar_repr(&ty_of(func, *a)) && c.params.get(i).copied().or(c.vararg).unwrap_or(Convention::Own) == Convention::Own {
                            consume_if_heap(cx, &mut st, *a, block, sink, &format!("an owned intrinsic argument ({intrinsic:?})"));
                        }
                    }
                }
                // `freeze` seals the graph in place (an immortal refcount) and hands back the same
                // pointer for a concrete value, or (#281) a fresh clone of the box for a boxed union
                // whose payload is immortal: either way no count the function must balance is tracked.
                if is_tracked_ty(ret_ty) && is_tracked_temp(func, *dst) && !matches!(intrinsic, Intrinsic::Freeze) {
                    match conv_.map(|c| c.ret) {
                        Some(Convention::Own) => define(cx, &mut st, *dst, Acct::Held(1), block, sink),
                        Some(Convention::Borrow) => define(cx, &mut st, *dst, Acct::View(0), block, sink),
                        _ => {}
                    }
                }
            }

            // ---- borrowed reads ----
            Instruction::FieldGet { dst, object, obj_ty, field, result_ty, .. }
                if field_get_fresh(func, *object, obj_ty, field) || tagged_open_object_field_read(obj_ty, field, result_ty) || crate::rc_insert::sum_read_out_of_tagged_slot(result_ty, obj_ty, field) =>
            {
                if is_tracked_temp(func, *dst) {
                    define(cx, &mut st, *dst, Acct::Held(1), block, sink);
                }
            }
            Instruction::SealedArrayFieldGet { dst, arr_ty, result_ty, field, .. } | Instruction::BoxedArrayFieldGet { dst, arr_ty, result_ty, field, .. }
                if crate::rc_insert::sum_read_out_of_tagged_slot(result_ty, arr_ty, field) =>
            {
                if is_tracked_temp(func, *dst) {
                    define(cx, &mut st, *dst, Acct::Held(1), block, sink);
                }
            }
            Instruction::FieldGet { dst, .. }
            | Instruction::SealedArrayFieldGet { dst, .. }
            | Instruction::BoxedArrayFieldGet { dst, .. }
            | Instruction::EnvCapture { dst, .. }
            | Instruction::CellGet { dst, .. }
            | Instruction::GlobalValGet { dst, .. } => {
                if is_tracked_temp(func, *dst) {
                    define(cx, &mut st, *dst, Acct::View(0), block, sink);
                }
            }
            Instruction::Index { dst, object, obj_ty, key_ty, result_ty, .. } => {
                if is_tracked_temp(func, *dst) {
                    let a = if index_instr_fresh(func, *object, obj_ty, key_ty, result_ty) { Acct::Held(1) } else { Acct::View(0) };
                    define(cx, &mut st, *dst, a, block, sink);
                }
            }

            // ---- conversions ----
            Instruction::Coerce { dst, src, from_ty, to_ty } => {
                // A plain `Box` of a refcounted payload either takes over the reference the caller holds
                // (box released in full later) or aliases it (box freed as a shell later): which one
                // is only decided by what the lowerer does with the box afterwards, so the payload is
                // not tracked past the box (the box removal of stage 9 makes this a fact).
                // (`rc_insert` marks the boxes it takes as classes of their own: the box holds the shell only, the
                // payload stays the function's, and a `Retain` of the box takes the payload reference it lacks.)
                // Filling a pair from anything else takes a reference of its own, or builds what it holds.
                if fills_pair(func, *dst, *src) {
                    define(cx, &mut st, *dst, Acct::Held(1), block, sink);
                    continue;
                }
                if func.alias_boxes.contains_key(dst) {
                    define(cx, &mut st, *dst, Acct::Shell, block, sink);
                    continue;
                }
                if cx.scalar_boxes.contains(dst) {
                    define(cx, &mut st, *dst, Acct::Held(1), block, sink);
                    continue;
                }
                // A record box retains its struct (`lin_box_record`), so the source stays held: the cleanup of a fault
                // must release both.
                let retains = cx.for_unwind && crate::lower::is_sealed_scalar_repr(from_ty);
                if matches!(conv::plan(from_ty, to_ty), Some(conv::ConvKind::Box)) && is_concrete_rc_ty(from_ty) && !retains {
                    st.remove(&cx.rep(*src));
                }
                // (Unboxing a union to a scalar only reads the value out: the box stays the function's to release. A
                // scalar box is a real allocation unless the value is in the small-int cache.)
                if scalar_into_boxed_flat_union(func, *dst, *src, from_ty, to_ty) {
                    define(cx, &mut st, *dst, Acct::Held(1), block, sink);
                    continue;
                }
                if let Some(a) = conv_result(cx, &st, *src, from_ty, to_ty) {
                    define(cx, &mut st, *dst, a, block, sink);
                }
            }
            Instruction::CloneBox { dst, .. } if cx.merged_clones.contains(dst) && counted(cx, *dst) => {
                define(cx, &mut st, *dst, Acct::Held(1), block, sink);
            }
            Instruction::Unbox { dst, val, result_ty } => {
                // (a read: the box stays the function's to release, as for a `Coerce` unbox)
                let from = ty_of(func, *val);
                if let Some(a) = conv_result(cx, &st, *val, &from, result_ty) {
                    define(cx, &mut st, *dst, a, block, sink);
                }
            }
            // `{ a, ...rest }` builds a new map (the kept entries copied by the retaining `lin_map_copy_except`) and boxes
            // it: a new +1 box; the source is only read
            Instruction::ObjectRest { dst, .. } => {
                if is_tracked_temp(func, *dst) {
                    define(cx, &mut st, *dst, Acct::Held(1), block, sink);
                }
            }
            Instruction::Box { val, .. } => {
                if move_style_box(&ty_of(func, *val)) {
                    st.remove(&cx.rep(*val));
                }
            }
            _ => {}
        }
    }
    if let Some((pk, pre)) = pending.take() {
        record_unwind(cx, block, pk, nphi, &pre, &st, &block.instructions[nphi + pk]);
    }

    // ---- terminator ----
    match &block.terminator {
        // A `{key}_{name}__valref` wrapper hands back a BORROWED reference to a module global.
        Terminator::Return(Some(t)) if func.name.as_deref().is_some_and(crate::lower::is_borrowed_val_wrapper) => {
            st.remove(&cx.rep(*t));
        }
        Terminator::Return(Some(t)) => {
            // A Lin function returns an OWNED box: the caller frees the result's shell as its own (`box_shell`'s
            // convention, which drops the caller's `*IfDistinct` guards). A boxed union the function holds only as a
            // view (a parameter, a borrowed read, retained or not) is a shell someone else owns: a `Retain` takes the
            // payload's reference, not a second shell, so returning it hands the caller a shell that is freed twice.
            if matches!(func.repr_of(*t), crate::repr::Repr::Boxed(_)) && lin_check::classify::classify(&ty_of(func, *t)).is_boxed_union() {
                if let Some(Acct::View(_) | Acct::Alias(_, _)) = st.get(&cx.rep(*t)).copied() {
                    sink.push(func, block.id, *t, ExactKind::ConsumeUnowned, format!("t{} is a boxed union the function does not own (a borrowed shell) but it is returned: a callee returns an owned box", t.0));
                }
            }
            if counted(cx, *t) {
                take(cx, &mut st, *t, block, sink, "Return (a callee returns an owned reference)", false);
            }
        }
        Terminator::TailCall { args, .. } => {
            for a in args {
                if counted(cx, *a) {
                    let r = cx.rep(*a);
                    lenient_drop(&mut st, r);
                }
            }
        }
        _ => {}
    }
    let is_exit = matches!(block.terminator, Terminator::Return(_) | Terminator::TailCall { .. });
    if is_exit && sink.collect {
        let mut reported: HashSet<Temp> = HashSet::new();
        let mut leaks: Vec<(Temp, i32)> = Vec::new();
        for (t, a) in &st {
            if matches!(a, Acct::Shell) { leaks.push((*t, 1)); } else if let Acct::Held(n) | Acct::View(n) | Acct::Alias(_, n) = a {
                if *n > 0 {
                    leaks.push((*t, *n));
                }
            }
        }
        leaks.sort_by_key(|(t, _)| t.0);
        for (t, n) in leaks {
            if reported.insert(t) {
                sink.push(func, block.id, t, ExactKind::Leak, format!("t{} reaches a normal exit still holding {n} reference(s): never released or handed on", t.0));
            }
        }
    }
    st
}

/// Entry point wired into `rc_verify::verify_if_enabled` for `LIN_VERIFY_RC=exact[-report]`.
pub fn report(module: &LinModule, where_: &str, fail: bool) {
    // The verifier models the plan `rc_insert` makes; with classes deliberately cut off
    // (`LIN_RC_INSERT_CLASSES`) the lowerer's fallback RC runs instead and there is no plan to check.
    if crate::rc_insert::classes_knob().is_some() {
        return;
    }
    let (violations, cov) = verify_module_with_coverage(module);
    if std::env::var("LIN_VERIFY_RC_COVERAGE").is_ok() {
        eprintln!("[rc-exact] {where_}: tracked {}/{} refcounted temp classes", cov.tracked_classes, cov.heap_classes);
    }
    if violations.is_empty() {
        return;
    }
    eprintln!("[rc-exact] {where_}: {} violation(s) over {} functions:", violations.len(), module.functions.len());
    let mut unknown = 0usize;
    for v in &violations {
        let known = is_known_finding(where_, &v.func);
        if !known {
            unknown += 1;
        }
        eprintln!(
            "[rc-exact]   {}{} fn={} block={} t{}: {}",
            if known { "known:" } else { "" },
            v.kind.label(),
            v.func,
            v.block,
            v.temp.0,
            v.detail
        );
    }
    if let Ok(want) = std::env::var("LIN_VERIFY_RC_DUMP") {
        for f in &module.functions {
            let n = fname(f);
            if n == want {
                eprintln!("--- IR dump fn={n} params={:?} ---", f.params);
                for b in &f.blocks {
                    eprintln!("  block {}:", b.id.0);
                    for i in &b.instructions {
                        eprintln!("    {i:?}");
                    }
                    eprintln!("    term: {:?}", b.terminator);
                }
            }
        }
    }
    if fail && unknown > 0 {
        eprintln!("[rc-exact] FAILED (LIN_VERIFY_RC=exact): {unknown} ownership imbalance(s) in {where_}");
        std::process::exit(1);
    }
}

/// Findings the verifier makes that are triaged but not fixed (each is a real leak or a model gap
/// recorded in PERFORMANCE.md § Exact ownership verifier): `(module path substring, function name substring)`. A finding here is printed
/// as `known:` and does not fail `LIN_VERIFY_RC=exact`; anything else does. Remove an entry when its
/// cause is fixed.
const KNOWN_FINDINGS: &[(&str, &str)] = &[
    // A generic `Result` combinator: the boxed generic call result re-projected into a `*SumNode` merge
    // (`ConvKind::SumReproject`) is never released (5 allocations per `mapOk`/`andThen` evaluation on
    // the leak-count runtime).
    ("outcome.test.lin", "mapOk$"),
    ("outcome.test.lin", "andThen$"),
    // `match parsed is Failure => parsed` over a nested-union `Result`: the narrowed projection is not
    // released (3 allocations per call; examples/calc).
    ("", "__eval_h30662cb0ef198544_evalAst"),
    // examples/dijkstra-style routing code (examples/web-server): a loop-carried merge and a count that
    // differs between paths; not yet reduced to a reproducer.
    ("", "__routing_h58b7bec9b2eed2dc_solve"),
    ("", "__routing_h58b7bec9b2eed2dc_reconstructPath"),
    // null-test closure: a released call result whose count differs between two paths.
    ("null-test.test.lin", "fn#18"),
    // examples/processes `scheduler`: an `await(...)` result narrowed by `match r is TaskResult`. Once
    // `TaskResult` (an `Outcome` string-literal-union field) became a packed record in stage 7 the
    // verifier tracks the awaited box; the leak itself is the async runtime's (`async` + `await` of
    // ANY value leaks a few allocations per call on the leak-count runtime, on master as well).
    ("", "_runWithRetry"),
    ("", "_runWithTimeout"),
    ("", "_andThen$SObj_name_String_outcome"),
];

fn is_known_finding(where_: &str, func: &str) -> bool {
    KNOWN_FINDINGS.iter().any(|(w, f)| where_.contains(w) && func.contains(f))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn arr_ty() -> Type {
        Type::Array(Box::new(Type::Str))
    }

    pub(crate) fn func(blocks: Vec<BasicBlock>, params: Vec<(Temp, Type)>, temps: Vec<(Temp, Type)>, ret: Type) -> LinFunction {
        let mut temp_types = HashMap::new();
        for (t, ty) in params.iter().chain(temps.iter()) {
            temp_types.insert(*t, ty.clone());
        }
        let n = temp_types.len() as u32 + 8;
        LinFunction {
            id: FuncId(0),
            name: Some("t".into()),
            params,
            is_closure: false,
            ret_ty: ret,
            boxed_return: false,
            param_conventions: Vec::new(),
            ret_convention: Convention::Own,
            blocks,
            temp_types,
            temp_count: n,
            intrinsic_slots: HashMap::new(),
            repr: Vec::new(),
            coverage_origin: None,
            substr_fuse: HashMap::new(),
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

    pub(crate) fn blk(id: u32, instrs: Vec<Instruction>, term: Terminator) -> BasicBlock {
        BasicBlock { id: BlockId(id), label: None, instructions: instrs, terminator: term, span: None, instr_spans: Vec::new() }
    }

    fn lifetimes(instrs: Vec<Instruction>) -> Vec<ExactKind> {
        let any = Type::TypeVar(u32::MAX);
        let f = func(
            vec![blk(0, instrs, Terminator::Return(None))],
            vec![],
            vec![(Temp(0), any.clone()), (Temp(1), Type::Int64), (Temp(2), any.clone()), (Temp(3), any)],
            Type::Null,
        );
        let mut out = Vec::new();
        verify_cell_lifetimes(&f, &mut out);
        out.iter().map(|v| v.kind).collect()
    }

    fn cell(free: bool) -> Instruction {
        let ty = Type::TypeVar(u32::MAX);
        if free {
            Instruction::FreeCell { cell: Temp(1), ty, stack: false }
        } else {
            Instruction::MakeCell { dst: Temp(1), init: Temp(0), ty, stack: false }
        }
    }

    #[test]
    fn a_cell_freed_twice_is_rejected_unless_it_is_made_again() {
        assert_eq!(lifetimes(vec![cell(false), cell(true), cell(true)]), [ExactKind::CellFreedTwice]);
        assert_eq!(lifetimes(vec![cell(false), cell(true), cell(false), cell(true)]), []);
    }

    #[test]
    fn a_box_read_out_of_a_cell_is_rejected_after_the_cell_is_freed() {
        let ty = Type::TypeVar(u32::MAX);
        let read = Instruction::CellGet { dst: Temp(2), cell: Temp(1), ty: ty.clone() };
        let used = Instruction::Copy { dst: Temp(3), src: Temp(2) };
        let clone = Instruction::CloneBox { dst: Temp(3), src: Temp(2), ty };
        assert_eq!(lifetimes(vec![cell(false), read.clone(), cell(true), used]), [ExactKind::ReadAfterCellFree]);
        assert_eq!(lifetimes(vec![cell(false), read, clone, cell(true)]), []);
    }

    fn run(f: &LinFunction) -> Vec<ExactViolation> {
        let mut out = Vec::new();
        let mut cov = Coverage::default();
        let m = LinModule { functions: vec![f.clone()], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
        let writes = crate::rc_elide::Writes::build(&m);
        verify_fn(f, &writes, &Stores::build(&m, &writes), &mut out, &mut cov);
        out
    }

    /// `t1 = g[0]; t3 = g[0]` (two reads of one row, neither holding a reference), then `body`, then a push into
    /// `t1`, so it is still needed. Function 1 pushes into its first argument, function 2 into both.
    fn stores_beside_views(body: Instruction) -> Vec<ExactKind> {
        let row = arr_ty();
        let grid = Type::Array(Box::new(row.clone()));
        let read = |dst: u32| Instruction::Index {
            dst: Temp(dst), object: Temp(0), key: Temp(2), obj_ty: grid.clone(), key_ty: Type::Int32,
            result_ty: row.clone(), nonneg: true, proven_inbounds: true,
        };
        let push = |dst: u32, list: u32| Instruction::CallIntrinsic {
            dst: Temp(dst), intrinsic: Intrinsic::Push, args: vec![Temp(list), Temp(4)], ret_ty: Type::Null,
        };
        let mut caller = func(
            vec![blk(0, vec![read(1), read(3), body, push(8, 1), push(9, 3)], Terminator::Return(None))],
            vec![(Temp(0), grid.clone()), (Temp(2), Type::Int32), (Temp(4), Type::Str)],
            vec![(Temp(1), row.clone()), (Temp(3), row.clone()), (Temp(5), Type::Null), (Temp(8), Type::Null), (Temp(9), Type::Null)],
            Type::Null,
        );
        caller.rc_taken = [Temp(1), Temp(3)].into_iter().collect();
        let callee = |id: u32, pushes: &[u32]| {
            let instrs = pushes.iter().map(|p| push(3 + p, *p)).collect();
            let mut f = func(
                vec![blk(0, instrs, Terminator::Return(None))],
                vec![(Temp(0), row.clone()), (Temp(1), grid.clone()), (Temp(4), Type::Str)],
                vec![(Temp(3), Type::Null)],
                Type::Null,
            );
            f.id = FuncId(id);
            f.name = Some(format!("f{id}"));
            f
        };
        let m = LinModule { functions: vec![caller.clone(), callee(1, &[0]), callee(2, &[0, 1])], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
        let writes = crate::rc_elide::Writes::build(&m);
        let (mut out, mut cov) = (Vec::new(), Coverage::default());
        verify_fn(&caller, &writes, &Stores::build(&m, &writes), &mut out, &mut cov);
        kinds(&out)
    }

    #[test]
    fn a_view_needs_no_reference_only_when_it_is_all_that_is_stored_into() {
        let call = |f: u32, a: u32, b: u32| Instruction::Call { dst: Temp(5), callee: CallTarget::Direct(FuncId(f)), args: vec![Temp(a), Temp(b), Temp(4)], ret_ty: Type::Null };
        // `t3` is reported by each of these and by the push into `t1`; they differ in whether `t1` is reported too
        let clobbered = |body: Instruction| stores_beside_views(body).iter().filter(|k| **k == ExactKind::ViewClobbered).count();
        let into_t1 = clobbered(call(1, 1, 0));
        let into_both = clobbered(call(2, 1, 0));
        let into_t1_and_t3 = clobbered(call(2, 1, 3));
        assert!(into_t1 < into_both, "a store into the container the view came from was not reported: {into_t1} {into_both}");
        assert!(into_t1 < into_t1_and_t3, "a store into a second container was not reported: {into_t1} {into_t1_and_t3}");
    }

    #[test]
    fn a_view_of_a_view_is_reported_when_the_outer_container_is_stored_into() {
        let cell = arr_ty();
        let row = Type::Array(Box::new(cell.clone()));
        let grid = Type::Array(Box::new(row.clone()));
        let read = |dst: u32, from: u32, obj: &Type, of: &Type| Instruction::Index {
            dst: Temp(dst), object: Temp(from), key: Temp(2), obj_ty: obj.clone(), key_ty: Type::Int32,
            result_ty: of.clone(), nonneg: true, proven_inbounds: true,
        };
        let push = |dst: u32, list: u32, value: u32| Instruction::CallIntrinsic {
            dst: Temp(dst), intrinsic: Intrinsic::Push, args: vec![Temp(list), Temp(value)], ret_ty: Type::Null,
        };
        // `t3 = g[0][0]`, then `body`, then a push into `t3`
        let clobbered = |body: Vec<Instruction>| {
            let mut instrs = vec![read(1, 0, &grid, &row), read(3, 1, &row, &cell)];
            instrs.extend(body);
            instrs.push(push(9, 3, 4));
            let mut f = func(
                vec![blk(0, instrs, Terminator::Return(None))],
                vec![(Temp(0), grid.clone()), (Temp(2), Type::Int32), (Temp(4), Type::Str), (Temp(6), row.clone())],
                vec![(Temp(1), row.clone()), (Temp(3), cell.clone()), (Temp(8), Type::Null), (Temp(9), Type::Null)],
                Type::Null,
            );
            f.rc_taken = [Temp(1), Temp(3)].into_iter().collect();
            run(&f).iter().filter(|v| v.kind == ExactKind::ViewClobbered && v.detail.contains("t3 is a borrowed read")).count()
        };
        assert_eq!(clobbered(vec![]), 0);
        let replace = Instruction::IndexSet {
            object: Temp(0), key: Temp(2), value: Temp(6), obj_ty: grid.clone(), key_ty: Type::Int32, val_ty: row.clone(), nonneg: true, proven_inbounds: true,
        };
        assert_eq!(clobbered(vec![replace]), 1, "a store two containers up was not reported");
        assert_eq!(clobbered(vec![push(8, 0, 6)]), 0, "a push two containers up replaces nothing");
    }

    /// `t1 = g[0]`, a call of a function which freezes `t1`, then a push into `t1`.
    fn clobbered_by_a_freezing_call(element: Type) -> usize {
        let row = Type::Array(Box::new(element));
        let grid = Type::Array(Box::new(row.clone()));
        let read = Instruction::Index {
            dst: Temp(1), object: Temp(0), key: Temp(2), obj_ty: grid.clone(), key_ty: Type::Int32,
            result_ty: row.clone(), nonneg: true, proven_inbounds: true,
        };
        let call = Instruction::Call { dst: Temp(5), callee: CallTarget::Direct(FuncId(1)), args: vec![Temp(1)], ret_ty: row.clone() };
        let push = Instruction::CallIntrinsic { dst: Temp(8), intrinsic: Intrinsic::Push, args: vec![Temp(1), Temp(4)], ret_ty: Type::Null };
        let mut caller = func(
            vec![blk(0, vec![read, call, push], Terminator::Return(None))],
            vec![(Temp(0), grid), (Temp(2), Type::Int32), (Temp(4), Type::Str)],
            vec![(Temp(1), row.clone()), (Temp(5), row.clone()), (Temp(8), Type::Null)],
            Type::Null,
        );
        caller.rc_taken = [Temp(1)].into_iter().collect();
        let freeze = Instruction::CallIntrinsic { dst: Temp(1), intrinsic: Intrinsic::Freeze, args: vec![Temp(0)], ret_ty: row.clone() };
        let mut callee = func(vec![blk(0, vec![freeze], Terminator::Return(Some(Temp(1))))], vec![(Temp(0), row.clone())], vec![(Temp(1), row.clone())], row);
        callee.id = FuncId(1);
        callee.name = Some("f1".into());
        let m = LinModule { functions: vec![caller.clone(), callee], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
        let writes = crate::rc_elide::Writes::build(&m);
        let (mut out, mut cov) = (Vec::new(), Coverage::default());
        verify_fn(&caller, &writes, &Stores::build(&m, &writes), &mut out, &mut cov);
        out.iter().filter(|v| v.kind == ExactKind::ViewClobbered && v.detail.contains("Call {")).count()
    }

    #[test]
    fn only_a_freeze_of_what_holds_no_record_list_keeps_a_borrow() {
        let record = Type::Object { fields: Default::default(), sealed: true, name: None };
        assert_eq!(clobbered_by_a_freezing_call(Type::Int32), 0);
        assert_eq!(clobbered_by_a_freezing_call(record), 1, "freezing a list of records frees them");
    }

    #[test]
    fn freezing_another_value_loses_a_borrowed_record_list_read() {
        let record = Type::Object { fields: Default::default(), sealed: true, name: None };
        let clobbered = |element: Type| {
            let row = Type::Array(Box::new(element));
            let grid = Type::Array(Box::new(row.clone()));
            let read = Instruction::Index {
                dst: Temp(1), object: Temp(0), key: Temp(2), obj_ty: grid.clone(), key_ty: Type::Int32,
                result_ty: row.clone(), nonneg: true, proven_inbounds: true,
            };
            let freeze = Instruction::CallIntrinsic { dst: Temp(5), intrinsic: Intrinsic::Freeze, args: vec![Temp(6)], ret_ty: grid.clone() };
            let push = Instruction::CallIntrinsic { dst: Temp(8), intrinsic: Intrinsic::Push, args: vec![Temp(1), Temp(4)], ret_ty: Type::Null };
            let mut f = func(
                vec![blk(0, vec![read, freeze, push], Terminator::Return(None))],
                vec![(Temp(0), grid.clone()), (Temp(2), Type::Int32), (Temp(4), Type::Str), (Temp(6), grid.clone())],
                vec![(Temp(1), row.clone()), (Temp(5), grid), (Temp(8), Type::Null)],
                Type::Null,
            );
            f.rc_taken = [Temp(1)].into_iter().collect();
            run(&f).iter().filter(|v| v.kind == ExactKind::ViewClobbered && v.detail.contains("Freeze")).count()
        };
        assert_eq!(clobbered(Type::Int32), 0);
        assert_eq!(clobbered(record), 1);
    }

    fn make(dst: u32) -> Instruction {
        Instruction::MakeArray { dst: Temp(dst), elements: vec![], spreads: vec![], elem_ty: Type::Str }
    }

    fn release(t: u32) -> Instruction {
        Instruction::Release { val: Temp(t), ty: arr_ty() }
    }

    fn retain(t: u32) -> Instruction {
        Instruction::Retain { val: Temp(t), ty: arr_ty() }
    }

    fn kinds(v: &[ExactViolation]) -> Vec<ExactKind> {
        v.iter().map(|x| x.kind).collect()
    }

    #[test]
    fn balanced_make_release_is_clean() {
        let f = func(vec![blk(0, vec![make(0), release(0)], Terminator::Return(None))], vec![], vec![(Temp(0), arr_ty())], Type::Null);
        assert!(run(&f).is_empty());
    }

    /// `t1 = m[k]` (a `S | Null` node), `t2 = t1 as S`, then `tail`.
    fn narrowed_node(tail: Vec<Instruction>, taken: bool) -> LinFunction {
        let variant = |k: &str| Type::Object {
            fields: [("kind".to_string(), Type::StrLit(k.into())), ("n".to_string(), Type::Int32)].into_iter().collect(),
            sealed: true,
            name: None,
        };
        let sum = Type::Union(vec![variant("a"), variant("b")]);
        let nullable = Type::Union(vec![variant("a"), variant("b"), Type::Null]);
        let map = Type::Map { key: Box::new(Type::Str), value: Box::new(sum.clone()), name: None };
        let list = Type::Array(Box::new(sum.clone()));
        let mut instrs = vec![
            Instruction::Index {
                dst: Temp(1), object: Temp(0), key: Temp(3), obj_ty: map.clone(), key_ty: Type::Str,
                result_ty: nullable.clone(), nonneg: false, proven_inbounds: false,
            },
            Instruction::Coerce { dst: Temp(2), src: Temp(1), from_ty: nullable.clone(), to_ty: sum.clone() },
        ];
        instrs.extend(tail);
        let mut f = func(
            vec![blk(0, instrs, Terminator::Return(None))],
            vec![(Temp(0), map), (Temp(3), Type::Str), (Temp(4), list)],
            vec![(Temp(1), nullable.clone()), (Temp(2), sum.clone()), (Temp(5), Type::Null)],
            Type::Null,
        );
        f.repr = vec![crate::repr::Repr::Unknown; 6];
        f.repr[1] = crate::repr::Repr::Packed(crate::repr::Layout::NullableSumNode { sum_ty: sum.clone() });
        f.repr[2] = crate::repr::Repr::Packed(crate::repr::Layout::SumNode { sum_ty: sum });
        if taken {
            f.rc_taken = [Temp(1), Temp(2)].into_iter().collect();
        }
        f
    }

    fn push_node() -> Instruction {
        Instruction::CallIntrinsic { dst: Temp(5), intrinsic: Intrinsic::Push, args: vec![Temp(4), Temp(2)], ret_ty: Type::Null }
    }

    #[test]
    fn a_narrowed_node_pushed_into_a_list_is_handed_over() {
        assert!(run(&narrowed_node(vec![push_node()], true)).is_empty());
    }

    #[test]
    fn a_narrowed_node_that_is_never_handed_over_leaks() {
        assert_eq!(kinds(&run(&narrowed_node(vec![], true))), vec![ExactKind::Leak]);
        assert_eq!(kinds(&run(&narrowed_node(vec![push_node()], false))), vec![ExactKind::Leak]);
    }

    #[test]
    fn unreleased_value_leaks() {
        let f = func(vec![blk(0, vec![make(0)], Terminator::Return(None))], vec![], vec![(Temp(0), arr_ty())], Type::Null);
        assert_eq!(kinds(&run(&f)), vec![ExactKind::Leak]);
    }

    #[test]
    fn returning_a_borrowed_parameter_without_a_retain_is_flagged() {
        let f = func(vec![blk(0, vec![], Terminator::Return(Some(Temp(0))))], vec![(Temp(0), arr_ty())], vec![], arr_ty());
        assert_eq!(kinds(&run(&f)), vec![ExactKind::ConsumeUnowned]);
    }

    #[test]
    fn returning_a_retained_parameter_is_clean() {
        let f = func(vec![blk(0, vec![retain(0)], Terminator::Return(Some(Temp(0))))], vec![(Temp(0), arr_ty())], vec![], arr_ty());
        assert!(run(&f).is_empty());
    }

    #[test]
    fn releasing_a_borrowed_parameter_is_flagged() {
        let f = func(vec![blk(0, vec![release(0)], Terminator::Return(None))], vec![(Temp(0), arr_ty())], vec![], Type::Null);
        assert_eq!(kinds(&run(&f)), vec![ExactKind::ReleaseUnowned]);
    }

    #[test]
    fn retain_then_release_of_a_borrowed_parameter_is_clean() {
        let f = func(vec![blk(0, vec![retain(0), release(0)], Terminator::Return(None))], vec![(Temp(0), arr_ty())], vec![], Type::Null);
        assert!(run(&f).is_empty());
    }

    #[test]
    fn double_release_is_flagged() {
        let f = func(
            vec![blk(0, vec![make(0), release(0), release(0)], Terminator::Return(None))],
            vec![],
            vec![(Temp(0), arr_ty())],
            Type::Null,
        );
        assert_eq!(kinds(&run(&f)), vec![ExactKind::ReleaseUnowned]);
    }

    #[test]
    fn use_after_release_is_flagged() {
        let f = func(
            vec![blk(
                0,
                vec![
                    make(0),
                    release(0),
                    Instruction::CallIntrinsic { dst: Temp(1), intrinsic: Intrinsic::Length, args: vec![Temp(0)], ret_ty: Type::Int64 },
                ],
                Terminator::Return(None),
            )],
            vec![],
            vec![(Temp(0), arr_ty()), (Temp(1), Type::Int64)],
            Type::Null,
        );
        assert!(kinds(&run(&f)).contains(&ExactKind::UseAfterRelease));
    }

    #[test]
    fn released_on_one_arm_only_leaks_on_the_other() {
        let cond = Instruction::Const { dst: Temp(1), val: Const::Bool(true) };
        let f = func(
            vec![
                blk(0, vec![make(0), cond], Terminator::CondJump { cond: Temp(1), then_block: BlockId(1), else_block: BlockId(2) }),
                blk(1, vec![release(0)], Terminator::Return(None)),
                blk(2, vec![], Terminator::Return(None)),
            ],
            vec![],
            vec![(Temp(0), arr_ty()), (Temp(1), Type::Bool)],
            Type::Null,
        );
        let v = run(&f);
        assert_eq!(kinds(&v), vec![ExactKind::Leak]);
        assert_eq!(v[0].block, 2);
    }

    #[test]
    fn a_value_handed_to_a_returned_phi_is_moved_not_leaked() {
        let cond = Instruction::Const { dst: Temp(1), val: Const::Bool(true) };
        let f = func(
            vec![
                blk(0, vec![cond], Terminator::CondJump { cond: Temp(1), then_block: BlockId(1), else_block: BlockId(2) }),
                blk(1, vec![make(2)], Terminator::Jump(BlockId(3))),
                blk(2, vec![make(3)], Terminator::Jump(BlockId(3))),
                blk(
                    3,
                    vec![Instruction::Phi { dst: Temp(4), ty: arr_ty(), incomings: vec![(Temp(2), BlockId(1)), (Temp(3), BlockId(2))] }],
                    Terminator::Return(Some(Temp(4))),
                ),
            ],
            vec![],
            vec![(Temp(1), Type::Bool), (Temp(2), arr_ty()), (Temp(3), arr_ty()), (Temp(4), arr_ty())],
            arr_ty(),
        );
        assert!(run(&f).is_empty(), "{:?}", run(&f));
    }

    #[test]
    fn a_named_nullable_is_boxed_only_when_its_alias_is_not_a_sealed_record() {
        // `Named("T") | Null` is the raw nullable `*T` when `T` is a registered sealed record alias (#181), and a
        // `TaggedVal*` box otherwise. Only the boxed form is tracked as a box; the raw form is counted directly.
        let rec = Type::Object { fields: [("v".to_string(), Type::Int32)].into_iter().collect(), sealed: true, name: None };
        assert!(Type::register_record_alias("RcExactRawRec", &rec));
        let raw = Type::Union(vec![Type::Named("RcExactRawRec".into()), Type::Null]);
        let boxed = Type::Union(vec![Type::Named("RcExactUnregistered".into()), Type::Null]);
        assert!(!named_nullable_is_boxed(&raw));
        assert!(counted_rc_ty(&raw));
        assert!(named_nullable_is_boxed(&boxed));
        assert!(!counted_rc_ty(&boxed));
        assert!(is_tracked_ty(&raw) && is_tracked_ty(&boxed));
        // neither is a plain record or a non-nullable alias
        assert!(!named_nullable_is_boxed(&rec));
        assert!(!named_nullable_is_boxed(&Type::Named("RcExactRawRec".into())));
    }

    #[test]
    fn an_int_literal_field_of_a_record_is_a_fresh_box_whatever_holds_the_record() {
        // codegen boxes a pure `IntLit`-union field (`lin_box_int32`) out of a packed record, a nullable record and a
        // sealed record held boxed (the third branch of `compile_ir_field_get`); a union-typed object is read through the
        // `Index` path instead, and an ordinary field is a borrow
        let status = Type::Union(vec![Type::IntLit(0), Type::IntLit(1), Type::IntLit(2)]);
        let fields: indexmap::IndexMap<String, Type> = [("name".to_string(), Type::Str), ("status".to_string(), status)].into_iter().collect();
        let job = Type::Object { fields: fields.clone().into(), sealed: true, name: None };
        let boxed = func(vec![blk(0, vec![], Terminator::Return(None))], vec![(Temp(0), job.clone())], vec![], Type::Null);
        assert!(field_get_fresh(&boxed, Temp(0), &job, "status"), "a sealed record held boxed");
        assert!(!field_get_fresh(&boxed, Temp(0), &job, "name"), "a string field is a borrow");
        let either = Type::Union(vec![job.clone(), Type::Str]);
        assert!(!field_get_fresh(&boxed, Temp(0), &either, "status"), "a union object goes through `Index`");
        let mut packed = boxed.clone();
        packed.repr = vec![crate::repr::Repr::Packed(crate::repr::Layout::PackedStruct { fields: fields.clone() })];
        assert!(field_get_fresh(&packed, Temp(0), &job, "status"), "a packed record");
        let mut nullable = boxed.clone();
        nullable.repr = vec![crate::repr::Repr::Packed(crate::repr::Layout::NullableRecord { fields })];
        assert!(field_get_fresh(&nullable, Temp(0), &Type::Union(vec![job, Type::Null]), "status"), "a non-null nullable record");
    }

    #[test]
    fn a_loop_phi_that_carries_itself_keeps_its_count() {
        // `m = phi(m0, m)`: a container updated in place comes back around the loop as itself, so the back edge
        // carries the entry edge's count and the single release after the loop balances it.
        let cond = Instruction::Const { dst: Temp(2), val: Const::Bool(true) };
        let f = func(
            vec![
                blk(0, vec![make(0)], Terminator::Jump(BlockId(1))),
                blk(
                    1,
                    vec![Instruction::Phi { dst: Temp(1), ty: arr_ty(), incomings: vec![(Temp(0), BlockId(0)), (Temp(1), BlockId(2))] }, cond],
                    Terminator::CondJump { cond: Temp(2), then_block: BlockId(2), else_block: BlockId(3) },
                ),
                blk(2, vec![], Terminator::Jump(BlockId(1))),
                blk(3, vec![release(1)], Terminator::Return(None)),
            ],
            vec![],
            vec![(Temp(0), arr_ty()), (Temp(1), arr_ty()), (Temp(2), Type::Bool)],
            Type::Null,
        );
        assert!(run(&f).is_empty(), "{:?}", run(&f));
    }

    #[test]
    fn a_function_typed_parameter_is_a_borrow() {
        // The caller keeps its reference across the call (PERFORMANCE.md § Ownership insertion stage 9h): the callee neither owes a release
        // nor may it release the parameter without first retaining it.
        let fty = Type::Function { params: vec![], ret: Box::new(Type::Null), required: 0, lset: lin_check::types::LambdaSet::Top, opaque: false };
        let clean = func(vec![blk(0, vec![], Terminator::Return(None))], vec![(Temp(0), fty.clone())], vec![], Type::Null);
        assert!(run(&clean).is_empty());
        let over = func(
            vec![blk(0, vec![Instruction::Release { val: Temp(0), ty: fty.clone() }], Terminator::Return(None))],
            vec![(Temp(0), fty)],
            vec![],
            Type::Null,
        );
        assert_eq!(kinds(&run(&over)), vec![ExactKind::ReleaseUnowned]);
    }

    #[test]
    fn a_stored_element_is_consumed() {
        // `[x]` takes the reference: no release of `x` afterwards.
        let ok = func(
            vec![blk(
                0,
                vec![make(0), Instruction::MakeArray { dst: Temp(1), elements: vec![Temp(0)], spreads: vec![], elem_ty: arr_ty() }, release(1)],
                Terminator::Return(None),
            )],
            vec![],
            vec![(Temp(0), arr_ty()), (Temp(1), Type::Array(Box::new(arr_ty())))],
            Type::Null,
        );
        assert!(run(&ok).is_empty(), "{:?}", run(&ok));
    }

    fn unwind_sets(f: &LinFunction) -> HashMap<(BlockId, usize), Vec<UnwindRelease>> {
        let m = LinModule { functions: vec![f.clone()], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() };
        unwind_cleanup_sets(&m).into_iter().map(|((_, b, i), v)| ((b, i), v)).collect()
    }

    fn call(dst: u32, args: Vec<Temp>) -> Instruction {
        Instruction::Call { dst: Temp(dst), callee: CallTarget::Named("f".into()), args, ret_ty: Type::Int32 }
    }

    #[test]
    fn a_faulting_call_unwinds_with_what_the_frame_holds() {
        // t0 is owned across the call and released after it: an unwind at the call must release it once.
        // The call's own result (t1) is not held there, and the release itself cannot fault.
        let f = func(
            vec![blk(0, vec![make(0), call(1, vec![Temp(0)]), release(0)], Terminator::Return(Some(Temp(1))))],
            vec![],
            vec![(Temp(0), arr_ty()), (Temp(1), Type::Int32)],
            Type::Int32,
        );
        let sets = unwind_sets(&f);
        let at_call = sets.get(&(BlockId(0), 1)).expect("the call has a cleanup set");
        assert_eq!(at_call.len(), 1);
        assert_eq!((at_call[0].temp, at_call[0].count, at_call[0].shell), (Temp(0), 1, false));
        assert!(!sets.contains_key(&(BlockId(0), 0)), "nothing is held before the array exists");
        assert!(!sets.contains_key(&(BlockId(0), 2)), "a release does not fault");
    }

    #[test]
    fn a_retained_reference_is_released_on_unwind_and_a_consumed_one_is_not() {
        // t0 is retained (two references held) across the first call; the array store then consumes one.
        let f = func(
            vec![blk(
                0,
                vec![
                    make(0),
                    retain(0),
                    call(2, vec![Temp(0)]),
                    Instruction::MakeArray { dst: Temp(1), elements: vec![Temp(0)], spreads: vec![], elem_ty: arr_ty() },
                    call(3, vec![Temp(1)]),
                    release(0),
                    release(1),
                ],
                Terminator::Return(Some(Temp(3))),
            )],
            vec![],
            vec![(Temp(0), arr_ty()), (Temp(1), Type::Array(Box::new(arr_ty()))), (Temp(2), Type::Int32), (Temp(3), Type::Int32)],
            Type::Int32,
        );
        let sets = unwind_sets(&f);
        let first = &sets[&(BlockId(0), 2)];
        assert_eq!((first[0].temp, first[0].count), (Temp(0), 2));
        let second = &sets[&(BlockId(0), 4)];
        let by_temp: HashMap<Temp, u32> = second.iter().map(|r| (r.temp, r.count)).collect();
        assert_eq!(by_temp.get(&Temp(0)), Some(&1));
        assert_eq!(by_temp.get(&Temp(1)), Some(&1));
    }

    fn module_of(f: &LinFunction) -> LinModule {
        LinModule { functions: vec![f.clone()], global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new(), heap_facts: None, immutable: None, imported: false, initialises: Default::default(), reading_params: Default::default(), foreign_symbols: Default::default() }
    }

    #[test]
    fn a_fixpoint_that_hits_its_cap_yields_no_cleanup() {
        let f = func(
            vec![blk(0, vec![make(0), call(1, vec![Temp(0)]), release(0)], Terminator::Return(Some(Temp(1))))],
            vec![],
            vec![(Temp(0), arr_ty()), (Temp(1), Type::Int32)],
            Type::Int32,
        );
        assert!(!unwind_cleanup_sets_capped(&module_of(&f), None).is_empty());
        assert!(unwind_cleanup_sets_capped(&module_of(&f), Some(0)).is_empty(), "an unconverged state must not produce releases");
    }

    #[test]
    fn a_value_whose_only_later_use_is_a_phi_input_is_still_held() {
        let f = func(
            vec![
                blk(0, vec![make(0), call(1, vec![]), ], Terminator::Jump(BlockId(1))),
                blk(
                    1,
                    vec![Instruction::Phi { dst: Temp(2), ty: arr_ty(), incomings: vec![(Temp(0), BlockId(0))] }, release(2)],
                    Terminator::Return(Some(Temp(1))),
                ),
            ],
            vec![],
            vec![(Temp(0), arr_ty()), (Temp(1), Type::Int32), (Temp(2), arr_ty())],
            Type::Int32,
        );
        let sets = unwind_sets(&f);
        let at_call = sets.get(&(BlockId(0), 1)).expect("the call unwinds with the phi input held");
        assert_eq!((at_call[0].temp, at_call[0].count), (Temp(0), 1));
    }

    #[test]
    fn an_operand_whose_class_the_result_joins_is_still_held() {
        // `t1 = Copy t0` puts both in one class; the copy faults nothing, but the call after it must still release it.
        let f = func(
            vec![blk(0, vec![make(0), Instruction::Copy { dst: Temp(1), src: Temp(0) }, call(2, vec![Temp(1)]), release(0)], Terminator::Return(Some(Temp(2))))],
            vec![],
            vec![(Temp(0), arr_ty()), (Temp(1), arr_ty()), (Temp(2), Type::Int32)],
            Type::Int32,
        );
        let sets = unwind_sets(&f);
        assert_eq!(sets[&(BlockId(0), 2)][0].count, 1);
    }

    #[test]
    fn a_boxed_scalar_operand_is_released_on_unwind_though_the_model_keeps_no_count_for_it() {
        let any = Type::TypeVar(u32::MAX);
        let f = func(
            vec![blk(
                0,
                vec![
                    Instruction::Const { dst: Temp(0), val: Const::Int(123456, Type::Int32) },
                    Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: Type::Int32, to_ty: any.clone() },
                    call(2, vec![Temp(1)]),
                    Instruction::Release { val: Temp(1), ty: any.clone() },
                ],
                Terminator::Return(Some(Temp(2))),
            )],
            vec![],
            vec![(Temp(0), Type::Int32), (Temp(1), any), (Temp(2), Type::Int32)],
            Type::Int32,
        );
        let sets = unwind_sets(&f);
        let at_call = sets.get(&(BlockId(0), 2)).expect("the call unwinds with the box live");
        assert_eq!((at_call[0].temp, at_call[0].count, at_call[0].shell), (Temp(1), 1, false));
        assert!(!sets.contains_key(&(BlockId(0), 1)), "the box does not exist before its Coerce");
    }

    #[test]
    fn a_cell_the_frame_has_not_freed_is_released_on_unwind() {
        let f = func(
            vec![blk(
                0,
                vec![
                    make(0),
                    Instruction::MakeCell { dst: Temp(1), init: Temp(0), ty: arr_ty(), stack: false },
                    call(2, vec![]),
                    Instruction::FreeCell { cell: Temp(1), ty: arr_ty(), stack: false },
                ],
                Terminator::Return(Some(Temp(2))),
            )],
            vec![],
            vec![(Temp(0), arr_ty()), (Temp(1), Type::Int64), (Temp(2), Type::Int32)],
            Type::Int32,
        );
        let sets = unwind_sets(&f);
        let at_call = &sets[&(BlockId(0), 2)];
        assert!(at_call.iter().any(|r| r.temp == Temp(1) && r.cell == Some(false)), "the unfreed cell is in the set: {at_call:?}");
        assert!(!sets.contains_key(&(BlockId(0), 3)), "a FreeCell does not fault");
    }

    #[test]
    fn a_returned_scalar_box_is_owned_until_the_return() {
        // No `Release` anywhere: the box is handed to the caller by the `Return`, so a fault before it frees the box.
        let any = Type::TypeVar(u32::MAX);
        let f = func(
            vec![blk(
                0,
                vec![
                    Instruction::Const { dst: Temp(0), val: Const::Int(123456, Type::Int32) },
                    Instruction::Coerce { dst: Temp(1), src: Temp(0), from_ty: Type::Int32, to_ty: any.clone() },
                    call(2, vec![]),
                ],
                Terminator::Return(Some(Temp(1))),
            )],
            vec![],
            vec![(Temp(0), Type::Int32), (Temp(1), any), (Temp(2), Type::Int32)],
            Type::TypeVar(u32::MAX),
        );
        let sets = unwind_sets(&f);
        assert_eq!(sets[&(BlockId(0), 2)][0].temp, Temp(1));
        assert!(run(&f).is_empty(), "the model balances the returned box: {:?}", run(&f));
    }

    #[test]
    fn a_borrowed_parameter_is_not_released_on_unwind() {
        let f = func(
            vec![blk(0, vec![call(1, vec![Temp(0)])], Terminator::Return(Some(Temp(1))))],
            vec![(Temp(0), arr_ty())],
            vec![(Temp(1), Type::Int32)],
            Type::Int32,
        );
        assert!(unwind_sets(&f).is_empty());
    }
}
