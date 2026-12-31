//! The ownership insertion pass (simplification stage 9; PERFORMANCE.md § Ownership insertion).
//!
//! Lowering used to place every `Retain` / `Release` by hand (`register_owned`, `own_for_read`,
//! scope-exit releases, keep sets). That is deleted (stage 9 item 8): the lowerer emits no RC, and this
//! pass is the only source of it. It derives it, Perceus-style, from two facts the IR already carries:
//!
//! * **what each definition gives the function** ([`Def`]): an owned +1 (a call result, a literal, a
//!   `Phi`), a view borrowed from a parent value (a field / element read), a borrowed global, or a
//!   reference the function must take itself (`RetainAtDef`); and
//! * **what each use does to its operand** ([`Use`]): `Borrow` (read only) or `Consume` (takes over
//!   one reference: a return, a container store, an `Own` intrinsic parameter, a `Phi` edge). These mirror, instruction by instruction, what codegen and the runtime
//!   do, which is also what `rc_exact` (the independent exact verifier) models.
//!
//! The algorithm, per alias class (`Copy` / `Bind` / identity `Coerce` share one count):
//!
//! * a class that owns a reference (holds a *token*) holds it exactly while it is live;
//! * a `Consume` that is not the class's last use takes a new reference first (`Retain`); the last use
//!   moves the token, so a value used once and handed on costs nothing;
//! * after the last `Borrow` use of a held class, `Release`; a held class that dies on one arm of a
//!   branch is released on that edge (splitting the edge when needed);
//! * a consume of a class the function does not own (a parameter, a view) retains first;
//! * a view of a parent stays valid because every use of the view is also a use of the parent (the
//!   parent's token is held until the view's last use); a view whose live range crosses an instruction
//!   that may mutate or free (a call, a store) pins its own reference at the read instead.
//!
//! A class is only handled when every def and every use of every member is in the tables above. A class
//! that is not (an instruction or conversion whose ownership the tables do not describe) would have no
//! RC at all, so it is an internal compiler error naming the function, the type and the reason
//! (`scripts/rc-untaken-check.sh` keeps the repository's corpus at zero of them). The tables still read
//! `Retain` / `Release` / `CloneBox` / `FreeBoxShell*` / `*IfDistinct` in their input, which a unit test
//! may hand-write; the lowerer no longer emits any, and the pass strips those of the classes it takes.
//!
//! The pass always runs (there is no opt-out). `LIN_RC_INSERT_STATS=1` prints how many classes were
//! taken and why the rest were not (and reports instead of failing on an untaken class).

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use lin_check::types::Type;
use lin_parse::ast::BinOp as Op;

use crate::ir::*;
use crate::lower as conv;
use crate::ownership_verify::intrinsic_conventions;

/// `LIN_DUMP_FINAL_IR=<substr>`: print the final IR (after every pass) of the functions whose name contains the text.
pub fn dump_final_if_requested(module: &LinModule) {
    static W: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let Some(want) = W.get_or_init(|| std::env::var("LIN_DUMP_FINAL_IR").ok()) else { return };
    for f in &module.functions {
        let nm = f.name.clone().unwrap_or_else(|| format!("fn#{}", f.id.0));
        if nm.contains(want.as_str()) {
            eprintln!("=== FINAL fn {nm} ===");
            for b in &f.blocks {
                eprintln!("  block {}:", b.id.0);
                for i in &b.instructions {
                    if !matches!(i, Instruction::DebugDeclare { .. }) {
                        eprintln!("    {}", format!("{i:?}").chars().take(200).collect::<String>());
                    }
                }
                eprintln!("    term: {:?}", b.terminator);
            }
        }
    }
}

#[derive(Default, Debug)]
pub struct Stats {
    pub classes: usize,
    pub taken: usize,
    pub retains: usize,
    pub releases: usize,
    pub stripped: usize,
    pub reasons: BTreeMap<String, usize>,
    /// Boxed-union classes (a subset of `classes` / `taken`).
    pub union_classes: usize,
    pub union_taken: usize,
    /// `LIN_BOX_AUDIT=1`: how the boxes made by `Coerce` are ended (kind | the categories of their uses).
    pub boxes: BTreeMap<String, usize>,
    /// The classes the pass does not model, one line each (function, type, reason). Non-empty means the module has
    /// values with no reference counting at all: the driver must fail the compilation ([`untaken_error`]).
    pub untaken: Vec<String>,
}

/// The internal-compiler-error text for the classes `run` left untaken (`Stats::untaken`).
pub fn untaken_error(untaken: &[String]) -> String {
    format!(
        "internal compiler error: the ownership pass (rc_insert) does not model {} value(s), which would be left with no reference counting:\n{}\nPlease report this at https://github.com/Lin-Language/Lin/issues with the program that triggers it.",
        untaken.len(),
        untaken.join("\n")
    )
}

/// Debug knobs, read once. `LIN_RC_INSERT_ONLY=<substr>` / `_SKIP=<substr>` restrict the pass to functions
/// whose name (or `fn#<id>`) matches, which bisects a miscompile to a function; `_CLASSES=<k>` takes only
/// the first k classes of each selected function (by temp order), which bisects it to a class;
/// `_DUMP=<substr>` prints the selected functions after the pass; `_STATS=1` prints what was taken and
/// why the rest were not (diagnostics only: an untaken class still fails the compilation).
/// `_FORCE_UNTAKEN=<substr>` treats every class of the matching functions as unmodelled, which is how the tests
/// exercise the internal-compiler-error path without a real gap in the tables.
struct Knobs {
    only: Option<String>,
    skip: Option<String>,
    classes: Option<usize>,
    dump: Option<String>,
    stats: bool,
    force_untaken: Option<String>,
}

/// `LIN_RC_INSERT_CLASSES`: the number of classes the pass manages; unset or unparsable means all of them.
pub(crate) fn classes_knob() -> Option<usize> {
    std::env::var("LIN_RC_INSERT_CLASSES").ok().and_then(|v| v.parse().ok())
}

fn knobs() -> &'static Knobs {
    static K: std::sync::OnceLock<Knobs> = std::sync::OnceLock::new();
    K.get_or_init(|| Knobs {
        only: std::env::var("LIN_RC_INSERT_ONLY").ok(),
        skip: std::env::var("LIN_RC_INSERT_SKIP").ok(),
        classes: classes_knob(),
        dump: std::env::var("LIN_RC_INSERT_DUMP").ok(),
        stats: std::env::var_os("LIN_RC_INSERT_STATS").is_some(),
        force_untaken: std::env::var("LIN_RC_INSERT_FORCE_UNTAKEN").ok(),
    })
}

/// `closed_world`: `imported` holds the return-alias facts of the WHOLE program (`box_shell::whole_program_alias_facts`),
/// so every function an indirect call can reach is known; without it an indirect call's result is an unknown.
pub fn run(module: &mut LinModule, imported: &HashMap<String, bool>, closed_world: bool) -> Stats {
    let k = knobs();
    let mut stats = Stats::default();
    let arity = Env {
        ret_alias: module.functions.iter().map(|f| (f.id, f.ret_may_alias)).collect(),
        named_alias: module.functions.iter().filter_map(|f| f.name.clone().map(|n| (n, f.ret_may_alias))).chain(imported.iter().map(|(k, v)| (k.clone(), *v))).collect(),
        any_alias: !closed_world || imported.get(crate::box_shell::ANY_ALIAS_KEY).copied().unwrap_or(false) || module.functions.iter().any(|f| f.ret_may_alias),
    };
    module.heap_facts = closed_world.then(|| std::sync::Arc::new(imported.clone()));
    let writes = crate::rc_elide::Writes::build(module);
    let mut untaken: Vec<String> = Vec::new();
    for f in &mut module.functions {
        let nm = f.name.clone().unwrap_or_else(|| format!("fn#{}", f.id.0));
        // A function skipped by LIN_RC_INSERT_ONLY / _SKIP gets no RC at all (a debugging aid: its values leak).
        let go = k.only.as_ref().is_none_or(|o| nm.contains(o.as_str())) && k.skip.as_ref().is_none_or(|o| !nm.contains(o.as_str()));
        if !go {
            continue;
        }
        // A function whose classes are not all taken as lowered gets its borrowed boxed-union reads materialised (a
        // `CloneBox` after each, `materialize_union_reads`), which is the shape the pass models, and is analysed again
        // from the lowered IR.
        // A boxed union read out of a mutable module slot or a cell is a view of the variable's own box, which any
        // assignment of the variable frees: it always gets its own `CloneBox`, and
        // `rc_elide` removes the clones that nothing assigning the variable can reach.
        // (a borrowed `__valref` wrapper hands its global back without a reference: its read is the result, not a view)
        if !returns_borrowed(f) && materialize_union_reads(f, true) {
            crate::repr::mark_flat_nullable_fn(f);
        }
        let lowered = (!union_read_sites(f, false).is_empty()).then(|| f.clone());
        let mut trial = Stats::default();
        QUIET.with(|q| q.set(lowered.is_some()));
        let first = run_fn(f, &mut trial, &arity, &writes);
        QUIET.with(|q| q.set(false));
        match lowered {
            Some(mut g) if !first.is_empty() => {
                materialize_union_reads(&mut g, false);
                crate::repr::mark_flat_nullable_fn(&mut g);
                *f = g;
                untaken.extend(run_fn(f, &mut stats, &arity, &writes));
            }
            // (the quiet first attempt stands: with LIN_RC_INSERT_WHY its lines are printed by analysing it again)
            Some(g) if why_on() => {
                *f = g;
                untaken.extend(run_fn(f, &mut stats, &arity, &writes));
            }
            _ => {
                stats.merge(trial);
                untaken.extend(first);
            }
        }
        if k.dump.as_ref().is_some_and(|w| nm.contains(w.as_str())) {
            eprintln!("=== rc_insert fn {nm} ===");
            for b in &f.blocks {
                eprintln!("  block {}:", b.id.0);
                for i in &b.instructions {
                    eprintln!("    {}", format!("{i:?}").chars().take(400).collect::<String>());
                }
                eprintln!("    term: {:?}", b.terminator);
            }
        }
    }
    // The pass is the only source of RC (PERFORMANCE.md § Ownership insertion, stage 9 item 8): a class it does not model has no RC at all, so
    // the driver fails the compilation with an internal compiler error (`Stats::untaken`, `untaken_error`), not a
    // silent leak or use after free, whatever the knobs (`LIN_RC_INSERT_STATS` only adds the stats line below first).
    // (`scripts/rc-untaken-check.sh` keeps the repository's corpus at zero of them.) Classes cut off by the
    // `LIN_RC_INSERT_CLASSES` bisecting knob are not reported: leaving them unmanaged is what the knob is for.
    if box_audit_on() {
        for (k, n) in &stats.boxes {
            eprintln!("[box-audit] {n:6} {k}");
        }
    }
    if k.stats {
        eprintln!(
            "[rc-insert] classes {} taken {} (unions {} taken {}) (inserted {} retain / {} release, stripped {}); untaken: {:?}",
            stats.classes, stats.taken, stats.union_classes, stats.union_taken, stats.retains, stats.releases, stats.stripped, stats.reasons
        );
    }
    stats.untaken = untaken;
    stats
}

impl Stats {
    fn merge(&mut self, o: Stats) {
        self.classes += o.classes;
        self.taken += o.taken;
        self.retains += o.retains;
        self.releases += o.releases;
        self.stripped += o.stripped;
        self.union_classes += o.union_classes;
        self.union_taken += o.union_taken;
        for (k, v) in o.reasons {
            *self.reasons.entry(k).or_insert(0) += v;
        }
        for (k, v) in o.boxes {
            *self.boxes.entry(k).or_insert(0) += v;
        }
    }
}

/// The borrowed reads of a boxed union (`TaggedVal*`) out of a container, a cell or a module slot, by (block index,
/// instruction index): a pointer to a box someone else owns, valid only until that owner changes. A read the tables
/// call fresh (`rc_exact::index_instr_fresh` / `field_get_fresh`) owns its box and is not one.
/// `variables`: the reads of a mutable module slot or a cell only; otherwise the reads out of a container only.
fn union_read_sites(func: &LinFunction, variables: bool) -> Vec<(usize, usize, Temp)> {
    let mut out = Vec::new();
    for (bi, b) in func.blocks.iter().enumerate() {
        for (ii, i) in b.instructions.iter().enumerate() {
            let dst = match i {
                Instruction::CellGet { dst, .. } | Instruction::GlobalValGet { dst, immutable: false, .. } if variables => *dst,
                _ if variables => continue,
                Instruction::Index { dst, object, obj_ty, key_ty, result_ty, .. } if !crate::rc_exact::index_instr_fresh(func, *object, obj_ty, key_ty, result_ty) => *dst,
                Instruction::FieldGet { dst, object, obj_ty, field, .. } if !crate::rc_exact::field_get_fresh(func, *object, obj_ty, field) => *dst,
                Instruction::SealedArrayFieldGet { dst, .. } | Instruction::BoxedArrayFieldGet { dst, .. } => *dst,
                _ => continue,
            };
            if is_union(func, dst) && matches!(func.repr_of(dst), crate::repr::Repr::Boxed(_)) {
                out.push((bi, ii, dst));
            }
        }
    }
    out
}

/// Give every borrowed boxed-union read ([`union_read_sites`]) a `CloneBox` of its own right after the read, and point
/// every later use at the clone. This is the shape the tables model for a read that is consumed, live across a store
/// or call, or merged: the clone is the reader's own box (`Def::Owned`), or, when it is only ever borrowed and its
/// container cannot change under it, a view the pass turns back into a plain `Copy` (`Cx::clone_views`), so a read
/// that needs nothing costs nothing. The lowerer used to emit these clones itself (`own_for_read`, deleted with the
/// rest of its RC in stage 9 item 8); the pass now adds them only to the functions it could not take as lowered.
/// Returns whether anything changed.
fn materialize_union_reads(func: &mut LinFunction, variables: bool) -> bool {
    let sites = union_read_sites(func, variables);
    if sites.is_empty() {
        return false;
    }
    let mut next = func.temp_count;
    let mut renames: Vec<(Temp, Temp)> = Vec::new();
    // insert back to front so the recorded indices stay valid
    for &(bi, ii, read) in sites.iter().rev() {
        let clone = Temp(next);
        next += 1;
        let ty = ty_of(func, read);
        let b = &mut func.blocks[bi];
        b.instructions.insert(ii + 1, Instruction::CloneBox { dst: clone, src: read, ty: ty.clone() });
        if b.instr_spans.len() + 1 == b.instructions.len() && ii < b.instr_spans.len() {
            let span = b.instr_spans[ii];
            b.instr_spans.insert(ii + 1, span);
        }
        func.temp_types.insert(clone, ty);
        renames.push((read, clone));
    }
    func.temp_count = next;
    if func.repr.len() < next as usize {
        func.repr.resize(next as usize, crate::repr::Repr::boxed_opaque());
    }
    for &(read, clone) in &renames {
        func.repr[clone.0 as usize] = func.repr_of(read);
    }
    let map: HashMap<Temp, Temp> = renames.into_iter().collect();
    let clones: HashSet<Temp> = map.values().copied().collect();
    for b in &mut func.blocks {
        for i in &mut b.instructions {
            // the clone itself reads the original; a debug declaration names it
            if matches!(i, Instruction::CloneBox { dst, .. } if clones.contains(dst)) || matches!(i, Instruction::DebugDeclare { .. }) {
                continue;
            }
            for old in crate::liveness::instr_use_def(i).0 {
                if let Some(&new) = map.get(&old) {
                    crate::rc_elide::substitute_temp_in_instr(i, old, new);
                }
            }
        }
        let sub = |t: &mut Temp| {
            if let Some(n) = map.get(t) {
                *t = *n;
            }
        };
        match &mut b.terminator {
            Terminator::Return(Some(t)) => sub(t),
            Terminator::CondJump { cond, .. } => sub(cond),
            Terminator::Switch { val, .. } => sub(val),
            Terminator::TailCall { args, .. } => args.iter_mut().for_each(sub),
            _ => {}
        }
    }
    true
}

/// The temps `repr::mark_flat_nullable` holds as a flat `{ i1, i64 }` (decided before this pass runs).
fn flat_temps(func: &LinFunction) -> HashSet<Temp> {
    (0..func.temp_count).map(Temp).filter(|t| func.repr_of(*t).is_flat_nullable()).collect()
}

fn why_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !QUIET.with(|q| q.get()) && *ON.get_or_init(|| std::env::var_os("LIN_RC_INSERT_WHY").is_some())
}

thread_local! {
    /// Set while `run` analyses a function as lowered before materialising its union reads: the `[rc-why]` /
    /// `[rc-bad]` lines of that first attempt would describe classes the second one takes.
    static QUIET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `LIN_RC_INSERT_WHY=all`: the `[rc-why]` use lines of every class, not only the unions.
fn why_all() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LIN_RC_INSERT_WHY").is_ok_and(|v| v == "all"))
}

/// `LIN_RC_INSERT_WHY=bad` (or `all`): an `[rc-bad]` line for EVERY untaken class, with its reason and type,
/// not only the array ones. How a non-zero `scripts/rc-untaken-check.sh` count is located.
fn why_bad_all() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LIN_RC_INSERT_WHY").is_ok_and(|v| v == "all" || v == "bad"))
}

fn box_audit_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LIN_BOX_AUDIT").is_some())
}

/// The box lifecycle model of stage 9b-4: a box made by `Coerce` is an ALIAS of its payload (a string, array
/// or map: no reference taken), an OWNER of it (a record: `lin_box_record` retains), or carries no heap
/// payload (a scalar). This audit records, per box, its kind and what ends its life (a shell free, a full
/// release, a call that only borrows it, a store that moves the payload, a return, ...), which is the data
/// the lifecycle design is checked against.
fn box_audit(func: &LinFunction, out: &mut BTreeMap<String, usize>) {
    use std::collections::BTreeSet;
    let mut boxes: HashMap<Temp, &'static str> = HashMap::new();
    for i in func.blocks.iter().flat_map(|b| b.instructions.iter()) {
        if let Instruction::Coerce { dst, from_ty, to_ty, .. } = i {
            if matches!(conv::plan(from_ty, to_ty), Some(conv::ConvKind::Box)) {
                let kind = if alias_boxed(from_ty) {
                    "alias"
                } else if managed_ty(from_ty) {
                    "owner"
                } else {
                    "scalar"
                };
                boxes.insert(*dst, kind);
            }
        }
    }
    if boxes.is_empty() {
        return;
    }
    let mut uses: HashMap<Temp, BTreeSet<&'static str>> = HashMap::new();
    for b in &func.blocks {
        for i in &b.instructions {
            let (u, _) = crate::liveness::instr_use_def(i);
            for t in u {
                if !boxes.contains_key(&t) {
                    continue;
                }
                let c = match i {
                    Instruction::FreeBoxShell { .. } => "shell",
                    Instruction::FreeBoxShellIfDistinct { val, .. } => if *val == t { "shell-if-distinct" } else { "other-operand-of-if-distinct" },
                    Instruction::Release { .. } => "release",
                    Instruction::Retain { .. } => "retain",
                    Instruction::ReleaseIfDistinct { .. } | Instruction::ReleaseRawIfDistinct { .. } => "release-if-distinct",
                    Instruction::Call { callee: CallTarget::Direct(_), .. } => "call-lin",
                    Instruction::Call { callee: CallTarget::Named(n), .. } => if n.starts_with("lin_") { "call-runtime" } else { "call-lin" },
                    Instruction::Call { callee: CallTarget::Indirect(_), .. } => "call-indirect",
                    Instruction::CallIntrinsic { .. } => "intrinsic",
                    Instruction::Binary { .. } | Instruction::IsType { .. } => "read",
                    Instruction::IndexSet { .. } | Instruction::FieldSet { .. } | Instruction::MakeArray { .. } | Instruction::MakeObject { .. } | Instruction::CellSet { .. } | Instruction::GlobalValSet { .. } | Instruction::MakeClosure { .. } => "store",
                    Instruction::Phi { .. } => "phi",
                    Instruction::Copy { .. } | Instruction::Bind { .. } | Instruction::Coerce { .. } => "alias-or-convert",
                    _ => "other",
                };
                uses.entry(t).or_default().insert(c);
            }
        }
        match &b.terminator {
            Terminator::Return(Some(t)) if boxes.contains_key(t) => {
                uses.entry(*t).or_default().insert("return");
            }
            Terminator::TailCall { args, .. } => {
                for a in args.iter().filter(|a| boxes.contains_key(a)) {
                    uses.entry(*a).or_default().insert("tail-call");
                }
            }
            Terminator::CondJump { cond: t, .. } | Terminator::Switch { val: t, .. } if boxes.contains_key(t) => {
                uses.entry(*t).or_default().insert("branch");
            }
            _ => {}
        }
    }
    for (t, kind) in boxes {
        let u = uses.remove(&t).map(|s| s.into_iter().collect::<Vec<_>>().join("+")).unwrap_or_else(|| "(none)".into());
        *out.entry(format!("{kind} | {u}")).or_insert(0) += 1;
    }
}

fn is_boxed_union_ty(ty: &Type) -> bool {
    matches!(lin_check::classify::classify(ty), lin_check::classify::TypeClass::Boxed(_) | lin_check::classify::TypeClass::NamedNullable)
}

/// `LIN_BOX_AUDIT=1`: every temp of a boxed-union type (`TaggedVal*`): how it is defined and how its uses end.
fn union_audit(func: &LinFunction, out: &mut BTreeMap<String, usize>) {
    use std::collections::BTreeSet;
    let is_u = |t: &Temp| func.temp_types.get(t).is_some_and(is_boxed_union_ty);
    let mut defs: HashMap<Temp, &'static str> = HashMap::new();
    let mut uses: HashMap<Temp, BTreeSet<String>> = HashMap::new();
    for (p, _) in &func.params {
        if is_u(p) {
            defs.insert(*p, "param");
        }
    }
    for b in &func.blocks {
        for i in &b.instructions {
            let name: String = format!("{i:?}").split(|c: char| !c.is_alphanumeric()).next().unwrap_or("?").to_string();
            let (u, d) = crate::liveness::instr_use_def(i);
            for t in d {
                if is_u(&t) {
                    defs.insert(t, match i {
                        Instruction::Call { callee: CallTarget::Indirect(_), .. } => "call-indirect",
                        Instruction::Call { .. } => "call",
                        Instruction::CallIntrinsic { .. } => "intrinsic",
                        Instruction::Coerce { .. } => "coerce",
                        Instruction::CloneBox { .. } => "clonebox",
                        Instruction::Index { .. } | Instruction::FieldGet { .. } | Instruction::SealedArrayFieldGet { .. } | Instruction::BoxedArrayFieldGet { .. } => "read",
                        Instruction::Phi { .. } => "phi",
                        Instruction::Copy { .. } | Instruction::Bind { .. } => "alias",
                        Instruction::Box { .. } => "box",
                        Instruction::Unbox { .. } => "unbox",
                        Instruction::CellGet { .. } | Instruction::GlobalValGet { .. } | Instruction::EnvCapture { .. } => "slot-read",
                        _ => "other",
                    });
                }
            }
            for t in u {
                if is_u(&t) {
                    uses.entry(t).or_default().insert(name.clone());
                }
            }
        }
        match &b.terminator {
            Terminator::Return(Some(t)) if is_u(t) => {
                uses.entry(*t).or_default().insert("Return".into());
            }
            Terminator::TailCall { args, .. } => {
                for a in args.iter().filter(|a| is_u(a)) {
                    uses.entry(*a).or_default().insert("TailCall".into());
                }
            }
            _ => {}
        }
    }
    for (t, d) in defs {
        let u = uses.remove(&t).map(|s| s.into_iter().collect::<Vec<_>>().join("+")).unwrap_or_else(|| "(none)".into());
        *out.entry(format!("UNION {d} | {u}")).or_insert(0) += 1;
    }
}

// ---- facts -------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Use {
    Borrow,
    Consume,
    /// A boxed union whose PAYLOAD reference is taken by the instruction while the 16-byte shell stays with the
    /// function (an array element store: `lin_array_set` / a literal copy the tag + payload and move the payload).
    ConsumeP,
    Unknown(&'static str),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Def {
    /// A fresh +1.
    Owned,
    /// Borrowed from the value `.0` (a field / element read): valid while the parent is alive and
    /// unmodified.
    View(Temp),
    /// Borrowed from something that outlives the function body (an immutable global, a capture, a
    /// parameter).
    Stable,
    /// A borrowed read the function must pin with its own reference (a cell read, a borrowing intrinsic result).
    RetainAtDef,
    /// A read of a MUTABLE module slot: valid until something assigns the slot, so it takes its own reference
    /// only when its live range crosses an instruction that may assign that slot (see `Writes`); a read that is
    /// just indexed or stored through (`m[k] = v` on a module-level `var m`) needs none.
    Root,
    /// A `Phi`: takes one reference from each incoming edge.
    Phi,
    /// A string literal: immortal, no count to manage.
    Immortal,
    /// Same value as another temp (`Copy` / `Bind` / identity `Coerce`); handled by the class.
    Alias,
    /// A boxed union that is an ALIAS of a payload the function owns elsewhere (`lin_box_str` / `lin_box_array` /
    /// `lin_box_map` take no reference): the function holds the 16-byte shell only. The payload's class must
    /// outlive every use of the box (see `Cx::ubox_payload`).
    AliasBox,
    Unknown(&'static str),
}

/// Is `t` a temp of a scalar class (never a pointer, so never an alias of a box)?
fn is_scalar_temp(func: &LinFunction, t: Temp) -> bool {
    func.temp_types.get(&t).is_some_and(|ty| matches!(lin_check::classify::classify(ty), lin_check::classify::TypeClass::Scalar))
}

/// Is `ins` a guarded shell free that frees unconditionally (its `other` is a scalar, or a merge of fresh boxes, so never the same box) of a `val` held as a real
/// tagged box? Only then is it equivalent to a plain `FreeBoxShell` (codegen's plain free skips nullable-record / nullable-sum
/// representations, while the guarded path always calls `lin_tagged_free_box`). The `ReleaseIfDistinct` / `ReleaseRawIfDistinct`
/// forms release a payload reference, not a shell, and are modelled by their own "if-distinct" reason, so they are not covered here.
fn is_unconditional_shell_free(func: &LinFunction, cx: &Cx, ins: &Instruction) -> Option<Temp> {
    let Instruction::FreeBoxShellIfDistinct { val, other } = ins else { return None };
    if !matches!(func.repr_of(*val), crate::repr::Repr::Boxed(_)) || !is_union(func, *val) {
        return None;
    }
    // `other` is not a pointer at run time (a scalar, or a `Scalar | Null` held as the flat `{ i1, i64 }`
    // aggregate): codegen's `_` arm calls the plain `lin_tagged_free_box`, so the free is unconditional.
    if is_scalar_temp(func, *other) || matches!(func.repr_of(*other), crate::repr::Repr::FlatScalar(_) | crate::repr::Repr::FlatNullable { .. }) {
        return Some(*val);
    }
    // ... or its `other` is a merge of fresh boxes (`fresh_box_merges`) none of which is `val` itself
    let root = |t: Temp| cx.alias_root.get(&t).copied().unwrap_or(t);
    let incomings = cx.fresh_merges.get(other)?;
    let v = root(*val);
    (v != root(*other) && incomings.iter().all(|t| root(*t) != v)).then_some(*val)
}

/// The if/else merges of fresh boxes, with the boxes they merge: a boxed (not flat) `Phi` every one of whose
/// incomings is a box this function built, directly or through another such `Phi`. A box counts as built here when
/// it is
/// - a `CloneBox` of a boxed union at a union type (`lin_tagged_clone`: a new shell, or the very same pointer only
///   for a cached static box nothing frees; a `CloneBox` at a non-union type retains and forwards the same pointer), or
/// - a `Coerce` of a payload that is not refcounted at all — a scalar, a literal, `Null` (`lin_box_int32`, the null
///   box / null pointer: a fresh box, or a cached immortal one `lin_tagged_free_box` ignores, and never the box of a
///   heap value). Only a real boxing counts (`fresh_scalar_box`): a scalar-class source boxed (`Box`, or
///   `FlatUnionUnbox` into a `Scalar | Null` held boxed) or a `FlatUnionBox` of a flat `Scalar | Null`, never a boxed source carried as is (a boxed union, a generic, a
///   `Named`, a stream; #708 review).
///
/// Such a merge is never the same live box as a temp that is neither it nor one of the boxes it merges, so a
/// `FreeBoxShellIfDistinct { val, other }` against it always frees `val`'s shell, and is a plain shell free of `val`
/// plus a read of `other`. Two shapes in the corpus: the generic `max` / `min` (`if x > acc then x else acc` over a
/// boxed accumulator, each arm a clone, guarded against the box of `acc`) and `minBy` / `maxBy` over a heap element
/// type (the `for` body's `Int32 | Null` result, a merge of a boxed key and the null box, guarded against the box of
/// the element). Computed once per function.
fn fresh_box_merges(func: &LinFunction, plans: &Plans) -> HashMap<Temp, Vec<Temp>> {
    /// A `Coerce` that puts a payload with no reference count into a box of its own: `lin_box_int32` & co. or the null
    /// box for a scalar-class source (into a boxed union, or into a `Scalar | Null` held boxed), the box of a FLAT
    /// `Scalar | Null` (a boxed one is carried as the same box).
    fn fresh_scalar_box(func: &LinFunction, src: Temp, from_ty: &Type, plan: Option<conv::ConvKind>) -> bool {
        match plan {
            Some(conv::ConvKind::Box | conv::ConvKind::FlatUnionUnbox) => matches!(lin_check::classify::classify(from_ty), lin_check::classify::TypeClass::Scalar),
            Some(conv::ConvKind::FlatUnionBox) => func.repr_of(src).is_flat_nullable(),
            _ => false,
        }
    }
    let built: HashSet<Temp> = func
        .blocks
        .iter()
        .flat_map(|b| b.instructions.iter())
        .filter_map(|i| match i {
            Instruction::CloneBox { dst, src, ty }
                if lin_check::classify::classify(ty).is_boxed_union() && is_union(func, *src) && matches!(func.repr_of(*src), crate::repr::Repr::Boxed(_)) =>
            {
                Some(*dst)
            }
            Instruction::Coerce { dst, src, from_ty, to_ty }
                if fresh_scalar_box(func, *src, from_ty, plans.kind(dst, from_ty, to_ty)) && is_union(func, *dst) && matches!(func.repr_of(*dst), crate::repr::Repr::Boxed(_)) =>
            {
                Some(*dst)
            }
            _ => None,
        })
        .collect();
    // A phi of such boxes, closed over phis of phis (the merge of an `if` nested in an `if`): to a fixed point,
    // because a phi's incoming phi may be defined in a later block.
    let mut merges: HashMap<Temp, Vec<Temp>> = HashMap::new();
    loop {
        let mut added = false;
        for i in func.blocks.iter().flat_map(|b| b.instructions.iter()) {
            let Instruction::Phi { dst, incomings, .. } = i else { continue };
            if incomings.is_empty() || merges.contains_key(dst) || !matches!(func.repr_of(*dst), crate::repr::Repr::Boxed(_)) {
                continue;
            }
            if incomings.iter().all(|(t, _)| built.contains(t) || merges.contains_key(t)) {
                // every temp `other` can be: each incoming AND, for an incoming that is itself a merge, its own
                // boxes (so a `val` that is the inner phi blocks the free as well)
                let leaves = incomings.iter().flat_map(|(t, _)| std::iter::once(*t).chain(merges.get(t).cloned().unwrap_or_default())).collect();
                merges.insert(*dst, leaves);
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    merges
}

/// Is `ty` a raw sum or nullable sum node type?
fn is_sum_class(ty: &Type) -> bool {
    matches!(lin_check::classify::classify(ty), lin_check::classify::TypeClass::Sum | lin_check::classify::TypeClass::NullableSum)
}

/// A read of a sum (or nullable sum) out of a TAGGED slot of a record (of the records of an array, or of a sum node's
/// variant): codegen projects it out of the slot's box (`tagged_slot_read_as` → `unbox_tagged_val_to_type`: a
/// keep-packed node is unwrapped and retained, a map is projected into a new node, a null stays null), so the result
/// is a FRESH +1 the reader owns and the container is only read. A sum held in a RAW slot (an ordinary sealed record
/// field, or a recursive child of a sum node) is a borrowed read.
pub(crate) fn sum_read_out_of_tagged_slot(result_ty: &Type, container_ty: &Type, field: &str) -> bool {
    if !is_sum_class(result_ty) {
        return false;
    }
    let tagged = |record: &Type| matches!(record, Type::Object { fields, .. } if fields.get(field).is_some_and(|t| t.is_sealed_tagged_field()));
    match container_ty {
        Type::Array(e) if !is_sum_class(container_ty) => tagged(e),
        Type::Union(members) if is_sum_class(container_ty) => members.iter().any(|m| {
            matches!(m, Type::Object { fields, .. } if fields.get(field).is_some_and(|t| crate::repr::nullable_sum(t).is_some() && !crate::repr::is_unrolled_sum_child(t)))
        }),
        t => !is_sum_class(t) && tagged(t),
    }
}

/// A raw nullable sealed record (`R | Null` as one nullable pointer). Only a read out of a container the pass manages is
/// modelled; a read out of one it does not (a sum node, say) is left to the lowerer, as before nullable records were
/// classes: pinning it here would add a retain and a release the lowerer's borrow never paid.
fn is_nullable_record(ty: &Type) -> bool {
    matches!(lin_check::classify::classify(ty), lin_check::classify::TypeClass::NullableRecord) || lin_check::classify::named_nullable_is_raw(ty)
}

/// The types whose reference counts this pass manages: plain heap pointers (strings, arrays, records, maps, closures),
/// raw nullable sealed records and raw sum / nullable sum nodes (null-guarded retain/release). Flat arrays stay with the
/// lowerer for now.
pub(crate) fn managed_ty(ty: &Type) -> bool {
    let c = lin_check::classify::classify(ty);
    c.is_plain_rc()
        || matches!(c, lin_check::classify::TypeClass::NullableRecord | lin_check::classify::TypeClass::NullableSum | lin_check::classify::TypeClass::Sum)
        // the raw `Named("T") | Null` (the alias resolves to a sealed record): the same nullable `*T` as `T | Null`
        || lin_check::classify::named_nullable_is_raw(ty)
}

fn ty_of(func: &LinFunction, t: Temp) -> Type {
    func.temp_types.get(&t).cloned().unwrap_or(Type::Null)
}

fn is_rc(func: &LinFunction, t: Temp) -> bool {
    !func.is_copy_temp(t) && func.temp_types.get(&t).map(managed_ty).unwrap_or(false)
}

/// A temp that is a boxed union (`TaggedVal*`) with a heap-capable payload: the same temps `rc_exact` gives a count.
/// The pass models its ownership as two tokens, the 16-byte SHELL and the PAYLOAD reference (see [`Class::ukind`]).
fn is_union(func: &LinFunction, t: Temp) -> bool {
    func.temp_types.get(&t).is_some_and(|ty| !crate::rc_exact::counted_rc_ty(ty)) && crate::rc_exact::is_tracked_temp(func, t)
}

/// A temp the pass can make a class of: a plain managed heap pointer or a boxed union.
fn is_class_temp(func: &LinFunction, t: Temp) -> bool {
    is_rc(func, t) || is_union(func, t)
}

/// A type whose values are copied out of a read (no pointer into the container). Only plain scalars:
/// even a `Scalar | Null` union read out of a map is a borrowed pointer into the map's storage that the
/// lowerer then `CloneBox`es, so it is not a copy.
fn is_value_ty(ty: &Type) -> bool {
    matches!(lin_check::classify::classify(ty), lin_check::classify::TypeClass::Scalar)
}

/// A `Coerce` whose result is the same managed pointer as its source. A boxed nullable record narrowed into its record is
/// not one, even though the type table calls it the identity: codegen projects a fresh +1 (`nullable_record_projection_is_fresh`).
pub(crate) fn is_alias_coerce(func: &LinFunction, src: Temp, from_ty: &Type, to_ty: &Type) -> bool {
    alias_coerce(conv::convert(from_ty, to_ty), func, src, from_ty, to_ty)
}

fn alias_coerce(plan: Option<conv::ConvPlan>, func: &LinFunction, src: Temp, from_ty: &Type, to_ty: &Type) -> bool {
    #[cfg(test)]
    ALIAS_COERCE_QUESTIONS.with(|c| c.set(c.get() + 1));
    conv::plan_aliases_source(plan)
        && managed_ty(from_ty)
        && managed_ty(to_ty)
        && !conv::nullable_record_projection_is_fresh(&func.repr_of(src), from_ty, to_ty)
}

#[cfg(test)]
thread_local! {
    pub(crate) static ALIAS_COERCE_QUESTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The conversion of each `Coerce` of a function, worked out once: the tables ask for it many times over, and for a
/// record it walks the whole type. Keyed by the destination, so a temp two `Coerce`s define is left out.
#[derive(Default, Clone)]
pub(crate) struct Plans(HashMap<Temp, Option<conv::ConvPlan>>);

impl Plans {
    fn of(func: &LinFunction) -> Self {
        let mut plans = HashMap::new();
        let mut shared = Vec::new();
        for i in func.blocks.iter().flat_map(|b| b.instructions.iter()) {
            if let Instruction::Coerce { dst, from_ty, to_ty, .. } = i {
                if plans.insert(*dst, conv::convert(from_ty, to_ty)).is_some() {
                    shared.push(*dst);
                }
            }
        }
        for dst in shared {
            plans.remove(&dst);
        }
        Plans(plans)
    }

    /// `conv::convert` of the `Coerce` that defines `dst`.
    fn convert(&self, dst: &Temp, from_ty: &Type, to_ty: &Type) -> Option<conv::ConvPlan> {
        self.0.get(dst).copied().unwrap_or_else(|| conv::convert(from_ty, to_ty))
    }

    fn kind(&self, dst: &Temp, from_ty: &Type, to_ty: &Type) -> Option<conv::ConvKind> {
        self.convert(dst, from_ty, to_ty).map(|p| p.kind)
    }

    fn is_alias_coerce(&self, func: &LinFunction, dst: &Temp, src: Temp, from_ty: &Type, to_ty: &Type) -> bool {
        alias_coerce(self.convert(dst, from_ty, to_ty), func, src, from_ty, to_ty)
    }
}

/// Module-wide facts the tables need besides the instruction itself.
#[derive(Default)]
pub(crate) struct Env {
    /// `box_shell`'s fact per function: a `Return` operand may be an alias of a union parameter.
    pub ret_alias: HashMap<FuncId, bool>,
    /// The same by symbol name, this module's functions and its imports'.
    pub named_alias: HashMap<String, bool>,
    /// Some function of the program may return such an alias (an indirect call can reach any of them).
    pub any_alias: bool,
}

/// Runtime symbols audited against their definitions to return a fresh, independently owned box when they return a
/// union at all, never one of their arguments' boxes or a pointer into an argument: each was read in `lin-runtime`.
/// (A symbol whose every argument is a scalar or a string needs no entry: see `args_are_leaves`.)
const RUNTIME_FRESH_UNION_RESULT: &[&str] = &[];

/// Per-function facts the tables need besides the instruction itself.
pub(crate) struct Cx<'a> {
    arity: &'a Env,
    plans: Plans,
    /// Boxes of a managed, alias-boxed payload (a string / array / map: `lin_box_str` etc. take NO
    /// reference) whose every use is a borrow: `box temp -> the payload temp`. The shell is freed by
    /// the lowerer's `FreeBoxShell*`; the payload's count is the pass's, and it must stay alive until the
    /// box's last use, so every use of the box is also a borrow of the payload.
    box_parent: HashMap<Temp, Temp>,
    /// Boxes whose 16-byte shell is freed on its own (`FreeBoxShell*`): in the lowerer's scheme an unbox alias of such a
    /// box inherits the payload's reference. The pass models that alias as a view of the box when the box is a class of
    /// its own (see `conv_def`), and leaves it to the lowerer otherwise.
    shelled: HashSet<Temp>,
    /// Alias roots (`Copy` / `Bind` / identity `Coerce`, unmanaged types included) of every temp.
    alias_root: HashMap<Temp, Temp>,
    /// Boxes proven to OWN their payload (see [`owner_boxes`]): a positive property, not "no shell free seen".
    owner_boxes: HashSet<Temp>,
    /// Boxed unions that are class members of their own (`Def::AliasBox`): a `Box` of a string / array / map
    /// whose every use is in the union use table. `box temp -> the payload temp`; every use of the box is also
    /// a borrow of the payload, which therefore outlives it.
    ubox_payload: HashMap<Temp, Temp>,
    /// `CloneBox` results that are only read at an instant (every use is a borrow): `clone temp -> the container
    /// its source was read out of`. Such a clone is a VIEW of the container: kept as a real clone only if it is live
    /// across something that may mutate or free the container (it then owns its own box), else turned into a plain
    /// alias of the read, which is what `rc_elide`'s clone elision would do for the lowerer's single release.
    clone_views: HashMap<Temp, Temp>,
    /// Borrowed union reads (`box_parent` members) the function only ever reads at an instant (no retain, release,
    /// clone-free store or copy into a container of the read itself): the pass takes them as `Def::Stable`, a value that
    /// holds nothing, kept valid by the container's liveness (every use of the read is also a borrow of the container).
    quiet_reads: HashSet<Temp>,
    /// [`fresh_box_merges`] of the function.
    fresh_merges: HashMap<Temp, Vec<Temp>>,
    /// Temps defined once, by a `null` literal: the null pointer, whatever their static type. Any crossing of one into
    /// a boxed form is the null box (`lin_box_null` is the null pointer), which a release ignores.
    null_consts: HashSet<Temp>,
}

impl Cx<'_> {
    /// A box of a string / array / map that owns its payload: `lin_box_str` and friends take no reference, so
    /// the pass supplies the payload's reference at the box (a consume of the payload) and the lowerer's full
    /// release (or a move to a return / container) of the box balances it. Decided by [`owner_boxes`].
    fn owning_box(&self, dst: &Temp, from_ty: &Type, to_ty: &Type) -> bool {
        alias_boxed(from_ty) && matches!(self.plans.kind(dst, from_ty, to_ty), Some(conv::ConvKind::Box)) && self.owner_boxes.contains(dst)
    }

    /// Is the shell of `t`, or of any alias of it, freed on its own?
    fn is_shelled(&self, t: Temp) -> bool {
        let r = self.alias_root.get(&t).copied().unwrap_or(t);
        self.shelled.iter().any(|s| self.alias_root.get(s).copied().unwrap_or(*s) == r)
    }
}

/// The temps that are the null pointer whatever their static type: a `null` literal, and a merge of nothing else.
/// `defs` counts each temp's definitions.
fn null_temps(func: &LinFunction, defs: &HashMap<Temp, usize>) -> HashSet<Temp> {
    let instrs = || func.blocks.iter().flat_map(|b| b.instructions.iter());
    let mut nulls: HashSet<Temp> = instrs()
        .filter_map(|i| match i {
            Instruction::Const { dst, val: crate::ir::Const::Null } if defs.get(dst) == Some(&1) => Some(*dst),
            _ => None,
        })
        .collect();
    loop {
        let before = nulls.len();
        for i in instrs() {
            if let Instruction::Phi { dst, incomings, .. } = i {
                if !incomings.is_empty() && defs.get(dst) == Some(&1) && incomings.iter().all(|(t, _)| nulls.contains(t)) {
                    nulls.insert(*dst);
                }
            }
        }
        if nulls.len() == before {
            return nulls;
        }
    }
}

/// What a representation-changing `Coerce`/`Unbox` of a managed value gives, from the conversion table
/// (`conv::convert`), when the pass can model it; `None` leaves the class to the lowerer.
///
/// * `Unbox` with a `Fresh` result projects into a new value: an owned +1, the box is only read.
/// * `Unbox` with a `Borrowed` result aliases the payload of the box: the pass pins it with its own
///   reference at the read, which stays valid however the lowerer then frees the box. When the box's shell is
///   freed on its own (`Cx::shelled`) the lowerer hands the payload's reference to the alias instead; the pass
///   then models the alias as a VIEW of the box, which needs the box to be a class of its own (`src_is_class`):
///   a view of an unmanaged temp would fall back to a pin and leak that reference, so such a conversion is left
///   to the lowerer.
/// * The projections (`AnonObjectProject`, `SealedRecordReproject`, `FlatArrayRestride`,
///   `NestedArrayReproject`) build a fresh value from a borrowed source.
/// * `SealedArrayBox` builds a new array (`Fresh`: a retained keep-packed buffer, a rebuild or a tagged copy) except
///   for a packed sealed array handed to an `AnyVal[]`, which is the SAME array (`conv::aliases_source`, an alias like
///   an identity coerce, so it never reaches this table).
fn conv_def(cx: &Cx, dst: &Temp, src: Temp, src_repr: &crate::repr::Repr, src_is_class: bool, src_is_union: bool, from: &Type, to: &Type) -> Option<Def> {
    use conv::{ConvKind::*, Ownership::*};
    // `Null` into a managed slot (a nullable record / sum) is the null pointer: nothing to count.
    if matches!(from, Type::Null) && managed_ty(to) {
        return Some(Def::Immortal);
    }
    // a `Named("T")` into its sealed record `T`: codegen projects (or retains) a fresh +1, the source only read
    if conv::named_record_projection_is_fresh(from, to) {
        return Some(Def::Owned);
    }
    // ... and so does a BOXED `T | Null` narrowed into `T` (#578)
    if conv::nullable_record_projection_is_fresh(src_repr, from, to) {
        return Some(Def::Owned);
    }
    let p = cx.plans.convert(dst, from, to)?;
    if matches!(p.kind, MapCopy | FunctionCopy) {
        return Some(Def::Owned);
    }
    if !managed_ty(to) {
        return None;
    }
    // The table says `Borrowed` for any `M | X -> M`, but codegen hands back a +1 map for every source: a
    // `TAG_MAP` box is unboxed and retained, any other (a packed record held in an `AnyVal`) is materialised
    // by `lin_to_map`. Follow codegen.
    let result = if matches!(to, Type::Map { .. }) && p.kind == Unbox && p.result == Borrowed {
        Fresh
    } else {
        p.result
    };
    match (p.kind, result) {
        (Unbox, Fresh) => Some(Def::Owned),
        (Unbox, Borrowed) if !cx.is_shelled(src) => Some(Def::RetainAtDef),
        // The lowerer frees this box's SHELL alone, which hands the payload's reference to the alias. If the box's class
        // is taken the pass replaces that free with the box's own end, so the alias is just a view of the box (the box
        // stays alive to the view's last use, a consumed view retains first); if it is not, the view is not taken either
        // (`view-linked`) and the lowerer's hand-off stands.
        (Unbox, Borrowed) if src_is_class => Some(Def::View(src)),
        (Unbox, Borrowed) => None,
        (AnonObjectProject | SealedRecordReproject | FlatArrayRestride | NestedArrayReproject, Fresh) if managed_ty(from) => Some(Def::Owned),
        // A packed record of a DIFFERENT layout into a `T | Null` slot is re-projected into a fresh struct
        // (the sealed-source half of `NullableRecordProject`; a boxed source is the arm below).
        (NullableRecordProject, Fresh) if crate::lower::is_sealed_scalar_repr(from) => Some(Def::Owned),
        // A nullable record of one layout into a nullable record of another is re-projected into a fresh
        // struct (or stays null), never the source pointer (#490).
        (NullableRecordReproject, Fresh) => Some(Def::Owned),
        // a packed sealed array to/from its boxed-element form builds a new array (a retain of the keep-packed buffer, a rebuild or a tagged copy)
        (SealedArrayBox, Fresh) if managed_ty(from) => Some(Def::Owned),
        // a packed record / sum projected into a new layout (a sealed record materialised to a map or projected out of one, a
        // record or boxed value projected into a raw nullable record, a value re-projected into a `*SumNode` layout): codegen
        // builds a new +1 value (retaining whatever it copies, `sumnode_project_from_boxed` retains a kept-packed node it
        // unwraps) and only reads its source. Gated on the source's repr the way codegen picks its executor: a same-layout
        // packed struct into a nullable record, or a sum carried as is, is the SAME pointer (`conv::repr_projection_is_fresh`)
        // (`NamedNullableBox` out of a box: a boxed value projected into the raw `Named("T") | Null` record pointer, the
        // projection is a fresh +1 like the others)
        (SealedRecordBox | NullableRecordProject | NamedNullableBox | SumReproject, Fresh) if (managed_ty(from) || src_is_union) && conv::repr_projection_is_fresh(src_repr, from, to) => Some(Def::Owned),
        // a nullable sum projected out of an unsealed object / a boxed value / a node of another layout (`conv_nullable_sum_target`)
        (NullableSumConv, Fresh) if (managed_ty(from) || src_is_union) && conv::repr_projection_is_fresh(src_repr, from, to) => Some(Def::Owned),
        _ => None,
    }
}

/// Intrinsics whose `Own` result is a reference of the FUNCTION's own even though an argument of theirs is a
/// boxed union: the result is a fresh allocation, or the box of an argument the intrinsic CONSUMES (an `Own`
/// parameter, whose token moved into the call), never the box of one it only borrows. Each was read in
/// `lin-runtime/src/stream.rs`:
///
/// * the adapters `StreamSliding`, `StreamPairwise`, `StreamIntersperse`, `StreamZipWith` and `StreamDedup`
///   return `StreamBox::new_boxed` on every path, having taken their own reference to what they keep
///   (`own_upstream` retains the upstream box, `lin_tagged_clone` the boxed separator / array, `retain_closure`
///   the closure);
/// * the terminals `StreamFind`, `StreamSome`, `StreamEvery` and `StreamWhile` return `make_error_tagged`, a
///   cached `lin_box_bool` static (immortal: release is a no-op), null, or -- for `find` -- the item
///   `pull_tagged` handed over as an owned +1. None of those is an argument's box;
/// * `StreamReduce` returns `make_error_tagged`, the value its reducer closure returned (adopted as an owned
///   +1), or, for an empty stream, the `init` accumulator it was given. `init` is its one `Own` parameter
///   (`intrinsic_conventions`), so that reference is the caller's token moved in and handed straight back:
///   exactly one reference either way.
///
/// This is deliberately NOT `box_shell::allocates_fresh_result`, whose question is pointer identity (it decides
/// the caller's `*IfDistinct` shell-free guards, where being conservative only costs a pointer comparison).
/// `StreamReduce` can hand an argument's pointer back, so it must stay out of that list while still being an
/// owned reference here.
fn result_is_own_reference(i: &Intrinsic) -> bool {
    use Intrinsic::*;
    matches!(i, StreamSliding | StreamPairwise | StreamIntersperse | StreamZipWith | StreamDedup | StreamFind | StreamSome | StreamEvery | StreamWhile | StreamReduce)
}

fn freeze_def(func: &LinFunction, args: &[Temp]) -> Def {
    let Some(&a) = args.first() else { return Def::Unknown("freeze") };
    match crate::box_shell::freeze_result(&ty_of(func, a), &func.repr_of(a)) {
        crate::box_shell::FreezeResult::Immortal => Def::Immortal,
        crate::box_shell::FreezeResult::FreshBox | crate::box_shell::FreezeResult::Retained => Def::Owned,
    }
}

/// A `CloneBox` that codegen executes as a retain of the SAME pointer: a packed source (a `*SumNode`, a nullable sum node,
/// a nullable or plain sealed record, `Repr::Packed`) or a concrete heap value, into a managed non-union temp. To the pass it is
/// an alias of its source (a `Copy` plus the lowerer's +1, which the pass derives itself).
fn is_retain_clone(func: &LinFunction, dst: Temp, src: Temp) -> bool {
    is_rc(func, dst) && is_rc(func, src) && !is_union(func, dst) && !is_union(func, src) && (func.repr_of(src).is_packed_pointer() || crate::ir::is_concrete_rc_ty(&ty_of(func, src)))
}

/// A `Box` of a packed sealed record into a union: `lin_box_record`, which retains the record (the box owns its own reference).
fn sealed_record_box(plan: Option<conv::ConvPlan>, from: &Type) -> bool {
    matches!(from, Type::Object { .. }) && crate::lower::is_sealed_scalar_repr(from) && matches!(plan, Some(conv::ConvPlan { kind: conv::ConvKind::Box, .. }))
}

/// A `*SumNode` re-projected into a boxed union / `AnyVal` / generic: codegen (`conv_sumnode_source`) materialises the node
/// into a new map and boxes it (`box_map_of`), a fresh +1 box; the node is only read.
fn sum_materialised_box(plan: Option<conv::ConvPlan>, func: &LinFunction, src: Temp, to: &Type) -> bool {
    matches!(plan, Some(conv::ConvPlan { kind: conv::ConvKind::SumReproject, result: conv::Ownership::Fresh }))
        && func.repr_of(src).sumnode_sum_ty().is_some()
        && (lin_check::classify::classify(to).is_boxed_union())
}

/// Payload types whose boxing by codegen wraps the raw pointer in a fresh 16-byte shell WITHOUT taking a reference
/// (`box_arg_for_closure_abi`'s borrowing boxes): a string, array, map, closure, or an unsealed record. A sealed
/// record is boxed by `lin_box_record` (retains) or materialised (fresh), so it is an OWNER.
fn borrowing_box(ty: &Type) -> bool {
    alias_boxed(ty) || matches!(ty, Type::Function { .. }) || (matches!(ty, Type::Object { .. }) && !crate::lower::is_sealed_scalar_repr(ty))
}

/// Payload types a `Box` conversion takes no reference to (`lin_box_str` / `lin_box_array` / `lin_box_map`).
fn alias_boxed(ty: &Type) -> bool {
    matches!(ty, Type::Str | Type::StrLit(_) | Type::Array(_) | Type::FixedArray(_) | Type::Iterator(_) | Type::Map { .. })
}

/// The boxes (`Coerce` + `ConvKind::Box` of a string / array / map) that OWN their payload. Positive check
/// over the box's flow group: the box, every alias of it (`Copy` / `Bind` / identity `Coerce`) and every phi
/// it feeds or is fed by. The group owns when something in it reaches a full `Release`, a `Return` or a
/// container / cell / global / closure store, and nothing in it is ever the subject of a shell free or of a
/// guarded release (as the freed value or as the `other` operand), and no member is passed to a call whose
/// result is shell-freed (the callee may hand the box straight back, and the free would take our box with
/// it). A read-only box with no ending, a transient borrow (`box_parent`), and anything unclear stay with the
/// lowerer.
fn owner_boxes(func: &LinFunction, box_parent: &HashMap<Temp, Temp>, plans: &Plans) -> HashSet<Temp> {
    let mut boxes: Vec<Temp> = Vec::new();
    let mut uf = Uf { parent: HashMap::new() };
    for i in func.blocks.iter().flat_map(|b| b.instructions.iter()) {
        match i {
            Instruction::Coerce { dst, from_ty, to_ty, .. } if alias_boxed(from_ty) && matches!(plans.kind(dst, from_ty, to_ty), Some(conv::ConvKind::Box)) => {
                boxes.push(*dst);
            }
            _ => {}
        }
        match i {
            Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => uf.union(*dst, *src),
            Instruction::Coerce { dst, src, from_ty, to_ty } if conv::plan_aliases_source(plans.convert(dst, from_ty, to_ty)) => uf.union(*dst, *src),
            Instruction::Phi { dst, incomings, .. } => {
                for (t, _) in incomings {
                    uf.union(*dst, *t);
                }
            }
            _ => {}
        }
    }
    if boxes.is_empty() {
        return HashSet::new();
    }
    let mut g = |t: Temp| uf.find(t);
    let mut tainted: HashSet<Temp> = HashSet::new();
    let mut ended: HashSet<Temp> = HashSet::new();
    // pass 1: shell frees and guarded releases taint, endings mark
    for b in &func.blocks {
        for i in &b.instructions {
            match i {
                Instruction::FreeBoxShell { val } => {
                    tainted.insert(g(*val));
                }
                Instruction::FreeBoxShellIfDistinct { val, other } | Instruction::ReleaseIfDistinct { val, other } | Instruction::ReleaseRawIfDistinct { val, other, .. } => {
                    tainted.insert(g(*val));
                    tainted.insert(g(*other));
                }
                Instruction::Release { val, .. } => {
                    ended.insert(g(*val));
                }
                Instruction::IndexSet { value, .. } | Instruction::FieldSet { value, .. } | Instruction::CellSet { value, .. } | Instruction::GlobalValSet { value, .. } => {
                    ended.insert(g(*value));
                }
                Instruction::MakeArray { elements, spreads, .. } => {
                    for e in elements.iter().chain(spreads.iter().map(|(_, t)| t)) {
                        ended.insert(g(*e));
                    }
                }
                Instruction::MakeObject { fields, spreads, computed_fields, .. } => {
                    for (_, v) in fields {
                        ended.insert(g(*v));
                    }
                    for v in spreads {
                        ended.insert(g(*v));
                    }
                    for (_, v) in computed_fields {
                        ended.insert(g(*v));
                    }
                }
                Instruction::MakeClosure { captures, .. } => {
                    for c in captures {
                        ended.insert(g(*c));
                    }
                }
                _ => {}
            }
        }
        match &b.terminator {
            Terminator::Return(Some(t)) => {
                ended.insert(g(*t));
            }
            // handed to the next iteration's parameter slot: not an ending the pass models for a box
            Terminator::TailCall { args, .. } => {
                for a in args {
                    tainted.insert(g(*a));
                }
            }
            _ => {}
        }
    }
    // pass 2: a member passed to a call whose result group is tainted; the taint walks back through call chains
    // (`f(b) -> a`, `g(a)` shelled), so iterate to a fixpoint
    loop {
        let before = tainted.len();
        for i in func.blocks.iter().flat_map(|b| b.instructions.iter()) {
            if let Instruction::Call { dst, args, .. } = i {
                if tainted.contains(&g(*dst)) {
                    for a in args {
                        tainted.insert(g(*a));
                    }
                }
            }
        }
        if tainted.len() == before {
            break;
        }
    }
    boxes.into_iter().filter(|b| !box_parent.contains_key(b) && ended.contains(&g(*b)) && !tainted.contains(&g(*b))).collect()
}

/// What the questions about a container need from its function, each gathered in one walk when first
/// asked for, so that asking about many instructions does not walk the function for each. It borrows the
/// function: changing the function means building another.
pub(crate) struct Facts<'f> {
    pub func: &'f LinFunction,
    roots: OnceCell<HashMap<Temp, Temp>>,
    local: OnceCell<HashSet<Temp>>,
    defs: OnceCell<HashMap<Temp, Vec<&'f Instruction>>>,
    pinned: RefCell<HashMap<Temp, bool>>,
}

impl<'f> Facts<'f> {
    pub(crate) fn new(func: &'f LinFunction) -> Self {
        Facts { func, roots: OnceCell::new(), local: OnceCell::new(), defs: OnceCell::new(), pinned: RefCell::default() }
    }

    fn instructions(&self) -> impl Iterator<Item = &'f Instruction> {
        self.func.blocks.iter().flat_map(|b| b.instructions.iter())
    }

    /// One temp standing for every name of `t`'s pointer: its `Copy` / `Bind` / identity-`Coerce` alias group.
    fn root(&self, t: Temp) -> Temp {
        let roots = self.roots.get_or_init(|| {
            fn find(parent: &mut HashMap<Temp, Temp>, t: Temp) -> Temp {
                let mut root = t;
                while let Some(&p) = parent.get(&root) {
                    root = p;
                }
                if root != t {
                    parent.insert(t, root);
                }
                root
            }
            let mut parent: HashMap<Temp, Temp> = HashMap::new();
            for i in self.instructions() {
                let (d, s) = match i {
                    Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => (*dst, *src),
                    Instruction::Coerce { dst, src, from_ty, to_ty } if is_alias_coerce(self.func, *src, from_ty, to_ty) => (*dst, *src),
                    _ => continue,
                };
                let (d, s) = (find(&mut parent, d), find(&mut parent, s));
                if d != s {
                    parent.insert(d, s);
                }
            }
            let names: Vec<Temp> = parent.keys().copied().collect();
            names.into_iter().map(|t| (t, find(&mut parent, t))).collect()
        });
        roots.get(&t).copied().unwrap_or(t)
    }

    fn same_pointer(&self, a: Temp, b: Temp) -> bool {
        a == b || self.root(a) == self.root(b)
    }

    /// A container this function allocated (an object or array literal) that never leaves it: no call, closure, store,
    /// cell, global, phi or return ever sees it, so only this function's own writes through it can change it.
    pub(crate) fn is_local(&self, container: Temp) -> bool {
        let local = self.local.get_or_init(|| {
            let mut local: HashSet<Temp> = self
                .instructions()
                .filter_map(|i| match i {
                    Instruction::MakeObject { dst, stack: false, .. } | Instruction::MakeArray { dst, .. } => Some(self.root(*dst)),
                    _ => None,
                })
                .collect();
            for b in &self.func.blocks {
                for i in &b.instructions {
                    for used in crate::liveness::instr_use_def(i).0 {
                        let group = self.root(used);
                        if local.contains(&group) && !self.keeps_local(i, group) {
                            local.remove(&group);
                        }
                    }
                }
                for used in crate::liveness::terminator_uses(&b.terminator) {
                    local.remove(&self.root(used));
                }
            }
            local
        });
        local.contains(&self.root(container))
    }

    /// Whether `i`, which uses a member of the alias group `group`, lets no member of it leave the function.
    fn keeps_local(&self, i: &Instruction, group: Temp) -> bool {
        let member = |t: &Temp| self.root(*t) == group;
        match i {
            Instruction::Copy { .. } | Instruction::Bind { .. } | Instruction::Coerce { .. } => {
                // only an alias of the same pointer (already in the group), never a conversion that may hand it on
                crate::liveness::instr_use_def(i).1.iter().all(member)
            }
            Instruction::Index { object, key, .. } => member(object) && !member(key),
            Instruction::FieldGet { object, .. } => member(object),
            Instruction::SealedArrayFieldGet { array, .. } | Instruction::BoxedArrayFieldGet { array, .. } => member(array),
            Instruction::IndexSet { object, key, value, .. } => member(object) && !member(key) && !member(value),
            Instruction::FieldSet { object, value, .. } => member(object) && !member(value),
            Instruction::Retain { .. } | Instruction::Release { .. } => true,
            _ => false,
        }
    }

    /// The instructions that define `t`.
    pub(crate) fn defs(&self, t: Temp) -> &[&'f Instruction] {
        let defs = self.defs.get_or_init(|| {
            let mut defs: HashMap<Temp, Vec<&'f Instruction>> = HashMap::new();
            for i in self.instructions() {
                for d in crate::liveness::instr_use_def(i).1 {
                    let of = defs.entry(d).or_default();
                    if !of.last().is_some_and(|last| std::ptr::eq(*last, i)) {
                        of.push(i);
                    }
                }
            }
            defs
        });
        defs.get(&t).map_or(&[], Vec::as_slice)
    }
}

/// A slot of this type holds only scalars and `Null`: storing into it overwrites the slot and releases nothing a
/// container could be, so the store cannot change a container a borrowed read points into.
/// (`rc_exact` shares this predicate: were it wrong, the verifier would stop reporting the clobber too, so ASan is the
/// backstop for it.)
pub(crate) fn scalar_only_slot(ty: &Type) -> bool {
    match ty {
        Type::Union(ms) => ms.iter().all(scalar_only_slot),
        t => t.is_numeric() || matches!(t, Type::Bool | Type::Null),
    }
}

/// Whether dropping a reference to a value of this type can free only strings: never a list, record or other container a
/// borrowed read points into. (`rc_exact` shares this predicate, as it does [`scalar_only_slot`].)
pub(crate) fn frees_no_container(ty: &Type) -> bool {
    match ty {
        Type::Union(ms) => ms.iter().all(frees_no_container),
        Type::Str | Type::StrLit(_) => true,
        t => scalar_only_slot(t),
    }
}

/// Whether `instr` writes a record field declared as a number or a Boolean. Such a field is held by value, so the write
/// releases no reference and changes no box a borrowed read points at, through whichever name of the record it is made.
/// (A union field is excluded even when its members are scalars: a read of it can borrow its box.)
pub(crate) fn writes_scalar_field(instr: &Instruction) -> bool {
    let Instruction::FieldSet { field, obj_ty: Type::Object { fields, .. }, .. } = instr else { return false };
    fields.get(field).is_some_and(|t| t.is_numeric() || matches!(t, Type::Bool))
}

/// Whether a read made through `container` may point into a record that is an element of it: a field read out of a
/// list of records is one instruction (`SealedArrayFieldGet`), so its container is the list, not the record.
pub(crate) fn holds_record_elements(container: &Type) -> bool {
    let record = |t: &Type| matches!(t, Type::Object { .. } | Type::Named(_));
    match container {
        Type::Array(e) => record(e) || matches!(&**e, Type::Union(vs) if vs.iter().any(record)),
        _ => false,
    }
}

/// Whether a write of a field of a `written` value may store into an element of `container`.
pub(crate) fn writes_element(container: &Type, written: &Type) -> bool {
    holds_record_elements(container)
        && matches!(container, Type::Array(e) if **e == *written || !matches!(&**e, Type::Object { .. }) || matches!(written, Type::TypeVar(_) | Type::Named(_) | Type::Union(_)))
}

/// May `instr` change the container `container` a borrowed read points into (store over the slot the read points at,
/// or run code that does)? A direct write through a value that may be the container (the same pointer, the same static
/// type, or a type too loose to tell); a store into a cell or a module slot, or a call that may write the heap, unless
/// the container is local to the function and not handed to the call. Calls proven to leave the heap alone
/// (`Writes::call_leaves_heap`) and read-only intrinsics change nothing. A container that is immutable and pinned
/// ([`immutable_pinned`]) is never asked about: nothing changes it.
pub(crate) fn may_change_container(facts: &Facts, writes: &crate::rc_elide::Writes, container: Temp, instr: &Instruction) -> bool {
    use Instruction::*;
    let func = facts.func;
    let loose = |t: &Type| matches!(t, Type::TypeVar(_) | Type::Named(_) | Type::Union(_));
    // (a list that never leaves the function can still hold records that do)
    let local = || facts.is_local(container) && !holds_record_elements(&ty_of(func, container));
    match instr {
        _ if writes_scalar_field(instr) => false,
        IndexSet { object, obj_ty, .. } | FieldSet { object, obj_ty, .. } => {
            let cty = ty_of(func, container);
            facts.same_pointer(container, *object)
                || writes_element(&cty, obj_ty)
                || (!local() && (*obj_ty == cty || loose(obj_ty) || loose(&cty)))
        }
        CellSet { ty, .. } | GlobalValSet { ty, .. } => !scalar_only_slot(ty) && !local(),
        Call { args, .. } => {
            if writes.call_leaves_heap(&func.temp_types, instr) {
                return false;
            }
            !local() || args.iter().any(|a| facts.same_pointer(container, *a))
        }
        // an intrinsic writes (`Inout`) or takes over (`Own`) only what it is handed, and changes anything else only by
        // running code it is handed as a callable (`intrinsic_arg_runs_code`); an unaudited one may do anything
        CallIntrinsic { intrinsic, args, .. } => {
            let Some(cv) = intrinsic_conventions(intrinsic) else { return true };
            let handed = args.iter().enumerate().any(|(k, a)| facts.same_pointer(container, *a) && cv.params.get(k).copied().or(cv.vararg).unwrap_or(Convention::Own) != Convention::Borrow);
            let runs_code = args.iter().any(|a| func.temp_types.get(a).is_none_or(intrinsic_arg_runs_code));
            handed || (runs_code && (!local() || args.iter().any(|a| facts.same_pointer(container, *a))))
        }
        _ => false,
    }
}

/// The values of a chain of field reads that nothing keeps: `(phi, field read)` where the phi joins
/// that read with `null` (`a["b"]` of a nullable `a`), and the phi itself is only read. What runs
/// between the join and a read may not release a reference or write anything but scalars: tests,
/// arithmetic, other field reads, box clones and calls that leave the heap alone.
fn borrowed_chain_links(func: &LinFunction, writes: &crate::rc_elide::Writes, plans: &Plans) -> Vec<(Temp, Temp)> {
    let mut out = Vec::new();
    for block in &func.blocks {
        for i in &block.instructions {
            let Instruction::Phi { dst, incomings, .. } = i else { continue };
            // the field read, or it under another type, is the last thing its block does before joining
            let mut boxed = false;
            let reads = incomings.iter().filter_map(|(t, from)| {
                let mut wanted = *t;
                for i in func.block(*from)?.instructions.iter().rev() {
                    match i {
                        Instruction::Const { .. } | Instruction::DebugDeclare { .. } => {}
                        Instruction::CloneBox { dst, src, .. } if *dst == wanted => wanted = *src,
                        Instruction::Coerce { dst, src, from_ty, to_ty } if *dst == wanted && plans.is_alias_coerce(func, dst, *src, from_ty, to_ty) => wanted = *src,
                        // (boxing a string, list or map takes no reference to it)
                        Instruction::Coerce { dst, src, from_ty, to_ty } if *dst == wanted && borrowing_box(from_ty) && matches!(plans.kind(dst, from_ty, to_ty), Some(conv::ConvKind::Box)) => {
                            boxed = true;
                            wanted = *src;
                        }
                        Instruction::FieldGet { dst, object, .. } => return (*dst == wanted && on_every_path(func, plans, *object, block.id)).then_some(*t),
                        _ => return None,
                    }
                }
                None
            });
            // (every arm is walked: a box on any of them makes the joined value one)
            let Some(read) = reads.fold(None, |first, t| first.or(Some(t))) else { continue };
            if only_passed_through(func, writes, plans, block, *dst, boxed) {
                out.push((*dst, read));
            }
        }
    }
    out
}

/// Whether the value `t` renames is defined on every path to `join`: a view of its field there
/// keeps it live into `join`, so a record converted inside one arm cannot be its owner.
fn on_every_path(func: &LinFunction, plans: &Plans, t: Temp, join: BlockId) -> bool {
    let def = func.blocks.iter().find_map(|b| b.instructions.iter().find(|i| crate::liveness::instr_use_def(i).1.contains(&t)).map(|i| (b.id, i)));
    let Some((at, i)) = def else { return true };
    match i {
        Instruction::Copy { src, .. } | Instruction::Bind { src, .. } => return on_every_path(func, plans, *src, join),
        Instruction::Coerce { dst, src, from_ty, to_ty }
            if plans.is_alias_coerce(func, dst, *src, from_ty, to_ty) || (matches!(plans.kind(dst, from_ty, to_ty), Some(conv::ConvKind::Unbox)) && borrowing_box(to_ty)) =>
        {
            return on_every_path(func, plans, *src, join)
        }
        _ => {}
    }
    let (mut seen, mut work) = (HashSet::new(), vec![func.blocks[0].id]);
    while let Some(id) = work.pop() {
        if id == at || !seen.insert(id) {
            continue;
        }
        if id == join {
            return false;
        }
        work.extend(func.block(id).into_iter().flat_map(|b| successors(&b.terminator)));
    }
    true
}

fn boxed_null(func: &LinFunction, t: Temp) -> bool {
    func.blocks.iter().flat_map(|b| b.instructions.iter()).any(|i| matches!(i, Instruction::Coerce { dst, from_ty: Type::Null, .. } if *dst == t))
}

fn chain_incomings(func: &LinFunction, phi: Temp) -> Option<Vec<Temp>> {
    let found = func.blocks.iter().flat_map(|b| b.instructions.iter()).find_map(|i| match i {
        Instruction::Phi { dst, incomings, .. } if *dst == phi => Some(incomings),
        _ => None,
    })?;
    Some(found.iter().map(|(t, _)| *t).collect())
}

/// Whether every use of `value`, defined by a phi of `block`, keeps nothing of it (a test, a
/// comparison, a copy of its scalar, a measurement, a field read) and every path from the phi to that
/// use runs only instructions that release nothing and write nothing but scalars.
///
/// `boxed`: on some arm the value is a box made for the join. Codegen keeps it on the stack while it is only
/// tested and compared; interpolating or unboxing it puts it on the heap, where it is freed before
/// the join, so those uses are not allowed.
fn only_passed_through(func: &LinFunction, writes: &crate::rc_elide::Writes, plans: &Plans, block: &BasicBlock, value: Temp, boxed: bool) -> bool {
    let instructions = || func.blocks.iter().flat_map(|b| b.instructions.iter());
    // the same pointer under another type: nothing is allocated, retained or released to get it
    let renames = |dst: &Temp, src: Temp, from_ty: &Type, to_ty: &Type| {
        plans.is_alias_coerce(func, dst, src, from_ty, to_ty) || (matches!(plans.kind(dst, from_ty, to_ty), Some(conv::ConvKind::Unbox)) && borrowing_box(to_ty))
    };
    // (`??`: the value unboxed on its way into a join, which takes a reference of its own)
    let joins_own = |dst: &Temp, from_ty: &Type, to_ty: &Type| {
        !boxed
            && matches!(plans.kind(dst, from_ty, to_ty), Some(conv::ConvKind::Unbox))
            && borrowing_box(to_ty)
            && instructions().all(|i| matches!(i, Instruction::Phi { .. }) || !crate::liveness::instr_use_def(i).0.contains(dst))
            && instructions().any(|i| matches!(i, Instruction::Phi { incomings, .. } if incomings.iter().any(|(t, _)| t == dst)))
            && func.blocks.iter().all(|b| !crate::liveness::terminator_uses(&b.terminator).contains(dst))
    };
    // the value and the other names it is read under
    let mut names = vec![value];
    loop {
        let known = names.len();
        for i in instructions() {
            let (dst, src) = match i {
                Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => (dst, src),
                Instruction::Coerce { dst, src, from_ty, to_ty } if renames(dst, *src, from_ty, to_ty) && !joins_own(dst, from_ty, to_ty) => (dst, src),
                _ => continue,
            };
            if names.contains(src) && !names.contains(dst) {
                // (a `var` assigned again is more than a name)
                if instructions().filter(|i| crate::liveness::instr_use_def(i).1.contains(dst)).count() != 1 {
                    return false;
                }
                names.push(*dst);
            }
        }
        if names.len() == known {
            break;
        }
    }
    let used_by = |i: &Instruction| {
        crate::liveness::instr_use_def(i).0.iter().any(|t| names.contains(t))
            || matches!(i, Instruction::Phi { incomings, .. } if incomings.iter().any(|(t, _)| names.contains(t)))
    };
    let field_of = |i: &Instruction| matches!(i, Instruction::FieldGet { object, .. } if names.contains(object));
    let keeps_nothing = |i: &Instruction| match i {
        Instruction::Binary { .. } => {
            used_by(i) || matches!(i, Instruction::Binary { op: Op::Eq | Op::NotEq, lhs, rhs, .. } if [lhs, rhs].iter().any(|t| is_null_const(func, **t)))
        }
        Instruction::IsType { val, ty, .. } => *ty == Type::Null || names.contains(val),
        Instruction::Coerce { dst, src, from_ty, to_ty } => names.contains(dst) || (names.contains(src) && (is_value_ty(to_ty) || joins_own(dst, from_ty, to_ty))),
        // (an interpolation copies the characters)
        Instruction::CallIntrinsic { intrinsic: Intrinsic::ToString, .. } => !boxed && used_by(i),
        Instruction::CallIntrinsic { intrinsic: Intrinsic::Length, .. } => used_by(i),
        Instruction::Copy { dst, .. } | Instruction::Bind { dst, .. } => names.contains(dst),
        _ => field_of(i),
    };
    // anything not listed here may release a reference or run code that does
    let quiet = |i: &Instruction| match i {
        Instruction::Const { .. }
        | Instruction::DebugDeclare { .. }
        | Instruction::Phi { .. }
        | Instruction::Copy { .. }
        | Instruction::Bind { .. }
        | Instruction::Binary { .. }
        | Instruction::Unary { .. }
        | Instruction::IsType { .. }
        | Instruction::GlobalValGet { .. }
        | Instruction::CellGet { .. }
        | Instruction::CallIntrinsic { intrinsic: Intrinsic::Length | Intrinsic::ToString | Intrinsic::StringBuildN, .. } => true,
        // a callee that changes nothing on the heap drops no reference a container holds
        Instruction::Call { .. } => writes.call_leaves_heap(&func.temp_types, i),
        Instruction::FieldGet { .. } | Instruction::CloneBox { .. } => true,
        Instruction::GlobalValSet { ty, .. } | Instruction::CellSet { ty, .. } => is_value_ty(ty),
        Instruction::Coerce { dst, src, from_ty, to_ty } => is_value_ty(to_ty) || renames(dst, *src, from_ty, to_ty),
        _ => field_of(i),
    };
    // For each block the value reaches: whether something else may have run since the phi.
    let mut entry: HashMap<BlockId, bool> = HashMap::new();
    let mut work = vec![block.id];
    let mut read = false;
    let mut read_on_an_arm = false;
    let mut uses_seen = HashSet::new();
    while let Some(id) = work.pop() {
        let Some(b) = func.block(id) else { return false };
        // `None` until the phi defines the value
        let mut disturbed = entry.get(&id).copied();
        for (k, i) in b.instructions.iter().enumerate() {
            if crate::liveness::instr_use_def(i).1.contains(&value) {
                disturbed = Some(false);
                continue;
            }
            if used_by(i) {
                if disturbed != Some(false) || !keeps_nothing(i) {
                    return false;
                }
                uses_seen.insert((id, k));
                read = true;
                read_on_an_arm |= id != block.id && !field_of(i);
            }
            disturbed = disturbed.map(|d| d || !quiet(i));
        }
        if crate::liveness::terminator_uses(&b.terminator).iter().any(|t| names.contains(t)) {
            return false;
        }
        let Some(out) = disturbed else { continue };
        for next in successors(&b.terminator) {
            let joined = entry.get(&next).map_or(out, |e| *e || out);
            if entry.insert(next, joined) != Some(joined) {
                work.push(next);
            }
        }
    }
    let all_reached = func
        .blocks
        .iter()
        .flat_map(|b| b.instructions.iter().enumerate().filter(|(_, i)| used_by(i)).map(|(k, _)| (b.id, k)))
        .all(|at| uses_seen.contains(&at));
    if !all_reached {
        return false;
    }
    // `value ?? default`: the arms meet again, and the default is evaluated after the value was read
    let arms: Vec<&BasicBlock> = successors(&block.terminator).into_iter().filter_map(|s| func.block(s)).collect();
    let meet = arms.len() == 2 && matches!((&arms[0].terminator, &arms[1].terminator), (Terminator::Jump(a), Terminator::Jump(b)) if a == b);
    if read_on_an_arm && meet {
        let literal = |t: &Temp| instructions().any(|i| matches!(i, Instruction::Const { dst, .. } if dst == t));
        return arms.iter().flat_map(|b| b.instructions.iter()).all(|i| quiet(i) || matches!(i, Instruction::Coerce { src, .. } if literal(src)));
    }
    read
}

fn is_null_const(func: &LinFunction, t: Temp) -> bool {
    func.blocks.iter().flat_map(|b| b.instructions.iter()).any(|i| matches!(i, Instruction::Const { dst, val: Const::Null } if *dst == t))
}

/// Whether `container` is a record no instruction of the program can write a field of (`immut`) and whose own
/// lifetime depends on no other container: a parameter, a record literal of this function, an immutable module
/// `val`, or a field read out of such a record. A slot of it then holds its value for as long as the function can
/// name the container, whatever the calls and stores in between do. (A record read out of a mutable container
/// without a reference of its own is not pinned: a store into that container can free it.)
pub(crate) fn immutable_pinned(facts: &Facts, writes: &crate::rc_elide::Writes, container: Temp) -> bool {
    fn pinned(facts: &Facts, writes: &crate::rc_elide::Writes, t: Temp, depth: u32) -> bool {
        let func = facts.func;
        if depth > 16 || !writes.immutable_value(&ty_of(func, t)) {
            return false;
        }
        match facts.defs(t) {
            [] => func.params.iter().any(|(p, _)| *p == t),
            [def] => match def {
                Instruction::Copy { src, .. } | Instruction::Bind { src, .. } => pinned(facts, writes, *src, depth + 1),
                Instruction::FieldGet { object, obj_ty, .. } => writes.immutable_value(obj_ty) && pinned(facts, writes, *object, depth + 1),
                Instruction::GlobalValGet { immutable, .. } => *immutable,
                Instruction::MakeObject { .. } => true,
                _ => false,
            },
            _ => false,
        }
    }
    if let Some(&known) = facts.pinned.borrow().get(&container) {
        return known;
    }
    let answer = pinned(facts, writes, container, 0);
    facts.pinned.borrow_mut().insert(container, answer);
    answer
}

/// Whether `t` is read through fields only, of records no instruction can write a field of, from a parameter or an
/// immutable module `val`: what `t` holds is held for as long as the function runs. A parameter is held by the
/// caller, and a self tail call takes a reference for what it hands a parameter the loop releases. (A record literal
/// of the function is left out: a later step that drops it may rebuild it in place.)
fn pinned_field_read(facts: &Facts, writes: &crate::rc_elide::Writes, t: Temp) -> bool {
    fn held(facts: &Facts, writes: &crate::rc_elide::Writes, t: Temp, depth: u32) -> bool {
        if depth > 16 {
            return false;
        }
        match facts.defs(t) {
            [] => facts.func.params.iter().any(|(p, _)| *p == t),
            [Instruction::Copy { src, .. } | Instruction::Bind { src, .. }] => held(facts, writes, *src, depth + 1),
            [Instruction::FieldGet { object, obj_ty, .. }] => writes.immutable_value(obj_ty) && held(facts, writes, *object, depth + 1),
            [Instruction::GlobalValGet { immutable, .. }] => *immutable,
            _ => false,
        }
    }
    let mut read = t;
    for _ in 0..16 {
        match facts.defs(read) {
            [Instruction::Copy { src, .. } | Instruction::Bind { src, .. }] => read = *src,
            [Instruction::FieldGet { .. }] => return held(facts, writes, read, 0),
            _ => return false,
        }
    }
    false
}

/// Whether some instruction that may change `container` ([`may_change_container`]) runs while a member of `group` (a
/// borrowed read out of it) is live or is used by it.
fn container_may_change_under(facts: &Facts, writes: &crate::rc_elide::Writes, live: &crate::liveness::Liveness, group: &[Temp], container: Temp) -> bool {
    if immutable_pinned(facts, writes, container) {
        return false;
    }
    for b in &facts.func.blocks {
        for (k, i) in b.instructions.iter().enumerate() {
            if !group.iter().any(|t| live.is_live_before(b.id, k, *t)) {
                continue;
            }
            if may_change_container(facts, writes, container, i) {
                return true;
            }
        }
    }
    false
}

/// The instructions and terminators using each temp, in function order.
struct UseSites<'f> {
    instructions: HashMap<Temp, Vec<&'f Instruction>>,
    terminators: HashMap<Temp, Vec<&'f Terminator>>,
}

impl<'f> UseSites<'f> {
    fn new(func: &'f LinFunction) -> Self {
        let mut sites = UseSites { instructions: HashMap::new(), terminators: HashMap::new() };
        for b in &func.blocks {
            for i in &b.instructions {
                for t in crate::liveness::instr_use_def(i).0 {
                    let of = sites.instructions.entry(t).or_default();
                    if !of.last().is_some_and(|last| std::ptr::eq(*last, i)) {
                        of.push(i);
                    }
                }
            }
            let used = match &b.terminator {
                Terminator::Return(Some(t)) => vec![*t],
                Terminator::CondJump { cond, .. } => vec![*cond],
                Terminator::Switch { val, .. } => vec![*val],
                Terminator::TailCall { args, .. } => args.clone(),
                _ => Vec::new(),
            };
            for t in used {
                sites.terminators.entry(t).or_default().push(&b.terminator);
            }
        }
        sites
    }

    fn instructions(&self, t: Temp) -> &[&'f Instruction] {
        self.instructions.get(&t).map_or(&[], Vec::as_slice)
    }

    fn terminators(&self, t: Temp) -> &[&'f Terminator] {
        self.terminators.get(&t).map_or(&[], Vec::as_slice)
    }
}

pub(crate) fn build_cx<'a>(func: &LinFunction, arity: &'a Env, writes: &crate::rc_elide::Writes) -> Cx<'a> {
    let plans = Plans::of(func);
    let fresh_merges = fresh_box_merges(func, &plans);
    let mut shelled = HashSet::new();
    let mut candidates: Vec<(Temp, Temp)> = Vec::new();
    let mut read_candidates: Vec<(Temp, Temp)> = Vec::new();
    for b in &func.blocks {
        for i in &b.instructions {
            match i {
                Instruction::FreeBoxShell { val } | Instruction::FreeBoxShellIfDistinct { val, .. } => {
                    shelled.insert(*val);
                }
                Instruction::Coerce { dst, src, from_ty, to_ty } if alias_boxed(from_ty) && matches!(plans.kind(dst, from_ty, to_ty), Some(conv::ConvKind::Box)) => {
                    candidates.push((*dst, *src));
                }
                // a borrowed read whose result is a pointer the pass does not manage (a boxed union
                // element) points into its container
                // (a fresh int-literal field box is not one: `rc_exact::field_get_fresh`)
                Instruction::FieldGet { object, obj_ty, field, .. } if crate::rc_exact::field_get_fresh(func, *object, obj_ty, field) => {}
                Instruction::Index { dst, object, result_ty, .. } | Instruction::FieldGet { dst, object, result_ty, .. }
                    if !managed_ty(result_ty) && !is_value_ty(result_ty) && func.temp_types.get(object).is_some_and(managed_ty) =>
                {
                    read_candidates.push((*dst, *object));
                }
                // ... or into the payload of a boxed union container (`u[1]` over `{ Int32: T } | Null` borrows the map's
                // slot through the box), unless codegen hands back a fresh box (`index_instr_fresh`)
                Instruction::Index { dst, object, obj_ty, key_ty, result_ty, .. }
                    if !managed_ty(result_ty) && !is_value_ty(result_ty) && is_union(func, *object) && !crate::rc_exact::index_instr_fresh(func, *object, obj_ty, key_ty, result_ty) =>
                {
                    read_candidates.push((*dst, *object));
                }
                Instruction::SealedArrayFieldGet { dst, array, result_ty, .. } | Instruction::BoxedArrayFieldGet { dst, array, result_ty, .. }
                    if !managed_ty(result_ty) && !is_value_ty(result_ty) && func.temp_types.get(array).is_some_and(managed_ty) =>
                {
                    read_candidates.push((*dst, *array));
                }
                _ => {}
            }
        }
    }
    let mut def_count: HashMap<Temp, usize> = HashMap::new();
    for b in &func.blocks {
        for i in &b.instructions {
            for d in crate::liveness::instr_use_def(i).1 {
                *def_count.entry(d).or_insert(0) += 1;
            }
        }
    }
    let sites = UseSites::new(func);
    let mut uf = Uf { parent: HashMap::new() };
    for b in &func.blocks {
        for i in &b.instructions {
            match i {
                Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => uf.union(*dst, *src),
                Instruction::Coerce { dst, src, from_ty, to_ty } if conv::plan_aliases_source(plans.convert(dst, from_ty, to_ty)) => uf.union(*dst, *src),
                _ => {}
            }
        }
    }
    let temps: Vec<Temp> = uf.parent.keys().copied().collect();
    let alias_root: HashMap<Temp, Temp> = temps.into_iter().map(|t| (t, uf.find(t))).collect();
    let null_consts = null_temps(func, &def_count);
    let cx0 = Cx { arity, plans: plans.clone(), box_parent: HashMap::new(), shelled: shelled.clone(), alias_root: alias_root.clone(), owner_boxes: HashSet::new(), ubox_payload: HashMap::new(), clone_views: HashMap::new(), quiet_reads: HashSet::new(), fresh_merges: fresh_merges.clone(), null_consts: null_consts.clone() };
    // Union boxes of a string / array / map that are classes of their own: every use is in the union use table
    // (borrowing calls, a payload store, a return, a phi, ...), none is a guarded or unaudited one.
    let mut ubox_payload: HashMap<Temp, Temp> = HashMap::new();
    let mut ubox_candidates = candidates.clone();
    for b in &func.blocks {
        for i in &b.instructions {
            if let Instruction::Coerce { dst, src, from_ty, to_ty } = i {
                if borrowing_box(from_ty) && !alias_boxed(from_ty) && matches!(plans.kind(dst, from_ty, to_ty), Some(conv::ConvKind::Box)) {
                    ubox_candidates.push((*dst, *src));
                }
            }
        }
    }
    'ubox: for &(dst, src) in &ubox_candidates {
        if def_count.get(&dst) != Some(&1) || !is_union(func, dst) || !is_rc(func, src) {
            continue;
        }
        for &i in sites.instructions(dst) {
            if matches!(i, Instruction::Phi { .. }) {
                continue;
            }
            if let Some((_, Use::Unknown(why))) = uses_of(func, i, &cx0).iter().find(|(t, u)| *t == dst && matches!(u, Use::Unknown(_))) {
                if why_on() {
                    let d = format!("{i:?}");
                    let head: String = d.chars().take_while(|c| c.is_alphanumeric()).collect();
                    let extra = match i {
                        Instruction::Call { callee: CallTarget::Named(n), .. } => format!(" {n}"),
                        Instruction::CallIntrinsic { intrinsic, .. } => format!(" {intrinsic:?}"),
                        _ => String::new(),
                    };
                    eprintln!("[rc-why] alias-box blocked by {why} :: {head}{extra} in {}", func.name.as_deref().unwrap_or("?"));
                }
                continue 'ubox;
            }
        }
        for t in sites.terminators(dst) {
            if matches!(t, Terminator::CondJump { .. } | Terminator::Switch { .. }) {
                continue 'ubox;
            }
        }
        ubox_payload.insert(dst, src);
    }
    let candidates: Vec<(Temp, Temp)> = candidates.into_iter().filter(|(d, _)| !ubox_payload.contains_key(d)).collect();
    let mut box_parent = HashMap::new();
    let mut quiet_reads: HashSet<Temp> = HashSet::new();
    'cand: for (dst, src) in candidates {
        if def_count.get(&dst) != Some(&1) {
            continue;
        }
        for &i in sites.instructions(dst) {
            let ok = match i {
                // a call to a Lin function (never a runtime symbol, whose result may alias its
                // argument) that is not a partial application; the callee only borrows the box
                Instruction::Call { callee, ret_ty, args, .. } => {
                    !matches!(ret_ty, Type::Function { .. })
                        && match callee {
                            CallTarget::Direct(_) => true,
                            CallTarget::Named(n) => !n.starts_with("lin_"),
                            CallTarget::Indirect(_) => false,
                        }
                        && args.contains(&dst)
                }
                Instruction::Binary { .. } => true,
                Instruction::FreeBoxShell { val } => *val == dst,
                Instruction::FreeBoxShellIfDistinct { val, other } => *val == dst && *other != dst,
                _ => false,
            };
            if !ok {
                continue 'cand;
            }
        }
        if !sites.terminators(dst).is_empty() {
            continue 'cand;
        }
        box_parent.insert(dst, src);
    }
    // Borrowed union reads: the pointer is only ever READ at an instant (cloned, retained, compared,
    // passed to a borrowing call, copied into a container), so keeping the container alive until its last
    // use is all that is needed; it must never escape (return, phi, closure capture, cell / global store).
    let read_live = if read_candidates.is_empty() { None } else { Some(crate::liveness::Liveness::compute(func)) };
    let facts = Facts::new(func);
    'read: for (read, container) in read_candidates {
        // the read and its `Copy` / `Bind` aliases (the same pointer): every use of every member must be an instant read
        let mut group: Vec<Temp> = vec![read];
        let mut k = 0;
        while k < group.len() {
            let t = group[k];
            for &i in sites.instructions(t) {
                if let Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } = i {
                    if *src == t && !group.contains(dst) {
                        group.push(*dst);
                    }
                }
            }
            k += 1;
        }
        for &dst in &group {
            if def_count.get(&dst) != Some(&1) {
                continue 'read;
            }
            for &i in sites.instructions(dst) {
                let ok = match i {
                    Instruction::Copy { dst: d, .. } | Instruction::Bind { dst: d, .. } => group.contains(d),
                    Instruction::CloneBox { src, .. } => *src == dst,
                    Instruction::Retain { val, .. } | Instruction::Release { val, .. } => *val == dst,
                    Instruction::Binary { .. } | Instruction::IsType { .. } | Instruction::SumTagEq { .. } | Instruction::HasPattern { .. } | Instruction::MatchesSchema { .. } => true,
                    // An unbox hands back either a copy of a scalar, or a managed value the pass models (an
                    // owned +1, or its own pin of the payload). A bare `Unbox` of a managed payload, or a
                    // conversion the table cannot model, is an alias the lowerer frees on its own schedule: the
                    // container could then be released before the alias's last use.
                    Instruction::Unbox { result_ty, .. } => is_value_ty(result_ty),
                    Instruction::Coerce { dst: unboxed, src, from_ty, to_ty } => {
                        matches!(plans.kind(unboxed, from_ty, to_ty), Some(conv::ConvKind::Unbox))
                            && (is_value_ty(to_ty) || (managed_ty(to_ty) && conv_def(&cx0, unboxed, *src, &func.repr_of(*src), is_class_temp(func, *src), is_union(func, *src), from_ty, to_ty).is_some()))
                    }
                    Instruction::MakeArray { spreads, .. } => spreads.is_empty(),
                    Instruction::IndexSet { value, key, object, .. } => *value == dst && *key != dst && *object != dst,
                    Instruction::Call { callee, ret_ty, args, .. } => {
                        !matches!(ret_ty, Type::Function { .. })
                            && match callee {
                                CallTarget::Direct(_) => true,
                                CallTarget::Named(n) => !n.starts_with("lin_"),
                                CallTarget::Indirect(_) => false,
                            }
                            && args.contains(&dst)
                    }
                    Instruction::CallIntrinsic { intrinsic, args, ret_ty, .. } => {
                        intrinsic_conventions(intrinsic).is_some_and(|c| {
                            // a borrowed result that is not a value the pass manages may alias the argument
                            (managed_ty(ret_ty) || is_value_ty(ret_ty) || c.ret == Convention::Own)
                                && args.iter().enumerate().all(|(k, a)| *a != dst || c.params.get(k).copied().or(c.vararg) == Some(Convention::Borrow))
                        })
                    }
                    _ => false,
                };
                if !ok {
                    continue 'read;
                }
            }
            if !sites.terminators(dst).is_empty() {
                continue 'read;
            }
            // a phi operand
            let phi_use = func.blocks.iter().flat_map(|b| b.instructions.iter()).any(|i| matches!(i, Instruction::Phi { incomings, .. } if incomings.iter().any(|(t, _)| *t == dst)));
            if phi_use {
                continue 'read;
            }
        }
        // the container must not change while the read is live: a write of the slot it points at frees the value (#519)
        if let Some(live) = &read_live {
            if container_may_change_under(&facts, writes, live, &group, container) {
                continue 'read;
            }
        }
        // only read: no retain / release of it and no store of it (an array store or literal takes its payload)
        let quiet = group.iter().all(|&t| {
            func.blocks.iter().flat_map(|b| b.instructions.iter()).all(|i| {
                !crate::liveness::instr_use_def(i).0.contains(&t)
                    || !matches!(i, Instruction::Retain { .. } | Instruction::Release { .. } | Instruction::MakeArray { .. } | Instruction::IndexSet { .. })
            })
        });
        if quiet {
            quiet_reads.extend(group.iter().copied());
        }
        for dst in group {
            box_parent.insert(dst, container);
        }
    }
    // A clone of a modelled read is a read of the same interior once `rc_elide` elides the clone (it
    // substitutes the read for the clone), so the clone's uses keep the container alive as well.
    let clones: Vec<(Temp, Temp)> = func
        .blocks
        .iter()
        .flat_map(|b| b.instructions.iter())
        .filter_map(|i| match i {
            Instruction::CloneBox { dst, src, .. } => box_parent.get(src).map(|p| (*dst, *p)),
            _ => None,
        })
        .collect();
    for (c, p) in clones {
        box_parent.entry(c).or_insert(p);
    }
    let mut owner_boxes = owner_boxes(func, &box_parent, &plans);
    owner_boxes.retain(|b| !ubox_payload.contains_key(b));
    // clones of a modelled read that are only borrowed
    let mut clone_views: HashMap<Temp, Temp> = HashMap::new();
    let cx1 = Cx { arity, plans: plans.clone(), box_parent: box_parent.clone(), shelled: shelled.clone(), alias_root: alias_root.clone(), owner_boxes: HashSet::new(), ubox_payload: ubox_payload.clone(), clone_views: HashMap::new(), quiet_reads: HashSet::new(), fresh_merges: fresh_merges.clone(), null_consts: null_consts.clone() };
    let chained: HashSet<Temp> = borrowed_chain_links(func, writes, &plans).into_iter().map(|(_, read)| read).collect();
    'cv: for i in func.blocks.iter().flat_map(|b| b.instructions.iter()) {
        let Instruction::CloneBox { dst, src, .. } = i else { continue };
        let (Some(container), true) = (box_parent.get(dst).copied(), is_union(func, *dst) && is_union(func, *src) && box_parent.contains_key(src)) else { continue };
        if def_count.get(dst) != Some(&1) || !(is_rc(func, container) || is_union(func, container)) {
            continue;
        }
        for b in &func.blocks {
            for u in &b.instructions {
                if !crate::liveness::instr_use_def(u).0.contains(dst) {
                    continue;
                }
                // (the phi of a chain of reads keeps nothing)
                if (matches!(u, Instruction::Phi { .. }) && !chained.contains(dst)) || uses_of(func, u, &cx1).iter().any(|(t, k)| t == dst && *k != Use::Borrow) {
                    continue 'cv;
                }
            }
            match &b.terminator {
                Terminator::Return(Some(t)) if t == dst => continue 'cv,
                Terminator::CondJump { cond: t, .. } | Terminator::Switch { val: t, .. } if t == dst => continue 'cv,
                Terminator::TailCall { args, .. } if args.contains(dst) => continue 'cv,
                _ => {}
            }
        }
        clone_views.insert(*dst, container);
    }
    Cx { arity, plans, box_parent, shelled, alias_root, owner_boxes, ubox_payload, clone_views, quiet_reads, fresh_merges, null_consts }
}

/// What the definition of a boxed-union temp gives the function.
fn union_def(func: &LinFunction, instr: &Instruction, cx: &Cx) -> Def {
    use Instruction::*;
    let pair = |t: &Temp| matches!(func.repr_of(*t), crate::repr::Repr::FlatBox { .. });
    match instr {
        Coerce { dst, src, .. } if pair(dst) => {
            if pair(src) { Def::Alias } else { Def::Owned }
        }
        CloneBox { dst, .. } if pair(dst) => Def::Owned,
        Copy { .. } | Bind { .. } => Def::Alias,
        Phi { .. } => Def::Phi,
        Coerce { dst, src, from_ty, to_ty } => match cx.plans.kind(dst, from_ty, to_ty) {
            None if is_union(func, *src) => Def::Alias,
            Some(conv::ConvKind::MapCopy | conv::ConvKind::FunctionCopy) => Def::Owned,
            // a boxed `Scalar | Null` into a wider boxed union is the same box; a flat one is boxed into a new box (or a
            // cached small-int / null box, whose release is a no-op)
            Some(conv::ConvKind::FlatUnionBox) if crate::rc_exact::boxed_flat_union_crossing(func, *dst, *src, from_ty, to_ty) => Def::Alias,
            Some(conv::ConvKind::FlatUnionBox) if func.repr_of(*src).is_flat_nullable() => Def::Owned,
            Some(conv::ConvKind::FlatUnionUnbox) if crate::rc_exact::boxed_flat_union_crossing(func, *dst, *src, from_ty, to_ty) => Def::Alias,
            Some(conv::ConvKind::FlatUnionUnbox) if crate::rc_exact::scalar_into_boxed_flat_union(func, *dst, *src, from_ty, to_ty) => Def::Owned,
            Some(conv::ConvKind::Box) => {
                if cx.ubox_payload.contains_key(dst) {
                    Def::AliasBox
                } else if borrowing_box(from_ty) {
                    Def::Unknown("alias box with an unaudited use")
                } else if matches!(lin_check::classify::classify(from_ty), lin_check::classify::TypeClass::Scalar) || sealed_record_box(cx.plans.convert(dst, from_ty, to_ty), from_ty) {
                    // a scalar box has no payload to release; `lin_box_record` retains its sealed record
                    Def::Owned
                } else {
                    Def::Unknown("box of a heap value")
                }
            }
            _ if sum_materialised_box(cx.plans.convert(dst, from_ty, to_ty), func, *src, to_ty) => Def::Owned,
            // a raw nullable record / sum node boxed into a new box of its own (`conv::repr_box_is_fresh`)
            _ if conv::repr_box_is_fresh(&func.repr_of(*src), from_ty, to_ty) => Def::Owned,
            // the null literal crosses into the null box (see `Cx::null_consts`)
            _ if cx.null_consts.contains(src) => Def::Owned,
            _ => Def::Unknown("union conversion"),
        },
        Call { callee, args, .. } => match callee {
            CallTarget::Named(n) if crate::lower::is_borrowed_val_wrapper(n) => Def::Stable,
            // a runtime symbol is owned only when audited (a symbol may return its argument's box or a pointer into it)
            CallTarget::Named(n) if n.starts_with("lin_") => {
                // ... or when it cannot have derived its result from an argument at all: every argument is a scalar or a
                // string (neither is a `TaggedVal` box, and a string has no boxed children to point into)
                // (a temp with no recorded type is not known to be a leaf)
                let args_are_leaves = all_args_scalar_or_str(&func.temp_types, args);
                if crate::box_shell::RUNTIME_FRESH_RESULT.contains(&n.as_str()) || RUNTIME_FRESH_UNION_RESULT.contains(&n.as_str()) || args_are_leaves {
                    Def::Owned
                } else {
                    Def::Unknown("runtime call that may return its union argument")
                }
            }
            // a Lin function returns an owned union unless `box_shell` found a return that may alias a union parameter
            CallTarget::Direct(g) => {
                if cx.arity.ret_alias.get(g).copied().unwrap_or(false) { Def::Unknown("call that may return its union argument") } else { Def::Owned }
            }
            CallTarget::Named(n) => match cx.arity.named_alias.get(n.as_str()) {
                Some(false) => Def::Owned,
                _ => Def::Unknown("call that may return its union argument"),
            },
            // a closure is any Lin function of the program
            CallTarget::Indirect(_) => {
                if cx.arity.any_alias { Def::Unknown("call that may return its union argument") } else { Def::Owned }
            }
        },
        CallIntrinsic { intrinsic, args, .. } => {
            if matches!(intrinsic, Intrinsic::Freeze) {
                // `box_shell::freeze_result`: an owned +1 (a new box, or a retained closure), or the argument's
                // own pointer sealed immortal (no count to manage)
                return freeze_def(func, args);
            }
            match intrinsic_conventions(intrinsic).map(|c| c.ret) {
                // `BoxStr` / `BoxArray` / `BoxObject` / `BoxFunction` wrap their argument in a new shell WITHOUT taking a
                // reference (the result is an alias box, not an owner)
                Some(Convention::Own)
                    if !matches!(intrinsic, Intrinsic::BoxStr | Intrinsic::BoxArray | Intrinsic::BoxObject | Intrinsic::BoxFunction)
                        && (crate::box_shell::allocates_fresh_result(intrinsic)
                            || !args.iter().any(|a| is_union(func, *a))
                            || result_is_own_reference(intrinsic)) =>
                {
                    Def::Owned
                }
                _ => Def::Unknown("union intrinsic result"),
            }
        }
        CloneBox { dst, src, .. } => {
            if is_union(func, *src) && matches!(func.repr_of(*src), crate::repr::Repr::Boxed(_) | crate::repr::Repr::FlatBox { .. }) {
                match cx.clone_views.get(dst) {
                    Some(container) => Def::View(*container),
                    None => Def::Owned,
                }
            } else {
                Def::Unknown("clone of a non-box")
            }
        }
        Index { object, obj_ty, key_ty, result_ty, .. } if crate::rc_exact::index_instr_fresh(func, *object, obj_ty, key_ty, result_ty) => Def::Owned,
        // an int-literal field boxed into a new box (`rc_exact::field_get_fresh`)
        FieldGet { object, obj_ty, field, .. } if crate::rc_exact::field_get_fresh(func, *object, obj_ty, field) => Def::Owned,
        // a borrowed read out of a container that is only read at an instant: it holds nothing, and the container outlives it
        Index { dst, .. } | FieldGet { dst, .. } | SealedArrayFieldGet { dst, .. } | BoxedArrayFieldGet { dst, .. } if cx.quiet_reads.contains(dst) => Def::Stable,
        Index { .. } => Def::Unknown("union view"),
        // Arithmetic on a boxed operand dispatches on the runtime tags (`lin_tagged_arith`) or unboxes, computes and re-boxes
        // (the bitwise operators): either way a new scalar box, and the operands are only read
        Binary { op, lhs, operand_ty, .. }
            if matches!(op, Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Mod | Op::BAnd | Op::BOr | Op::BXor | Op::Shl | Op::Shr)
                && lin_check::classify::classify(operand_ty).is_boxed_union_codegen()
                && matches!(func.repr_of(*lhs), crate::repr::Repr::Boxed(_)) =>
        {
            Def::Owned
        }
        // `{ a, ...rest }`: codegen allocates a new map (`lin_map_alloc`), copies the kept entries with the retaining
        // `lin_map_set{,_int}` (`lin_map_copy_except`) and boxes it (`lin_box_map`, no reference taken): a new owned box
        ObjectRest { .. } => Def::Owned,
        EnvCapture { .. } => Def::Stable,
        GlobalValGet { immutable: true, .. } => Def::Stable,
        // A mutable module slot holds its own box, like a cell (codegen releases the old box on every store): a read is a
        // borrowed view of it, valid until the slot is assigned. `run` gives every such read a `CloneBox` of its own
        // (`materialize_union_reads(.., true)`; the clone is a class of its own) and `rc_elide` keeps the clone only across
        // something that may assign the slot.
        GlobalValGet { immutable: false, .. } => Def::Stable,
        // A union cell holds its own box: a read is a borrowed view of it, valid until the cell is assigned or freed. It
        // is cloned at the read exactly like a mutable slot's.
        CellGet { .. } => Def::Stable,
        _ => Def::Unknown("union read"),
    }
}

pub(crate) fn defs_of(func: &LinFunction, instr: &Instruction, cx: &Cx) -> Vec<(Temp, Def)> {
    use Instruction::*;
    let one = |t: Temp, d: Def| vec![(t, d)];
    if let Some(d) = crate::liveness::instr_use_def(instr).1.into_iter().find(|d| is_union(func, *d)) {
        return one(d, union_def(func, instr, cx));
    }
    match instr {
        Const { dst, val } => match val {
            crate::ir::Const::Str(_) | crate::ir::Const::Null => one(*dst, Def::Immortal),
            _ => vec![],
        },
        Copy { dst, .. } | Bind { dst, .. } => one(*dst, Def::Alias),
        Phi { dst, .. } => one(*dst, Def::Phi),
        Unary { .. } | Binary { .. } => vec![],
        Coerce { dst, src, from_ty, to_ty } => {
            if cx.plans.is_alias_coerce(func, dst, *src, from_ty, to_ty) {
                one(*dst, Def::Alias)
            } else if cx.box_parent.contains_key(dst) {
                // the box is an unmanaged temp whose payload is kept alive through `box_parent`
                vec![]
            } else if let Some(d) = conv_def(cx, dst, *src, &func.repr_of(*src), is_class_temp(func, *src), is_union(func, *src), from_ty, to_ty) {
                one(*dst, d)
            } else {
                if why_on() && is_class_temp(func, *dst) {
                    eprintln!("[rc-why] conversion fn={} {:?} {:?} -> {:?}", func.name.as_deref().unwrap_or("?"), conv::convert(from_ty, to_ty).map(|p| (p.kind, p.result)), format!("{from_ty:?}").chars().take(70).collect::<String>(), format!("{to_ty:?}").chars().take(70).collect::<String>());
                }
                one(*dst, Def::Unknown("conversion"))
            }
        }
        Call { dst, callee, args, ret_ty } => {
            if !managed_ty(ret_ty) {
                return vec![];
            }
            match callee {
                CallTarget::Named(n) if crate::lower::is_borrowed_val_wrapper(n) => one(*dst, Def::Stable),
                CallTarget::Named(n) if crate::lower::is_map_str_borrow(n) => one(*dst, Def::View(args[0])),
                _ => one(*dst, Def::Owned),
            }
        }
        CallIntrinsic { dst, intrinsic, args, ret_ty } => {
            if !managed_ty(ret_ty) {
                return vec![];
            }
            if matches!(intrinsic, Intrinsic::Freeze) {
                // `box_shell::freeze_result`: an owned +1 (a new box, or a retained closure), or the argument's
                // own pointer sealed immortal (no count to manage)
                return one(*dst, freeze_def(func, args));
            }
            match intrinsic_conventions(intrinsic).map(|c| c.ret) {
                Some(Convention::Own) => one(*dst, Def::Owned),
                Some(Convention::Borrow) => one(*dst, Def::RetainAtDef),
                _ => one(*dst, Def::Unknown("intrinsic")),
            }
        }
        MakeClosure { dst, .. } => one(*dst, Def::Owned),
        // a capture-less closure over an imported / FFI symbol: `make_closure_struct_desc` allocates a fresh +1 closure
        MakeNamedClosure { dst, .. } => one(*dst, Def::Owned),
        MakeObject { dst, stack, .. } => one(*dst, if *stack { Def::Unknown("stack object") } else { Def::Owned }),
        MakeArray { dst, .. } => one(*dst, Def::Owned),
        Index { dst, object, obj_ty, key_ty, result_ty, .. } => {
            if !managed_ty(result_ty) {
                return vec![];
            }
            // a fresh read (a nullable record projected out of a map or a union, say) is owned whatever its container
            if crate::rc_exact::index_instr_fresh(func, *object, obj_ty, key_ty, result_ty) {
                return one(*dst, Def::Owned);
            }
            if is_nullable_record(result_ty) && !is_rc(func, *object) {
                return vec![];
            }
            if is_rc(func, *object) {
                one(*dst, Def::View(*object))
            } else {
                one(*dst, Def::RetainAtDef)
            }
        }
        FieldGet { dst, object, obj_ty, result_ty, field, .. } => {
            if !managed_ty(result_ty) || (is_nullable_record(result_ty) && !is_rc(func, *object)) {
                return vec![];
            }
            if crate::rc_exact::field_get_fresh(func, *object, obj_ty, field) || crate::rc_exact::tagged_open_object_field_read(obj_ty, field, result_ty) || sum_read_out_of_tagged_slot(result_ty, obj_ty, field) {
                one(*dst, Def::Owned)
            } else if is_rc(func, *object) {
                one(*dst, Def::View(*object))
            } else {
                one(*dst, Def::RetainAtDef)
            }
        }
        SealedArrayFieldGet { dst, array, arr_ty, result_ty, field, .. } | BoxedArrayFieldGet { dst, array, arr_ty, result_ty, field, .. } => {
            if !managed_ty(result_ty) || (is_nullable_record(result_ty) && !is_rc(func, *array)) {
                return vec![];
            }
            if sum_read_out_of_tagged_slot(result_ty, arr_ty, field) {
                one(*dst, Def::Owned)
            } else if is_rc(func, *array) { one(*dst, Def::View(*array)) } else { one(*dst, Def::RetainAtDef) }
        }
        EnvCapture { dst, ty, .. } => {
            if managed_ty(ty) { one(*dst, Def::Stable) } else { vec![] }
        }
        ArrayLenCheck { .. } => vec![],
        // (a new owned box: see `union_def`)
        ObjectRest { dst, .. } => one(*dst, Def::Owned),
        GlobalValSet { .. } => vec![],
        GlobalValGet { dst, ty, immutable, .. } => {
            if !managed_ty(ty) {
                vec![]
            } else if *immutable {
                one(*dst, Def::Stable)
            } else {
                one(*dst, Def::Root)
            }
        }
        MakeCell { dst, .. } => one(*dst, Def::Unknown("cell")),
        CellGet { dst, ty, .. } => {
            if managed_ty(ty) { one(*dst, Def::RetainAtDef) } else { vec![] }
        }
        CellSet { .. } | FreeCell { .. } | IndexSet { .. } | FieldSet { .. } | PrefetchElem { .. } | PrefetchChain { .. } => vec![],
        SealedElemBase { .. } => vec![],
        Retain { .. } | Release { .. } | FreeBoxShell { .. } | FreeBoxShellIfDistinct { .. } | ReleaseIfDistinct { .. } | ReleaseRawIfDistinct { .. } => vec![],
        CloneBox { dst, src, .. } if is_retain_clone(func, *dst, *src) => one(*dst, Def::Alias),
        CloneBox { dst, .. } => one(*dst, Def::Unknown("clone box")),
        IsType { .. } | SumTagEq { .. } | HasPattern { .. } | MatchesSchema { .. } | CopyOut { .. } | CopyInto { .. } | RangeInBounds { .. } => vec![],
        Box { dst, .. } => one(*dst, Def::Unknown("box")),
        // `Instruction::Unbox` is codegen's bare `unbox_ptr` whatever the table says for the crossing.
        Unbox { dst, .. } => one(*dst, Def::Unknown("unbox")),
        Panic { .. } | DebugDeclare { .. } => vec![],
    }
}

/// The uses of `instr`, with the boxed-union operands re-read under the union model: a plain class's
/// `Consume` takes a reference, a union's takes (at most) the payload reference, and many things a plain value
/// does freely (stored in a record, captured, handed to a runtime symbol) are not yet audited for a box.
pub(crate) fn uses_of(func: &LinFunction, instr: &Instruction, cx: &Cx) -> Vec<(Temp, Use)> {
    let mut v = uses_of_base(func, instr, cx);
    for (t, u) in v.iter_mut() {
        if is_union(func, *t) {
            *u = union_use(func, instr, *t, *u, cx);
        }
    }
    // every use of a union box that is a class of its own is also a borrow of its payload
    let extra: Vec<(Temp, Use)> = v.iter().filter_map(|(t, _)| cx.ubox_payload.get(t).map(|p| (*p, Use::Borrow))).collect();
    v.extend(extra);
    v
}

/// The `Decimal` / `BigInt` operators (decimal.rs, bignum.rs): every one of them reads its operands through
/// `borrow`, which checks the tag and copies (`Decimal`) or reborrows (`BigInt`) the payload behind the box,
/// and returns a new `DecimalBox` / `BigNumBox`, a new string, a scalar or `make_error_tagged`. No retain, no
/// release, nothing stored (the `lin_tagged_release` calls in those files are all in their `#[test]` modules).
/// So they write nothing whatever they are handed, a borrowed view into a container included.
const READ_ONLY_OPERATORS: &[&str] = &[
    "lin_decimal_add",
    "lin_decimal_sub",
    "lin_decimal_mul",
    "lin_decimal_div",
    "lin_decimal_pow",
    "lin_decimal_neg",
    "lin_decimal_abs",
    "lin_decimal_round",
    "lin_decimal_set_scale",
    "lin_decimal_scale",
    "lin_decimal_cmp",
    "lin_decimal_to_string",
    "lin_pair_decimal_to_int64",
    "lin_decimal_to_float64",
    "lin_bignum_add",
    "lin_bignum_sub",
    "lin_bignum_mul",
    "lin_bignum_div",
    "lin_bignum_mod",
    "lin_bignum_pow",
    "lin_bignum_modpow",
    "lin_bignum_neg",
    "lin_bignum_abs",
    "lin_bignum_cmp",
    "lin_bignum_sign",
    "lin_bignum_to_string",
    "lin_pair_bignum_to_int64",
    "lin_bignum_to_float64",
];

/// Runtime symbols audited against their definitions (`lin-runtime/src/array.rs`) to only READ their boxed-union
/// arguments: `lin_iterable_length` reads the tag and the array length; `lin_array_concat_dyn`,
/// `lin_array_append_dyn` and `lin_array_prepend_dyn` build a new array, copying and RETAINING the elements of
/// their operands (`copy_all_retaining`, `lin_push_dyn`).
///
/// Also (each read in `lin-runtime`): `lin_array_slice_dyn`, `lin_array_unique` and `lin_keys_any` only read their operand
/// and build a new value; `lin_stream_cycle` and `lin_stream_repeat` take their own reference with `lin_tagged_clone`.
const RUNTIME_BORROWS_UNION_ARGS: &[&str] = &[
    "lin_value_field_settled",
    "lin_iterable_length",
    "lin_map_or_null",
    "lin_array_concat_dyn",
    "lin_array_append_dyn",
    "lin_array_prepend_dyn",
    "lin_array_slice_dyn",
    "lin_array_unique",
    "lin_keys_any",
    "lin_stream_cycle",
    "lin_stream_repeat",
    "lin_tagged_sort_cmp",
    // each read against its definition: the handle, the strings and the options / value are only read (a string field
    // the options walk boxes is its own retained box), and `lin_stream_for` retains the body closure it keeps
    "lin_regex_is_match",
    "lin_regex_find",
    "lin_regex_find_all",
    "lin_regex_replace",
    "lin_regex_split",
    "lin_stream_for",
    // only calls the thunk closure (never keeps it)
    "lin_test_guard",
    "lin_fs_write_json",
    "lin_fs_write_json_compact",
    "lin_http_fetch_with",
    // The CSV stream adapters (`stream.rs`): each takes its upstream with `own_upstream`, which RETAINS its own
    // reference (`lin_stream_retain_box`) and leaves the caller's box alone, and reads the projection's column
    // array without freeing it ("we read from the boxed array but do NOT free it (caller owns it)").
    "lin_stream_csv_rows",
    "lin_stream_csv_records",
    "lin_stream_csv_records_projected",
    // `lin_array_elem_sort_cmp` (tagged.rs) reads the key array's header and two of its elements through
    // `array_elem_as_tagged` (a copy of the in-place element, no RC change) and compares them with the
    // read-only `lin_tagged_sort_cmp`: no retain, no release, nothing stored.
    "lin_array_elem_sort_cmp",
    // read an `Int32` key list and write `Int32`s into it or into the position list: no reference is taken
    "lin_sort_by_difference",
    "lin_order_by_difference",
    "lin_order_by_keys",
    // order the elements of a list where they are
    "lin_sort_natural_ints",
    "lin_sort_natural_floats",
    "lin_sort_natural_strings",
    // `lin_immortalize` (frozen.rs) seals the value's refcount in place (and a closure's captured env): it takes
    // no reference, frees nothing and stores nothing. The sealed count makes every later retain / release of the
    // value a no-op, so the class's own accounting stays balanced whoever placed it.
    "lin_immortalize",
    // `lin_mark_thread_visible` (narrow.rs) flags the lists inside a value and `lin_narrow_settle` takes only
    // a flag byte: neither takes a reference to its argument or keeps it.
    "lin_mark_thread_visible",
    "lin_narrow_settle",
    // sets the list's flag and capacity
    "lin_array_fix_length",
    // `lin_jq_query` (jq.rs) and `lin_yaml_stringify` / `lin_yaml_stringify_all` (yaml.rs) read their input with
    // `tagged_to_json`, which walks the value and only releases the temporaries it made itself
    // (`box_field_value`, `dynamic_to_map`), and build a new value / string or `make_error_tagged`.
    "lin_jq_query",
    "lin_yaml_stringify",
    "lin_yaml_stringify_all",
];

/// Does the literal `dst = { fields }` take over the reference of its `i`th operand (the pass retains first when the
/// operand is used again)? A sum node adopts the sum / nullable-sum children it is given (no retain at the store); a
/// packed record takes over a value whose slot holds the same pointer (`record_literal_field_moves`); anything else
/// (a map, a boxed object, the other fields) retains what it stores. Shared by the pass and the exact verifier (a wrong
/// answer here silences the verifier as well, so ASan is the backstop).
pub fn record_literal_consumes_field(func: &LinFunction, dst: Temp, fields: &[(String, Temp)], i: usize) -> bool {
    if func.repr_of(dst).sumnode_sum_ty().is_some() {
        return matches!(
            func.temp_types.get(&fields[i].1).map(lin_check::classify::classify),
            Some(lin_check::classify::TypeClass::Sum | lin_check::classify::TypeClass::NullableSum)
        );
    }
    record_literal_field_moves(func, dst, fields, i)
}

/// True iff the packed-record literal defining `dst` stores `fields[i]`'s operand by taking over the
/// operand's reference: the slot is a plain heap pointer slot (`String`, array, map, nested sealed
/// record, nullable sealed record: the `Ptr` slots of codegen's `field_slot`, never a tagged or
/// `SumNode` slot) and the operand already has the slot's exact representation, so codegen stores the
/// pointer verbatim with no retain (`SlotStore { owned: true }`). Anything that converts (a
/// projection, a union unbox) keeps the borrowing store. An earlier duplicate of a key is not stored
/// at all (codegen keeps the last), so it is never a move.
/// The pass, the verifier and codegen all call this, so they cannot disagree.
pub fn record_literal_field_moves(func: &LinFunction, dst: Temp, fields: &[(String, Temp)], i: usize) -> bool {
    let (field, t) = (&fields[i].0, fields[i].1);
    let repr = func.repr_of(dst);
    let Some(sf) = repr.packed_struct_fields() else { return false };
    if fields[i + 1..].iter().any(|(k, _)| k == field) {
        return false;
    }
    let (Some(fty), Some(vty)) = (sf.get(field), func.temp_types.get(&t)) else { return false };
    let raw_record = |r: &crate::repr::Repr| r.packed_struct_fields().is_some();
    let same = |a: &indexmap::IndexMap<String, Type>, b: &indexmap::IndexMap<String, Type>| Type::same_layout(a, b);
    match fty {
        Type::Str | Type::StrLit(_) => matches!(vty, Type::Str | Type::StrLit(_)),
        Type::Array(_) | Type::FixedArray(_) | Type::Map { .. } => fty == vty,
        Type::Object { .. } => match (Type::sealed_fields(fty), Type::sealed_fields(vty)) {
            (Some(a), Some(b)) => same(a, b) && raw_record(&func.repr_of(t)),
            _ => false,
        },
        Type::Union(_) => {
            use lin_check::classify::{classify, TypeClass};
            if matches!(classify(fty), TypeClass::Sum | TypeClass::NullableSum) {
                return false;
            }
            match (Type::nullable_record_fields(fty), Type::sealed_fields(vty)) {
                (Some(a), Some(b)) => same(&a, b) && raw_record(&func.repr_of(t)),
                _ => false,
            }
        }
        _ => false,
    }
}

/// True iff this `Push` appends a packed record to a pointer-backed packed record array
/// (`lin_sealed_ptr_array_push`): the array then takes over the element's reference
/// (`lin_sealed_ptr_array_push_owned`) instead of retaining its own. The same test codegen uses to
/// select that path, shared so the pass, the verifier and codegen agree.
pub fn push_takes_over_packed_elem(arr_repr: &crate::repr::Repr, elem_repr: &crate::repr::Repr) -> bool {
    arr_repr.packed_sealed_array_layout().is_some() && elem_repr.packed_struct_fields().is_some()
}

fn union_use(func: &LinFunction, instr: &Instruction, t: Temp, base: Use, cx: &Cx) -> Use {
    use Instruction::*;
    if let Use::Unknown(_) = base {
        // a few the base table leaves open that the union model decides itself
        match instr {
            CloneBox { src, .. } if *src == t => return Use::Borrow,
            FreeBoxShell { val } if *val == t => return Use::Borrow,
            FreeBoxShellIfDistinct { .. } if is_unconditional_shell_free(func, cx, instr) == Some(t) => return Use::Borrow,
            Coerce { dst, src, from_ty, to_ty } if *src == t => {
                return match cx.plans.convert(dst, from_ty, to_ty) {
                    Some(p) if p.result == conv::Ownership::Value => Use::Borrow,
                    // an identity between two spellings of a boxed union: the same box, one class (see the class union-find)
                    None if is_union(func, *dst) => Use::Borrow,
                    Some(_) if crate::rc_exact::boxed_flat_union_crossing(func, *dst, *src, from_ty, to_ty) => Use::Borrow,
                    _ => base,
                };
            }
            _ => return base,
        }
    }
    match instr {
        MakeArray { spreads, .. } if spreads.iter().any(|(_, s)| *s == t) => Use::Borrow,
        MakeArray { .. } => if base == Use::Consume { Use::ConsumeP } else { base },
        // A record / map literal retains the payload of each value it stores (`lin_map_set` retains the inner), and
        // the creator releases its own
        MakeObject { .. } => Use::Borrow,
        // A cell, a closure environment and a mutable module slot take over the WHOLE box (a union cell holds its
        // own, `CloneBox`ed, box and releases it on reassignment / at the end), which `base` already says
        MakeCell { .. } | CellSet { .. } | MakeClosure { .. } | GlobalValSet { .. } => base,
        // `lin_stream_reduce` takes its initial accumulator's box whole, as a cell does
        CallIntrinsic { intrinsic: Intrinsic::StreamReduce, args, .. }
            if args.get(1) == Some(&t) && args.first() != Some(&t) && args.get(2) != Some(&t) => base,
        // `Push` of a union element goes through the retaining `lin_push_dyn`: the caller keeps its box
        CallIntrinsic { intrinsic: Intrinsic::Push, args, .. } if args.get(1) == Some(&t) && args.first() != Some(&t) => Use::Borrow,
        IndexSet { value, obj_ty, .. } if *value == t => {
            if matches!(obj_ty, Type::Array(_) | Type::FixedArray(_)) && base == Use::Consume {
                Use::ConsumeP
            } else if crate::repr::map_store_borrows_boxed_union(obj_ty, &func.repr_of(t)) {
                // a boxed union stored into a map / open object goes to `lin_map_set{,_int,_tagged_key}`
                // as is, which copies the tag and retains the payload: the caller keeps its box. A record
                // written through `IndexSet` (one with a recursive-sum field, say, which is not lowered to
                // `FieldSet`) does the same: `emit_record_set_by_name` hands the box as is to
                // `lin_record_set_field`, which stores into the slot like `store_field_slot`, and an unpacked
                // record is a map (`emit_map_set`)
                Use::Borrow
            } else if matches!(obj_ty, Type::TypeVar(_) | Type::Union(_)) && matches!(func.repr_of(t), crate::repr::Repr::Boxed(_)) {
                // a boxed union stored into a dynamic (`AnyVal` / union) container: codegen dispatches on the key and
                // the container at run time, and every branch leaves the caller's box alone: an array slot gets a
                // `lin_tagged_clone` that `lin_array_set_owned` consumes (`emit_array_set_owned_box`), a map or
                // record slot goes through the retaining `lin_map_set{,_int}` / record setter
                Use::Borrow
            } else {
                Use::Unknown("union stored by an element store")
            }
        }
        // A record field store copies: `compile_ir_field_set` stores with `SlotStore { owned: false }`, so a tagged slot
        // takes its own reference to the payload (`lin_tagged_slot_set` retains it), an IntLit slot unboxes the scalar, a
        // nullable-record or sum-node slot gets a fresh projection, and the caller keeps its box (the base table's
        // borrow of a sealed record's slot)
        FieldSet { value, .. } if *value == t && base == Use::Borrow => Use::Borrow,
        FieldSet { object, .. } if *object == t => base,
        FieldSet { .. } => Use::Unknown("union stored by a field store"),
        // runtime symbols audited to only read their (union) arguments
        Call { callee: CallTarget::Named(n), .. } if RUNTIME_BORROWS_UNION_ARGS.contains(&n.as_str()) || READ_ONLY_OPERATORS.contains(&n.as_str()) => Use::Borrow,
        Call { callee: CallTarget::Named(n), .. } if n.starts_with("lin_") => Use::Unknown("union argument of a runtime symbol"),
        CallIntrinsic { .. } => if base == Use::Borrow { base } else { Use::Unknown("union to an owning intrinsic") },
        _ => if base == Use::Consume { Use::Unknown("union consumed") } else { base },
    }
}

fn uses_of_base(func: &LinFunction, instr: &Instruction, cx: &Cx) -> Vec<(Temp, Use)> {
    use Instruction::*;
    let mut v: Vec<(Temp, Use)> = Vec::new();
    match instr {
        Const { .. } | MakeNamedClosure { .. } | GlobalValGet { .. } | DebugDeclare { .. } => {}
        // Same count: not a use of the class at all.
        Copy { .. } | Bind { .. } | Phi { .. } => {}
        Unary { operand, .. } => v.push((*operand, Use::Borrow)),
        Binary { lhs, rhs, .. } => {
            v.push((*lhs, Use::Borrow));
            v.push((*rhs, Use::Borrow));
        }
        Coerce { dst, src, from_ty, to_ty } => {
            if !cx.plans.is_alias_coerce(func, dst, *src, from_ty, to_ty) {
                let modelled = cx.box_parent.contains_key(dst)
                    || matches!(cx.plans.kind(dst, from_ty, to_ty), Some(conv::ConvKind::MapCopy | conv::ConvKind::FunctionCopy))
                    || cx.ubox_payload.contains_key(dst)
                    || conv_def(cx, dst, *src, &func.repr_of(*src), is_class_temp(func, *src), is_union(func, *src), from_ty, to_ty).is_some()
                    // `lin_box_record` retains the sealed record it boxes (the box is an owner, `union_def`): the record is only read
                    || (is_union(func, *dst) && (sealed_record_box(cx.plans.convert(dst, from_ty, to_ty), from_ty) || sum_materialised_box(cx.plans.convert(dst, from_ty, to_ty), func, *src, to_ty)))
                    // the new box of a raw nullable record / sum node takes its own reference: the source is only read
                    || (is_union(func, *dst) && conv::repr_box_is_fresh(&func.repr_of(*src), from_ty, to_ty))
                    // a crossing into `Null` produces the null constant, and a `Null` source is the null constant: the source
                    // is only read either way
                    || matches!(to_ty, Type::Null)
                    || matches!(from_ty, Type::Null)
                    || cx.null_consts.contains(src)
                    // nothing has type `Never` (the element of `[]`): a crossing into it is dead code that holds nothing
                    || matches!(to_ty, Type::Never);
                if modelled {
                    v.push((*src, Use::Borrow));
                } else if cx.owning_box(dst, from_ty, to_ty) {
                    // the box takes over a reference to its payload (see `Cx::owning_box`)
                    v.push((*src, Use::Consume));
                } else {
                    v.push((*src, Use::Unknown("conversion")));
                }
            }
        }
        Call { callee, args, .. } => {
            let runtime = matches!(callee, CallTarget::Named(n) if n.starts_with("lin_"));
            let consumed: &[usize] = match callee {
                CallTarget::Named(n) => match n.as_str() {
                    "lin_strbuf_push_owned" => &[1],
                    "lin_strbuf_finish" => &[0],
                    _ => &[],
                },
                _ => &[],
            };
            if let CallTarget::Indirect(t) = callee {
                v.push((*t, Use::Borrow));
            }
            for (i, a) in args.iter().enumerate() {
                // (a partial application's closure takes its own reference to each argument it is given: codegen's
                // `own_partial_arg` retains it, or clones a union box, so the caller only lends it)
                // (`lin_box_sumnode` takes no reference of its own: the node's +1 moves into the box, which releases
                // the node with it)
                let u = if consumed.contains(&i) || matches!(callee, CallTarget::Named(n) if n == "lin_box_sumnode") {
                    Use::Consume
                } else if matches!(ty_of(func, *a), Type::Function { .. }) {
                    // (`lin_stream_for` retains the body closure it calls: `retain_closure`, stream.rs; `lin_immortalize`
                    // seals a closure-valued module `val` in place, see `RUNTIME_BORROWS_UNION_ARGS`)
                    if runtime && !matches!(callee, CallTarget::Named(n) if n == "lin_stream_for" || n == "lin_immortalize" || n == "lin_mark_thread_visible" || n == "lin_array_fix_length" || n == "lin_test_guard") { Use::Unknown("function arg of a runtime symbol") } else { Use::Borrow }
                } else {
                    Use::Borrow
                };
                v.push((*a, u));
            }
        }
        CallIntrinsic { intrinsic, args, .. } => match intrinsic_conventions(intrinsic) {
            None => {
                for a in args {
                    v.push((*a, Use::Unknown("unaudited intrinsic")));
                }
            }
            Some(c) => {
                for (i, a) in args.iter().enumerate() {
                    let u = if crate::lower::is_sealed_scalar_repr(&ty_of(func, *a)) && c.params.get(i).copied().or(c.vararg).unwrap_or(Convention::Own) == Convention::Own {
                        if matches!(intrinsic, Intrinsic::Push)
                            && i == 1
                            && push_takes_over_packed_elem(&func.repr_of(args[0]), &func.repr_of(args[1]))
                        {
                            // a packed record array stores the pointer itself (`lin_sealed_ptr_array_push_owned`)
                            Use::Consume
                        } else if matches!(intrinsic, Intrinsic::Push) && i == 1 {
                            // codegen's `Intrinsic::Push` never takes over a packed record's reference, whatever the
                            // array: a packed sealed array retains the struct (`lin_sealed_ptr_array_push`), a tagged
                            // array stores a new map materialised from it (`tagged_array_push_value`), and the dynamic
                            // path pushes a retaining box of it (`lin_push_dyn`) and frees the box
                            Use::Borrow
                        } else {
                            // Whether a packed record handed to an owning parameter is copied or moved
                            // depends on the container's element slot, which the intrinsic does not state.
                            Use::Unknown("packed record stored by an intrinsic")
                        }
                    } else if c.params.get(i).copied().or(c.vararg).unwrap_or(Convention::Own) == Convention::Own {
                        Use::Consume
                    } else {
                        Use::Borrow
                    };
                    v.push((*a, u));
                }
            }
        },
        MakeClosure { captures, capture_kinds, .. } => {
            for (i, t) in captures.iter().enumerate() {
                let k = capture_kinds.get(i).copied().unwrap_or(CaptureRelease::None);
                v.push((*t, if k.takes_value() { Use::Consume } else { Use::Borrow }));
            }
        }
        MakeObject { dst, fields, spreads, computed_fields, .. } => {
            // A sum node (`*SumNode`) takes over its recursive children: the node owns +1 of each, with no retain at the
            // store (the lowerer's transfer), unlike a record or map literal, which retains what it stores.
            // (the same decision as `repr::make_object_repr`: an eligible sum and no spreads; on the boxed fallback the literal
            // retains what it stores)
            for (i, (_, t)) in fields.iter().enumerate() {
                v.push((*t, if record_literal_consumes_field(func, *dst, fields, i) { Use::Consume } else { Use::Borrow }));
            }
            for t in spreads {
                v.push((*t, Use::Borrow));
            }
            for (k, x) in computed_fields {
                v.push((*k, Use::Borrow));
                v.push((*x, Use::Borrow));
            }
        }
        MakeArray { elements, spreads, elem_ty, .. } => {
            // The array's ELEMENT SLOT decides: a packed-record slot copies each element's payload (the
            // source stays owned); every other slot (boxed `Named`, `AnyVal`, `String`, ...) takes the
            // element's reference over.
            let copies = crate::lower::is_sealed_scalar_repr(elem_ty);
            for t in elements {
                v.push((*t, if copies { Use::Borrow } else { Use::Consume }));
            }
            for (_, t) in spreads {
                v.push((*t, Use::Borrow));
            }
        }
        Index { object, key, .. } => {
            v.push((*object, Use::Borrow));
            v.push((*key, Use::Borrow));
        }
        IndexSet { object, key, value, obj_ty, val_ty, .. } => {
            v.push((*object, Use::Borrow));
            v.push((*key, Use::Borrow));
            let copies = crate::lower::is_sealed_scalar_repr(obj_ty)
                || (matches!(obj_ty, Type::Array(_)) && crate::lower::is_sealed_scalar_array(obj_ty))
                || crate::lower::index_set_source_stays_owned(obj_ty, val_ty);
            v.push((*value, if copies { Use::Borrow } else { Use::Consume }));
        }
        FieldGet { object, .. } => v.push((*object, Use::Borrow)),
        FieldSet { object, value, obj_ty, .. } => {
            v.push((*object, Use::Borrow));
            v.push((*value, if crate::lower::field_set_borrows_value(obj_ty) { Use::Borrow } else { Use::Consume }));
        }
        RangeInBounds { list, first, bound, add, sub, .. } => {
            v.extend([list, first, bound].into_iter().chain(add).chain(sub).map(|&t| (t, Use::Borrow)));
        }
        PrefetchElem { array, index, lookups, .. } => {
            v.push((*array, Use::Borrow));
            v.push((*index, Use::Borrow));
            v.extend(lookups.iter().filter_map(|l| l.map_temp()).map(|map| (map, Use::Borrow)));
        }
        PrefetchChain { nodes, .. } => v.extend(nodes.iter().filter_map(|n| n.temp()).map(|t| (t, Use::Borrow))),
        SealedElemBase { array, index, .. } | SealedArrayFieldGet { array, index, .. } | BoxedArrayFieldGet { array, index, .. } => {
            v.push((*array, Use::Borrow));
            v.push((*index, Use::Borrow));
        }
        EnvCapture { env, .. } => v.push((*env, Use::Borrow)),
        ArrayLenCheck { val, .. } => v.push((*val, Use::Borrow)),
        // The source is only read: `lin_map_copy_except` retains what it copies, and a packed record or a boxed source is
        // first materialised / forced into a transient map that codegen releases after the copy.
        ObjectRest { src, .. } => v.push((*src, Use::Borrow)),
        // A module-level global takes over the reference it is given, mutable or not (codegen is a plain
        // store, never a retain; an immutable `val` exists only in the entry module, whose scope never ends before
        // the program does, so the global's reference is simply never released).
        // (a boxed union is taken whole, shell and payload, as by a cell: an alias box gets the payload reference it lacks
        // first, which the exact verifier models as a `Retain` of its `Acct::Shell`)
        GlobalValSet { value, .. } => v.push((*value, Use::Consume)),
        MakeCell { init, .. } => v.push((*init, Use::Consume)),
        CellGet { cell, .. } => v.push((*cell, Use::Unknown("cell"))),
        CellSet { cell, value, .. } => {
            v.push((*cell, Use::Unknown("cell")));
            v.push((*value, Use::Consume));
        }
        FreeCell { cell, .. } => v.push((*cell, Use::Unknown("cell"))),
        // Hand-placed RC: stripped for the classes this pass takes, so not a use.
        Retain { val, .. } | Release { val, .. } => {
            // not a use of a class (stripped for taken ones), but a read of an alias box / union read
            v.push((*val, Use::Borrow));
        }
        // a retaining clone is an alias of its source (one class); the pass rewrites it to a `Copy` when it takes the class
        CloneBox { dst, src, .. } if is_retain_clone(func, *dst, *src) => {}
        CloneBox { src, .. } => v.push((*src, Use::Unknown("clone box"))),
        // A `*SumNode` (or nullable one) has no shell: codegen's `FreeBoxShell` of it is the temp's end (a
        // `lin_sumnode_release` of a fresh projection, nothing for an identity one), so it is a borrow the pass strips and
        // replaces with the class's own end (#723: a sum value assigned through a `var`).
        FreeBoxShell { val } if func.repr_of(*val).sumnode_sum_ty().is_some() || func.repr_of(*val).nullable_sumnode_sum_ty().is_some() => v.push((*val, Use::Borrow)),
        FreeBoxShell { val } => v.push((*val, Use::Unknown("box shell"))),
        // codegen emits nothing for a guarded release of a value that is not a pointer (a scalar element of a combinator
        // loop): not a use of either operand
        ReleaseIfDistinct { val, .. } if crate::repr::held_as_non_pointer(&func.repr_of(*val), &ty_of(func, *val)) => {}
        // a guarded shell free against a merge of fresh boxes always frees (`fresh_box_merges`): a plain shell free of `val`
        // (a borrow, like `FreeBoxShell`; the pass strips it and ends the class itself) and a pointer comparison with `other`
        FreeBoxShellIfDistinct { val, other } if !is_scalar_temp(func, *other) && is_unconditional_shell_free(func, cx, instr) == Some(*val) => {
            v.push((*val, Use::Borrow));
            v.push((*other, Use::Borrow));
        }
        FreeBoxShellIfDistinct { val, other } | ReleaseIfDistinct { val, other } | ReleaseRawIfDistinct { val, other, .. } => {
            v.push((*val, Use::Unknown("if-distinct")));
            v.push((*other, Use::Unknown("if-distinct")));
        }
        IsType { val, .. } | SumTagEq { val, .. } | HasPattern { val, .. } | MatchesSchema { val, .. } => v.push((*val, Use::Borrow)),
        CopyOut { src, .. } => v.push((*src, Use::Borrow)),
        CopyInto { dest, src, .. } => {
            v.push((*dest, Use::Borrow));
            v.push((*src, Use::Borrow));
        }
        Box { val, .. } => v.push((*val, Use::Unknown("box"))),
        Unbox { val, .. } => v.push((*val, Use::Unknown("unbox"))),
        Panic { msg } => v.push((*msg, Use::Borrow)),
    }
    // every use of an alias box is also a borrow of its payload, so the payload outlives the box
    let extra: Vec<(Temp, Use)> = v.iter().filter_map(|(t, _)| cx.box_parent.get(t).map(|p| (*p, Use::Borrow))).collect();
    v.extend(extra);
    v
}

/// Whether an audited intrinsic may RUN code through an argument of this type: a closure, a stream or iterator (whose
/// stages are closures), a handle, a shared cell or promise (whose callbacks / thunk it may run), or a union with such an
/// arm. An intrinsic mostly runs only what it is handed as a callable: an element it stores or reads (`Push(arr, x)` of
/// an `AnyVal` or a record with a function field) is never called, so a value that merely CONTAINS code is not one
/// ([`can_hold_code`] is the wider test for an unaudited call or store). The exceptions are `Parallel` and `Race`,
/// which run the thunks / promises in their array argument. They need no cover here: a worker runs on deep-copied
/// state and the caller blocks until it finishes, so no container the caller can see changes under it.
pub(crate) fn intrinsic_arg_runs_code(ty: &Type) -> bool {
    match ty {
        Type::Function { .. } | Type::Stream(_) | Type::Iterator(_) | Type::Opaque(..) | Type::Shared(_) | Type::Promise(_) => true,
        Type::Union(es) => es.iter().any(intrinsic_arg_runs_code),
        _ => false,
    }
}

/// Whether a value of this type can reach code to run: a function, stream, iterator or handle, anything
/// boxed or unresolved (`AnyVal`, a union with such an arm, a generic), or a container of those (an array
/// of closures, a record with a function field, a server config with a handler, a nullable inner).
pub(crate) fn can_hold_code(ty: &Type) -> bool {
    match ty {
        Type::Function { .. } | Type::Stream(_) | Type::Iterator(_) | Type::Shared(_) | Type::Promise(_) | Type::Opaque(..) | Type::Named(_) | Type::TypeVar(_) => true,
        Type::Array(e) => can_hold_code(e),
        Type::FixedArray(es) | Type::Union(es) => es.iter().any(can_hold_code),
        Type::Object { fields, .. } => fields.values().any(can_hold_code),
        Type::Map { value, .. } => can_hold_code(value),
        _ => matches!(lin_check::classify::classify(ty), lin_check::classify::TypeClass::Boxed(_)),
    }
}

/// Is every argument a scalar or a string (neither is a `TaggedVal` box, and a string has no boxed children to point into)?
/// A temp with no recorded type is not known to be one.
pub(crate) fn all_args_scalar_or_str(types: &HashMap<Temp, Type>, args: &[Temp]) -> bool {
    args.iter().all(|a| {
        types.get(a).is_some_and(|ty| {
            matches!(
                lin_check::classify::classify(ty),
                lin_check::classify::TypeClass::Scalar | lin_check::classify::TypeClass::Heap(lin_check::classify::HeapKind::Str)
            )
        })
    })
}

/// Runtime symbols audited in `lin-runtime` to only READ their (scalar / string) arguments: they free nothing, store
/// nothing and run no code. Deliberately an allowlist: a symbol that consumes its argument (`lin_strbuf_push_owned`,
/// `lin_strbuf_finish`) or acts on a raw handle passed as an integer (`lin_ffi_poke_*`, `lin_ffi_free`) takes only
/// scalars and strings too, and still mutates or frees.
const LEAF_RUNTIME_SYMBOLS: &[&str] = &[
    "lin_value_field_settled",
    "lin_to_int32",
    "lin_to_float64",
    "lin_to_float32",
    "lin_to_uint8",
    "lin_to_int8",
    "lin_to_uint16",
    "lin_to_int16",
    "lin_to_uint32",
    "lin_to_int64",
    "lin_to_uint64",
    "lin_narrow_uint8",
    "lin_narrow_int8",
    "lin_narrow_uint16",
    "lin_narrow_int16",
    "lin_narrow_uint32",
    "lin_narrow_int32",
    "lin_narrow_uint64",
    "lin_parse_int32",
    "lin_parse_int64",
    "lin_parse_uint8",
    "lin_parse_uint16",
    "lin_parse_uint32",
    "lin_parse_uint64",
    "lin_parse_float32",
    "lin_parse_float64",
    "lin_parse_int32_range",
    "lin_parse_int64_range",
    "lin_parse_uint8_range",
    "lin_parse_uint16_range",
    "lin_parse_uint32_range",
    "lin_parse_uint64_range",
    "lin_parse_float32_range",
    "lin_parse_float64_range",
    "lin_pair_try_parse_int32_range",
    "lin_pair_try_parse_int64_range",
    "lin_pair_try_parse_uint8_range",
    "lin_pair_try_parse_uint16_range",
    "lin_pair_try_parse_uint32_range",
    "lin_pair_try_parse_uint64_range",
    "lin_pair_try_parse_float32_range",
    "lin_pair_try_parse_float64_range",
    "lin_string_byte_at",
    "lin_string_byte_length",
    "lin_string_char_at",
    "lin_string_char_code",
    "lin_string_ascii_code",
    "lin_string_ascii_char",
    "lin_string_ascii_covers",
    "lin_string_ends_with",
    "lin_string_field",
    "lin_string_field_count",
    "lin_pair_try_parse_int32_field",
    "lin_pair_try_parse_int64_field",
    "lin_pair_try_parse_uint8_field",
    "lin_pair_try_parse_uint16_field",
    "lin_pair_try_parse_uint32_field",
    "lin_pair_try_parse_uint64_field",
    "lin_pair_try_parse_float32_field",
    "lin_pair_try_parse_float64_field",
    "lin_parse_int32_field",
    "lin_parse_int64_field",
    "lin_parse_uint8_field",
    "lin_parse_uint16_field",
    "lin_parse_uint32_field",
    "lin_parse_uint64_field",
    "lin_parse_float32_field",
    "lin_parse_float64_field",
    "lin_string_find_byte",
    "lin_string_index_of",
    "lin_string_last_index_of",
    "lin_string_length",
    "lin_string_starts_with",
];

/// A call of an audited read-only runtime symbol that cannot change what a borrowed view points at: one of
/// [`LEAF_RUNTIME_SYMBOLS`] on scalar / string arguments, so that it is handed no such thing and no code to run, or
/// one of [`READ_ONLY_OPERATORS`].
pub(crate) fn leaf_runtime_call(types: &HashMap<Temp, Type>, instr: &Instruction) -> bool {
    match instr {
        Instruction::Call { callee: CallTarget::Named(n), args, .. } => {
            // Takes a reference to the map in its box, or builds one, and reading an entry of a map
            // changes nothing that exists.
            n == "lin_map_or_null" || n == crate::map_reuse::MAP_PLAIN || crate::lower::is_map_entry_read(n) || READ_ONLY_OPERATORS.contains(&n.as_str()) || (LEAF_RUNTIME_SYMBOLS.contains(&n.as_str()) && all_args_scalar_or_str(types, args))
        }
        _ => false,
    }
}

/// A runtime symbol audited to only read its arguments, taking its own reference to whatever it keeps
/// in its result ([`RUNTIME_BORROWS_UNION_ARGS`], [`LEAF_RUNTIME_SYMBOLS`]).
pub(crate) fn runtime_symbol_borrows_args(name: &str) -> bool {
    RUNTIME_BORROWS_UNION_ARGS.contains(&name) || READ_ONLY_OPERATORS.contains(&name) || LEAF_RUNTIME_SYMBOLS.contains(&name)
}

/// The container a store writes into, when storing is all the instruction does. Such a write runs no
/// user code and replaces nothing but a slot of that container, so where it is the only container stored
/// into, a view of that container itself needs no reference of its own across the write: whatever holds
/// the container is held for as long as the view. (A view of what holds it is pinned as across any other
/// write.)
pub(crate) fn written_container(instr: &Instruction) -> Option<Temp> {
    match instr {
        Instruction::IndexSet { object, .. } | Instruction::FieldSet { object, .. } => Some(*object),
        Instruction::CallIntrinsic { intrinsic, args, .. } => intrinsic_conventions(intrinsic)
            .filter(|c| c.params.first() == Some(&Convention::Inout))
            .and_then(|_| args.first().copied()),
        _ => None,
    }
}

/// Whether an instruction may mutate or free what a borrowed view points into.
pub(crate) fn clobbers(types: &HashMap<Temp, Type>, instr: &Instruction) -> bool {
    use Instruction::*;
    match instr {
        // A runtime intrinsic that only reads all of its operands (a length, a comparison, a string
        // test) cannot mutate or free what a view points into; anything that stores, mutates in place
        // or is not audited might.
        // Some intrinsics run user closures (`for`/`find`/`some`/`every`/`while` over a stream, `withLock`,
        // `retry`, `serve`, a stream `map`/`drain`/`collect`, ...) while all their parameters are
        // `Borrow`, and a closure can write through any alias. So an intrinsic is pure only when no
        // argument can hold code: a function, stream, iterator, handle or boxed (`AnyVal`/union/generic)
        // argument makes it a clobber.
        // Writing a value out as text reads all of it and calls nothing it holds.
        CallIntrinsic { intrinsic: Intrinsic::ToString | Intrinsic::ToJson, .. } => false,
        CallIntrinsic { intrinsic, args, .. } => {
            let may_run_code = args.iter().any(|a| types.get(a).is_some_and(can_hold_code));
            may_run_code
                || match intrinsic_conventions(intrinsic) {
                    Some(c) => !(c.params.iter().all(|p| *p == Convention::Borrow) && c.vararg.is_none_or(|v| v == Convention::Borrow)),
                    None => true,
                }
        }
        Call { .. } => !leaf_runtime_call(types, instr),
        IndexSet { .. } | FieldSet { .. } | CellSet { .. } | GlobalValSet { .. } => true,
        _ => false,
    }
}

/// Whether `func` is a generated `{module_key}_{name}__valref` wrapper, whose `Return` hands back a BORROWED
/// reference to its module global (see `lower::emit_global_val_wrappers`): the caller holds nothing to release.
pub(crate) fn returns_borrowed(func: &LinFunction) -> bool {
    func.name.as_deref().is_some_and(crate::lower::is_borrowed_val_wrapper)
}

fn successors(term: &Terminator) -> Vec<BlockId> {
    let v = match term {
        Terminator::Jump(b) => vec![*b],
        Terminator::CondJump { then_block, else_block, .. } => vec![*then_block, *else_block],
        Terminator::Switch { cases, default, .. } => {
            let mut v: Vec<BlockId> = cases.iter().map(|(_, b)| *b).collect();
            v.push(*default);
            v
        }
        Terminator::Return(_) | Terminator::TailCall { .. } | Terminator::Unreachable => vec![],
    };
    let mut seen = HashSet::new();
    v.into_iter().filter(|b| seen.insert(*b)).collect()
}

// ---- bit sets ----------------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
struct Bits(Vec<u64>);
impl Bits {
    fn new(n: usize) -> Self {
        Bits(vec![0; n.div_ceil(64).max(1)])
    }
    fn set(&mut self, i: usize) {
        self.0[i / 64] |= 1 << (i % 64);
    }
    fn clear(&mut self, i: usize) {
        self.0[i / 64] &= !(1 << (i % 64));
    }
    fn get(&self, i: usize) -> bool {
        self.0[i / 64] & (1 << (i % 64)) != 0
    }
    fn or(&mut self, o: &Bits) {
        for (a, b) in self.0.iter_mut().zip(&o.0) {
            *a |= *b;
        }
    }
    fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().enumerate().flat_map(|(w, &x)| (0..64usize).filter(move |b| x & (1u64 << b) != 0).map(move |b| w * 64 + b))
    }
}

// ---- classes -----------------------------------------------------------------------------------

struct Uf {
    parent: HashMap<Temp, Temp>,
}
impl Uf {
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
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            self.parent.insert(rb, ra);
        }
    }
}

struct Class {
    bad: Option<&'static str>,
    ndefs: u32,
    def: Option<Def>,
    /// For a view: the class it borrows from.
    parent: Option<usize>,
    /// For a `Phi`: the classes of its incoming temps.
    incomings: Vec<usize>,
    /// A view that must pin its own reference (its live range crosses a clobber).
    pinned: bool,
    /// A temp of the class that is defined at the class's definition point.
    rep: Option<Temp>,
    /// For a `Root` read: the module slot it was read from.
    root_slot: Option<usize>,
    /// A boxed union (`TaggedVal*`): two tokens, the 16-byte shell and the payload reference.
    is_union: bool,
    /// For an alias box: the class of the payload it borrows.
    payload: Option<usize>,
    /// A `CloneBox` that is only read (see `Cx::clone_views`): a view that keeps its clone only when pinned.
    clone_view: bool,
    /// A union read out of a cell (`CellGet`): a borrowed view of the cell's own box, valid until the cell is assigned or freed.
    cell_view: bool,
}

impl Class {
    fn ok(&self) -> bool {
        self.bad.is_none()
    }
    /// Does the function hold a reference to this class while it is live?
    fn token(&self) -> bool {
        match self.def {
            Some(Def::Owned) | Some(Def::Phi) | Some(Def::RetainAtDef) | Some(Def::AliasBox) => true,
            Some(Def::View(_)) | Some(Def::Root) => self.pinned,
            _ => false,
        }
    }
    /// The definition takes a reference right after the read.
    fn pin_at_def(&self) -> bool {
        matches!(self.def, Some(Def::RetainAtDef)) || ((self.parent.is_some() || matches!(self.def, Some(Def::Root))) && self.pinned && !self.clone_view)
    }
    fn immortal(&self) -> bool {
        matches!(self.def, Some(Def::Immortal))
    }
    /// A union class that holds the shell but no payload reference.
    fn alias_box(&self) -> bool {
        self.is_union && matches!(self.def, Some(Def::AliasBox))
    }
}

/// What one instruction (or terminator) does to the taken classes.
#[derive(Default, Clone)]
struct Eff {
    /// (class, number of consuming uses, a temp of that class named by the use)
    cons: Vec<(usize, u32, Temp)>,
    /// (class, count, temp) of boxed unions whose PAYLOAD reference is taken while the shell stays
    consp: Vec<(usize, u32, Temp)>,
    /// classes read (borrowed) or kept alive by this instruction
    borrow: Vec<(usize, Temp)>,
    /// classes defined here
    defs: Vec<(usize, Temp)>,
}

impl Eff {
    fn used(&self) -> impl Iterator<Item = usize> + '_ {
        self.cons.iter().map(|(c, _, _)| *c).chain(self.consp.iter().map(|(c, _, _)| *c)).chain(self.borrow.iter().map(|(c, _)| *c))
    }
}

/// Returns one line per class the pass could not take (function, type, reason; see [`untaken_line`]): empty when every
/// class was taken. With no other source of RC such a class is unmanaged, so [`run`] makes it an internal compiler error.
pub(crate) fn run_fn(func: &mut LinFunction, stats: &mut Stats, arity: &Env, writes: &crate::rc_elide::Writes) -> Vec<String> {
    let cx = &build_cx(func, arity, writes);
    if func.blocks.is_empty() {
        return Vec::new();
    }
    if box_audit_on() {
        box_audit(func, &mut stats.boxes);
        union_audit(func, &mut stats.boxes);
    }
    // A self tail call is a back edge into the parameter slots (codegen's TCO). Its protocol, which the
    // pass relies on: the entry values of the parameters are borrowed; every `TailCall` argument is stored
    // into its slot, which from then on OWNS it, and the slot's previous loop-owned value is released
    // unless a new argument aliases it (an argument listed in `fresh` is exempt from that guard). So a
    // tail argument is a CONSUME, except an argument that is just its own parameter passed through
    // unchanged (the slot keeps what it has); every consumed argument carries its own +1 and is marked
    // `fresh`, so the old value is always dropped.
    // ---- classes ----
    let mut uf = Uf { parent: HashMap::new() };
    for b in &func.blocks {
        for i in &b.instructions {
            match i {
                Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => uf.union(*dst, *src),
                Instruction::CloneBox { dst, src, .. } if is_retain_clone(func, *dst, *src) => uf.union(*dst, *src),
                Instruction::Coerce { dst, src, from_ty, to_ty }
                    if cx.plans.is_alias_coerce(func, dst, *src, from_ty, to_ty)
                        || (cx.plans.kind(dst, from_ty, to_ty).is_none() && is_union(func, *dst) && is_union(func, *src))
                        || crate::rc_exact::boxed_flat_union_crossing(func, *dst, *src, from_ty, to_ty) =>
                {
                    uf.union(*dst, *src)
                }
                _ => {}
            }
        }
    }
    // A cell pointer carries the type of the value it holds, but it is not a value of that type
    let cell_temps: HashSet<Temp> = func
        .blocks
        .iter()
        .flat_map(|b| b.instructions.iter())
        .filter_map(|i| match i {
            Instruction::MakeCell { dst, .. } => Some(*dst),
            Instruction::CellGet { cell, .. } | Instruction::CellSet { cell, .. } | Instruction::FreeCell { cell, .. } => Some(*cell),
            _ => None,
        })
        .collect();
    // A temp nothing defines (its definition was rewritten away, e.g. a self call turned into a `TailCall`, or a generic
    // function `val f = id` whose value is never materialised, only its specialisations) is not a value: it would be a
    // class with no definition, and holds nothing to count.
    let mut named: HashSet<Temp> = func.params.iter().map(|(t, _)| *t).collect();
    for b in &func.blocks {
        for i in &b.instructions {
            named.extend(crate::liveness::instr_use_def(i).1);
        }
    }
    let mut rc_temps: Vec<Temp> = func.temp_types.keys().copied().filter(|t| named.contains(t) && is_class_temp(func, *t) && !cell_temps.contains(t)).collect();
    // A `null` literal flowing straight into a phi of a managed class is a null pointer: a class of its own that is immortal
    // (the runtime's clone / release / shell free of a null box are no-ops), so the phi is not left to the lowerer for it.
    let mut null_defs: HashMap<Temp, usize> = HashMap::new();
    for i in func.blocks.iter().flat_map(|b| b.instructions.iter()) {
        for d in crate::liveness::instr_use_def(i).1 {
            *null_defs.entry(d).or_insert(0) += 1;
        }
    }
    let null_consts = null_temps(func, &null_defs);
    let mut null_phi_incomings: Vec<Temp> = Vec::new();
    for i in func.blocks.iter().flat_map(|b| b.instructions.iter()) {
        if let Instruction::Phi { dst, incomings, .. } = i {
            if is_class_temp(func, *dst) && !cell_temps.contains(dst) && !func.repr_of(*dst).is_flat_nullable() {
                null_phi_incomings.extend(incomings.iter().map(|(t, _)| *t).filter(|t| null_consts.contains(t) && !is_class_temp(func, *t)));
            }
        }
    }
    // ... and the same for one passed straight to a managed parameter slot of a self tail call (`f(..., null, ...)`)
    for b in &func.blocks {
        if let Terminator::TailCall { args, .. } = &b.terminator {
            for (a, (p, _)) in args.iter().zip(func.user_params()) {
                if null_consts.contains(a) && !is_class_temp(func, *a) && is_class_temp(func, *p) && !cell_temps.contains(p) && !func.repr_of(*p).is_flat_nullable() {
                    null_phi_incomings.push(*a);
                }
            }
        }
    }
    rc_temps.extend(null_phi_incomings);
    rc_temps.sort_unstable_by_key(|t| t.0);
    rc_temps.dedup();
    if rc_temps.is_empty() {
        return Vec::new();
    }
    let mut cls_of: HashMap<Temp, usize> = HashMap::new();
    let mut root_id: HashMap<Temp, usize> = HashMap::new();
    for &t in &rc_temps {
        let r = uf.find(t);
        let next = root_id.len();
        let id = *root_id.entry(r).or_insert(next);
        cls_of.insert(t, id);
    }
    let n = root_id.len();
    let mut classes: Vec<Class> = (0..n)
        .map(|_| Class { bad: None, ndefs: 0, def: None, parent: None, incomings: vec![], pinned: false, rep: None, root_slot: None, is_union: false, payload: None, clone_view: false, cell_view: false })
        .collect();
    for &t in &rc_temps {
        if is_union(func, t) {
            classes[cls_of[&t]].is_union = true;
        }
    }
    let cls = |t: Temp| cls_of.get(&t).copied();

    fn mark(c: &mut Class, why: &'static str) {
        if c.bad.is_none() {
            c.bad = Some(why);
        }
    }

    for (t, _) in &func.params {
        if let Some(c) = cls(*t) {
            classes[c].ndefs += 1;
            classes[c].def = Some(Def::Stable);
            classes[c].rep = Some(*t);
        }
    }
    for b in &func.blocks {
        for i in &b.instructions {
            for (t, d) in defs_of(func, i, cx) {
                let Some(c) = cls(t) else { continue };
                match d {
                    Def::Alias => {}
                    Def::Unknown(why) => {
                        if why_on() && classes[c].is_union && classes[c].bad.is_none() {
                            let d = format!("{i:?}");
                            let head: String = d.chars().take_while(|c| c.is_alphanumeric()).collect();
                            let extra = match i {
                                Instruction::Call { callee: CallTarget::Named(n), .. } => format!(" {n}"),
                                Instruction::Call { callee: CallTarget::Direct(g), .. } => format!(" direct#{}", g.0),
                                Instruction::Call { callee: CallTarget::Indirect(_), .. } => " indirect".to_string(),
                                Instruction::CallIntrinsic { intrinsic, .. } => format!(" {intrinsic:?}"),
                                Instruction::Coerce { src, from_ty, to_ty, .. } => format!(
                                    " {:?} {:?} {} -> {}",
                                    conv::plan(from_ty, to_ty),
                                    conv::repr_conversions(&func.repr_of(*src), from_ty, to_ty).first(),
                                    format!("{from_ty:?}").chars().take(60).collect::<String>(),
                                    format!("{to_ty:?}").chars().take(60).collect::<String>()
                                ),
                                _ => String::new(),
                            };
                            eprintln!("[rc-why] def {why} :: {head}{extra} fn={}", func.name.as_deref().unwrap_or("?"));
                        }
                        mark(&mut classes[c], why)
                    }
                    d => {
                        classes[c].ndefs += 1;
                        classes[c].def = Some(d);
                        classes[c].rep = Some(t);
                        if let (Def::Root, Instruction::GlobalValGet { slot, .. }) = (d, i) {
                            classes[c].root_slot = Some(*slot);
                        }
                        if matches!(i, Instruction::CellGet { .. } | Instruction::GlobalValGet { immutable: false, .. }) && classes[c].is_union {
                            classes[c].cell_view = true;
                        }
                        if matches!(i, Instruction::CloneBox { .. }) && classes[c].is_union && matches!(d, Def::View(_)) {
                            classes[c].clone_view = true;
                        }
                        if d == Def::AliasBox {
                            classes[c].payload = cx.ubox_payload.get(&t).and_then(|p| cls(*p));
                            if classes[c].payload.is_none() {
                                mark(&mut classes[c], "alias box without a payload class");
                            }
                        }
                        if let Def::View(p) = d {
                            match cls(p) {
                                Some(pc) if pc != c => classes[c].parent = Some(pc),
                                // a shell-freed unbox hands the payload's reference to its alias: a pin would leak it
                                _ if matches!(i, Instruction::Coerce { src, .. } if cx.is_shelled(*src)) => mark(&mut classes[c], "unbox of an unmanaged shell-freed box"),
                                _ => classes[c].def = Some(Def::RetainAtDef),
                            }
                        }
                    }
                }
            }
            // A borrowed read whose result is a pointer the pass does not manage (a boxed union
            // element, say) points into its container: the container must outlive it, and only the
            // lowerer's scope-exit release knows how long that is.
            let fresh_union_result = crate::liveness::instr_use_def(i).1.iter().any(|d| is_union(func, *d)) && matches!(defs_of(func, i, cx).first(), Some((_, Def::Owned | Def::Phi | Def::Stable | Def::Alias | Def::AliasBox)));
            let borrowed_from: Vec<Temp> = if fresh_union_result { vec![] } else { match i {
                Instruction::Index { dst, .. } | Instruction::FieldGet { dst, .. } | Instruction::SealedArrayFieldGet { dst, .. } | Instruction::BoxedArrayFieldGet { dst, .. }
                    if cx.box_parent.contains_key(dst) =>
                {
                    vec![]
                }
                // a `Scalar | Null` read held as the flat `{ i1, i64 }` copies the scalar out: it points into nothing
                Instruction::Index { dst, .. } | Instruction::FieldGet { dst, .. } | Instruction::SealedArrayFieldGet { dst, .. } | Instruction::BoxedArrayFieldGet { dst, .. }
                    if matches!(func.repr_of(*dst), crate::repr::Repr::FlatScalar(_) | crate::repr::Repr::FlatNullable { .. }) =>
                {
                    vec![]
                }
                // a fresh read (`tagged_open_object_field_read`, `sum_read_out_of_tagged_slot`) points into nothing
                Instruction::FieldGet { obj_ty, result_ty, field, .. } if crate::rc_exact::tagged_open_object_field_read(obj_ty, field, result_ty) || sum_read_out_of_tagged_slot(result_ty, obj_ty, field) => vec![],
                Instruction::SealedArrayFieldGet { arr_ty, result_ty, field, .. } | Instruction::BoxedArrayFieldGet { arr_ty, result_ty, field, .. } if sum_read_out_of_tagged_slot(result_ty, arr_ty, field) => vec![],
                Instruction::Index { object, result_ty, .. } | Instruction::FieldGet { object, result_ty, .. } if !managed_ty(result_ty) && !is_value_ty(result_ty) => vec![*object],
                Instruction::SealedArrayFieldGet { array, result_ty, .. } | Instruction::BoxedArrayFieldGet { array, result_ty, .. } if !managed_ty(result_ty) && !is_value_ty(result_ty) => vec![*array],
                Instruction::CallIntrinsic { args, ret_ty, .. }
                    if !managed_ty(ret_ty) && !is_value_ty(ret_ty) =>
                {
                    args.clone()
                }
                _ => vec![],
            } };
            for t in borrowed_from {
                if let Some(c) = cls(t) {
                    if why_on() && classes[c].bad.is_none() {
                        eprintln!("[rc-why] container fn={} :: {}", func.name.as_deref().unwrap_or("?"), format!("{i:?}").chars().take(260).collect::<String>());
                    }
                    mark(&mut classes[c], "container of an unmanaged borrowed read");
                }
            }
            if let Instruction::Phi { dst, incomings, .. } = i {
                if let Some(c) = cls(*dst) {
                    for (t, _) in incomings {
                        match cls(*t) {
                            Some(ic) => classes[c].incomings.push(ic),
                            None => {
                                if why_on() {
                                    let def = func.blocks.iter().flat_map(|b| b.instructions.iter()).find(|x| crate::liveness::instr_use_def(x).1.contains(t)).map(|x| format!("{x:?}").chars().take(160).collect::<String>()).unwrap_or_else(|| "param/none".into());
                                    eprintln!("[rc-why] phi-nonclass fn={} dst_ty={:?} inc_ty={:?} def={}", func.name.as_deref().unwrap_or("?"), func.temp_types.get(dst).map(|t| format!("{t:?}").chars().take(60).collect::<String>()), func.temp_types.get(t).map(|t| format!("{t:?}").chars().take(60).collect::<String>()), def);
                                }
                                mark(&mut classes[c], "phi of a non-class value")
                            }
                        }
                    }
                }
            }
            for (t, u) in uses_of(func, i, cx) {
                if let (Some(c), Use::Unknown(why)) = (cls(t), u) {
                    if why_on() && (classes[c].is_union || why_all()) && classes[c].bad.is_none() {
                        let d = format!("{i:?}");
                        let head: String = d.chars().take_while(|c| c.is_alphanumeric()).collect();
                        let extra = match i {
                            Instruction::Call { callee: CallTarget::Named(n), .. } => format!(" {n}"),
                            Instruction::CallIntrinsic { intrinsic, .. } => format!(" {intrinsic:?}").chars().take_while(|c| *c != ' ' || true).take(30).collect::<String>(),
                            _ => String::new(),
                        };
                        let extra = match i {
                            Instruction::Coerce { from_ty, to_ty, .. } => format!(" {:?} {} -> {}", conv::convert(from_ty, to_ty).map(|p| (p.kind, p.result)), format!("{from_ty:?}").chars().take(70).collect::<String>(), format!("{to_ty:?}").chars().take(70).collect::<String>()),
                            _ => extra,
                        };
                        eprintln!("[rc-why] use {why} :: {head}{extra} fn={}", func.name.as_deref().unwrap_or("?"));
                    }
                    mark(&mut classes[c], why);
                }
            }
        }
        match &b.terminator {
            Terminator::CondJump { cond: t, .. } | Terminator::Switch { val: t, .. } => {
                if let Some(c) = cls(*t) {
                    mark(&mut classes[c], "branch operand");
                }
            }
            _ => {}
        }
    }
    let constants = crate::rc_exact::constant_strings(func);
    for c in classes.iter_mut() {
        if c.rep.is_some_and(|t| constants.contains(&t)) {
            c.def = Some(Def::Immortal);
        }
    }
    // A cell view is never pinned: it is valid only while the cell is neither assigned nor freed, and the scope-exit `FreeCell`
    // is not a use of it. A CONSUME of it (a return, a phi edge, a store, a capture, a tail argument) would take its clone
    // after that `FreeCell`, so the class stays with the lowerer, which clones at the read. Borrowing uses happen in the
    // lowerer's own order, before the free.
    let mut consumed: Vec<usize> = Vec::new();
    for b in &func.blocks {
        for i in &b.instructions {
            for (t, u) in uses_of(func, i, cx) {
                if matches!(u, Use::Consume | Use::ConsumeP) {
                    consumed.extend(cls(t));
                }
            }
        }
        match &b.terminator {
            // a borrowed `__valref` wrapper hands its global back without a reference: not a consume
            Terminator::Return(Some(t)) if !returns_borrowed(func) => consumed.extend(cls(*t)),
            Terminator::TailCall { args, .. } => consumed.extend(args.iter().filter_map(|a| cls(*a))),
            _ => {}
        }
    }
    for c in 0..n {
        // a phi takes one reference from each incoming edge: a consume of every incoming class
        if classes[c].def == Some(Def::Phi) {
            consumed.extend(classes[c].incomings.iter().copied());
        }
    }
    for c in consumed {
        if classes[c].cell_view {
            mark(&mut classes[c], "cell read that is consumed");
        }
    }
    for (ci, c) in classes.iter_mut().enumerate() {
        if c.ndefs != 1 {
            if why_on() && c.bad.is_none() {
                let mem: Vec<String> = cls_of.iter().filter(|(_, x)| **x == ci).map(|(t, _)| format!("t{}:{}", t.0, format!("{:?}", func.temp_types.get(t)).chars().take(50).collect::<String>())).collect();
                eprintln!("[rc-why] multidef fn={} ndefs={} members={:?}", func.name.as_deref().unwrap_or("?"), c.ndefs, mem);
            }
            mark(c, "not single-def");
        }
    }
    // What a chain of field reads joins with `null` is a view, like the field it is read from.
    for (dst, parent) in borrowed_chain_links(func, writes, &cx.plans) {
        let (Some(c), Some(incomings)) = (cls(dst), chain_incomings(func, dst)) else { continue };
        let mut of = BTreeSet::new();
        let viewed = incomings.iter().all(|t| match (cls(*t), t == &parent) {
            (Some(i), true) => {
                // (a box of the read takes no reference to it: the read is what is viewed)
                let i = match classes[i].def {
                    Some(Def::AliasBox) => classes[i].payload.filter(|_| classes[i].ok()).unwrap_or(i),
                    _ => i,
                };
                classes[i].ok() && matches!(classes[i].def, Some(Def::View(_))) && {
                    of.extend(classes[i].parent);
                    true
                }
            }
            // (a `null` boxed as a union is the null pointer)
            (i, false) => i.is_none_or(|i| classes[i].immortal()) || boxed_null(func, *t),
            (None, true) => false,
        });
        if viewed && of.len() == 1 && classes[c].ok() && classes[c].def == Some(Def::Phi) {
            let parent = of.into_iter().next().expect("one parent");
            classes[c].def = Some(Def::View(incomings[0]));
            classes[c].parent = Some(parent);
        }
    }
    if let Some(k) = knobs().classes {
        for (i, c) in classes.iter_mut().enumerate() {
            if i >= k {
                mark(c, "limit");
            }
        }
    }
    if knobs().force_untaken.as_ref().is_some_and(|w| func.name.as_deref().unwrap_or("").contains(w.as_str())) {
        for c in classes.iter_mut() {
            mark(c, "forced by LIN_RC_INSERT_FORCE_UNTAKEN");
        }
    }
    // (diagnostics only) the reason each class was ineligible on its own, before propagation
    let own_bad: Vec<Option<&'static str>> = if knobs().stats { classes.iter().map(|c| c.bad).collect() } else { Vec::new() };
    // Propagate ineligibility across phi and view links until stable.
    loop {
        let mut changed = false;
        for c in 0..n {
            if classes[c].def == Some(Def::Phi) {
                let incs = classes[c].incomings.clone();
                let any_bad = classes[c].bad.is_some() || incs.iter().any(|&i| classes[i].bad.is_some());
                if any_bad {
                    for x in std::iter::once(c).chain(incs) {
                        if classes[x].bad.is_none() {
                            classes[x].bad = Some("phi-linked");
                            changed = true;
                        }
                    }
                }
            }
            if let Some(p) = classes[c].payload {
                // an alias box and its payload are taken together: the payload's count is only right if the pass
                // also ends the box, and the box only stays valid if the pass keeps the payload
                if classes[c].bad.is_some() != classes[p].bad.is_some() {
                    for x in [c, p] {
                        if classes[x].bad.is_none() {
                            classes[x].bad = Some("alias-box-linked");
                            changed = true;
                        }
                    }
                }
            }
            if let Some(p) = classes[c].parent {
                if classes[c].bad.is_some() != classes[p].bad.is_some() {
                    for x in [c, p] {
                        if classes[x].bad.is_none() {
                            classes[x].bad = Some("view-linked");
                            changed = true;
                        }
                    }
                }
            }
        }
        // A union read accepted as an instant use because its unbox is modelled: if the unbox's result class
        // is NOT taken after all (it escapes to something the pass leaves to the lowerer), the alias outlives
        // the container's last use, so the container is not taken either.
        for b in &func.blocks {
            for i in &b.instructions {
                if let Instruction::Coerce { dst, src, from_ty, to_ty } = i {
                    if matches!(cx.plans.kind(dst, from_ty, to_ty), Some(conv::ConvKind::Unbox)) && managed_ty(to_ty) {
                        if let (Some(dc), Some(pc)) = (cls(*dst), cx.box_parent.get(src).and_then(|p| cls(*p))) {
                            if classes[dc].bad.is_some() && classes[pc].bad.is_none() {
                                classes[pc].bad = Some("unbox alias of a read is not taken");
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
        // The same for a union class this pass would release at the last use of a BORROWED result read out of it (an
        // unbox, a borrowing intrinsic): an alias of its payload that the lowerer frees on its own schedule (its class
        // is not taken, so the pass does not pin it) may be used after that release, so the box stays with the lowerer.
        for b in &func.blocks {
            for i in &b.instructions {
                let aliased_bad = defs_of(func, i, cx).iter().any(|(t, d)| *d == Def::RetainAtDef && cls(*t).is_some_and(|c| classes[c].bad.is_some()));
                if !aliased_bad {
                    continue;
                }
                for (u, _) in uses_of(func, i, cx) {
                    if let Some(sc) = cls(u) {
                        if classes[sc].is_union && classes[sc].bad.is_none() {
                            classes[sc].bad = Some("borrowed read of a union is not taken");
                            changed = true;
                        }
                    }
                }
            }
        }
        // A tail call stores an argument into a parameter slot, and codegen's back edge treats a slot either
        // exactly (the pass's protocol, `tco_exact_slots`) or by its own alias heuristics: the slot's parameter
        // class and the class of the argument it receives must be taken together or not at all.
        for b in &func.blocks {
            if let Terminator::TailCall { args, .. } = &b.terminator {
                for (i, a) in args.iter().enumerate() {
                    let (Some(pc), ac) = (func.user_params().get(i).and_then(|(p, _)| cls(*p)), cls(*a)) else { continue };
                    if Some(pc) == ac || ac.is_some_and(|c| classes[c].immortal()) {
                        continue;
                    }
                    let a_ok = ac.is_some_and(|c| classes[c].ok());
                    if classes[pc].ok() != a_ok {
                        for x in std::iter::once(pc).chain(ac) {
                            if classes[x].bad.is_none() {
                                classes[x].bad = Some("tail-call slot coupling");
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    stats.classes += n;
    let untaken: Vec<String> = classes
        .iter()
        .filter_map(|c| c.bad.filter(|why| *why != "limit").map(|why| untaken_line(func, why, c.rep.and_then(|r| func.temp_types.get(&r)))))
        .collect();
    for c in &classes {
        if why_on() {
            // which classes the pass leaves to the lowerer, and why: the array ones with
            // `LIN_RC_INSERT_WHY=1`, every one with `LIN_RC_INSERT_WHY=bad`
            if let (Some(why), Some(ty)) = (c.bad, c.rep.and_then(|r| func.temp_types.get(&r))) {
                if why_bad_all() || matches!(ty, Type::Array(_) | Type::FixedArray(_)) {
                    eprintln!("[rc-bad] {} :: {} :: {}", func.name.as_deref().unwrap_or("?"), why, format!("{ty:?}").chars().take(70).collect::<String>());
                }
            }
        }
        if c.is_union {
            stats.union_classes += 1;
            if c.bad.is_none() {
                stats.union_taken += 1;
            }
        }
        match c.bad {
            Some(why) => *stats.reasons.entry(why.to_string()).or_insert(0) += 1,
            None => stats.taken += 1,
        }
    }
    // a class made ineligible only by a link: name the root reasons of its phi-connected group
    if knobs().stats {
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
        for c in 0..n {
            if classes[c].def == Some(Def::Phi) {
                for &i in &classes[c].incomings {
                    adj[c].push(i);
                    adj[i].push(c);
                }
            }
        }
        for c in 0..n {
            if own_bad[c].is_none() && classes[c].bad == Some("phi-linked") {
                let (mut seen, mut stack, mut roots) = (HashSet::new(), vec![c], BTreeSet::new());
                while let Some(x) = stack.pop() {
                    if !seen.insert(x) {
                        continue;
                    }
                    if let Some(r) = own_bad[x] {
                        roots.insert(r);
                    }
                    stack.extend(adj[x].iter().copied());
                }
                *stats.reasons.entry(format!("phi-root: {}", roots.into_iter().collect::<Vec<_>>().join(" + "))).or_insert(0) += 1;
            }
        }
    }
    if classes.iter().all(|c| !c.ok()) {
        return untaken;
    }
    let taken = |t: Temp| cls(t).map(|c| classes[c].ok()).unwrap_or(false);

    // ---- split edges that carry a taken phi operand out of a multi-successor block ----
    {
        let mut next_block = func.blocks.iter().map(|b| b.id.0).max().unwrap_or(0) + 1;
        let mut new_blocks: Vec<BasicBlock> = Vec::new();
        let ids: Vec<BlockId> = func.blocks.iter().map(|b| b.id).collect();
        for pid in ids {
            // Decide by terminator kind, not by the number of DISTINCT successors: a `CondJump`/`Switch`
            // whose arms all go to one block dedups to a single successor but is still not a `Jump`, and
            // only a `Jump` carries its phi operands as a consume at the end of its own block.
            let term = &func.block(pid).unwrap().terminator;
            if matches!(term, Terminator::Jump(_)) {
                continue;
            }
            let succs = successors(term);
            for s in succs {
                let needs = func
                    .block(s)
                    .map(|sb| {
                        sb.instructions.iter().take_while(|i| matches!(i, Instruction::Phi { .. })).any(|i| match i {
                            Instruction::Phi { incomings, .. } => incomings.iter().any(|(t, b)| *b == pid && taken(*t)),
                            _ => false,
                        })
                    })
                    .unwrap_or(false);
                if !needs {
                    continue;
                }
                let nid = BlockId(next_block);
                next_block += 1;
                retarget(func, pid, s, nid);
                new_blocks.push(BasicBlock {
                    id: nid,
                    label: Some("rc_edge".into()),
                    instructions: vec![],
                    terminator: Terminator::Jump(s),
                    span: None,
                    instr_spans: vec![],
                });
            }
        }
        func.blocks.extend(new_blocks);
    }

    // ---- strip the hand-placed retains / releases of taken classes ----
    let uncond_free: HashSet<(usize, usize)> = func.blocks.iter().enumerate().flat_map(|(bi, b)| b.instructions.iter().enumerate().filter(|(_, i)| is_unconditional_shell_free(func, cx, i).is_some_and(|v| taken(v))).map(move |(k, _)| (bi, k))).collect();
    for (bi, b) in func.blocks.iter_mut().enumerate() {
        let spans = std::mem::take(&mut b.instr_spans);
        let sync = spans.len() == b.instructions.len();
        let mut out_i = Vec::with_capacity(b.instructions.len());
        let mut out_s = Vec::new();
        for (k, ins) in std::mem::take(&mut b.instructions).into_iter().enumerate() {
            // (a guarded shell free whose `other` is a scalar frees unconditionally: the same as a plain `FreeBoxShell`, which the
            // pass's own end of the class replaces)
            let scalar_other_free = uncond_free.contains(&(bi, k));
            let drop_it = scalar_other_free || matches!(&ins, Instruction::Retain { val, .. } | Instruction::Release { val, .. } | Instruction::FreeBoxShell { val } if taken(*val));
            if drop_it {
                stats.stripped += 1;
            } else {
                out_i.push(ins);
                if sync {
                    out_s.push(spans[k]);
                }
            }
        }
        b.instructions = out_i;
        b.instr_spans = out_s;
    }

    // ---- block graph ----
    let order: Vec<BlockId> = func.blocks.iter().map(|b| b.id).collect();
    let idx_of: HashMap<BlockId, usize> = order.iter().enumerate().map(|(i, b)| (*b, i)).collect();
    let nb = order.len();
    let succs: Vec<Vec<BlockId>> = func.blocks.iter().map(|b| successors(&b.terminator)).collect();
    let mut reach = vec![false; nb];
    let mut stack = vec![0usize];
    reach[0] = true;
    while let Some(b) = stack.pop() {
        for s in &succs[b] {
            let si = idx_of[s];
            if !reach[si] {
                reach[si] = true;
                stack.push(si);
            }
        }
    }
    let mut npreds = vec![0usize; nb];
    for b in 0..nb {
        if reach[b] {
            for s in &succs[b] {
                npreds[idx_of[s]] += 1;
            }
        }
    }

    // ---- per-instruction effects on taken classes ----
    let mut effs: Vec<Vec<Eff>> = Vec::with_capacity(nb);
    let mut term_effs: Vec<Eff> = Vec::with_capacity(nb);
    for b in &func.blocks {
        let mut be = Vec::with_capacity(b.instructions.len());
        for i in &b.instructions {
            let mut e = Eff::default();
            for (t, u) in uses_of(func, i, cx) {
                let Some(c) = cls(t) else { continue };
                if !classes[c].ok() || classes[c].immortal() {
                    continue;
                }
                match u {
                    Use::Consume => match e.cons.iter_mut().find(|(x, _, _)| *x == c) {
                        Some(x) => x.1 += 1,
                        None => e.cons.push((c, 1, t)),
                    },
                    Use::ConsumeP => match e.consp.iter_mut().find(|(x, _, _)| *x == c) {
                        Some(x) => x.1 += 1,
                        None => e.consp.push((c, 1, t)),
                    },
                    _ => {
                        if !e.borrow.iter().any(|(x, _)| *x == c) {
                            e.borrow.push((c, t));
                        }
                    }
                }
            }
            for (t, d) in defs_of(func, i, cx) {
                if d == Def::Alias {
                    continue;
                }
                if let Some(c) = cls(t) {
                    if classes[c].ok() && !classes[c].immortal() {
                        e.defs.push((c, t));
                    }
                }
            }
            be.push(e);
        }
        let mut te = Eff::default();
        let add = |t: Temp, te: &mut Eff| {
            if let Some(c) = cls(t) {
                if classes[c].ok() && !classes[c].immortal() {
                    match te.cons.iter_mut().find(|(x, _, _)| *x == c) {
                        Some(x) => x.1 += 1,
                        None => te.cons.push((c, 1, t)),
                    }
                }
            }
        };
        match &b.terminator {
            // A borrowed `__valref` wrapper returns its module global with no reference for the caller (the caller's
            // `Call` is `Def::Stable`, and `rc_exact` drops the token at this `Return`): a borrow, not a consume.
            Terminator::Return(Some(t)) if returns_borrowed(func) => {
                if let Some(c) = cls(*t) {
                    if classes[c].ok() && !classes[c].immortal() && !te.borrow.iter().any(|(x, _)| *x == c) {
                        te.borrow.push((c, *t));
                    }
                }
            }
            Terminator::Return(Some(t)) => add(*t, &mut te),
            Terminator::TailCall { args, .. } => {
                for (i, a) in args.iter().enumerate() {
                    let pass_through = cls(*a).is_some() && func.user_params().get(i).and_then(|(p, _)| cls(*p)) == cls(*a);
                    if pass_through {
                        if let Some(c) = cls(*a) {
                            if classes[c].ok() && !classes[c].immortal() && !te.borrow.iter().any(|(x, _)| *x == c) {
                                te.borrow.push((c, *a));
                            }
                        }
                    } else {
                        add(*a, &mut te);
                    }
                }
            }
            Terminator::Jump(s) => {
                if let Some(sb) = func.block(*s) {
                    for i in sb.instructions.iter().take_while(|i| matches!(i, Instruction::Phi { .. })) {
                        if let Instruction::Phi { dst, incomings, .. } = i {
                            // a phi that is a view takes nothing: its incomings are only read
                            let view = cls(*dst).is_some_and(|c| matches!(classes[c].def, Some(Def::View(_))));
                            for (t, p) in incomings {
                                if *p != b.id {
                                    continue;
                                }
                                if !view {
                                    add(*t, &mut te);
                                } else if let Some(c) = cls(*t) {
                                    if classes[c].ok() && !classes[c].immortal() && !te.borrow.iter().any(|(x, _)| *x == c) {
                                        te.borrow.push((c, *t));
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        // a consumed alias box keeps its payload alive up to the terminator (the payload class only borrows it)
        let pls: Vec<usize> = te.cons.iter().filter_map(|(c, _, _)| classes[*c].payload).collect();
        for pl in pls {
            if let Some(r) = classes[pl].rep {
                if !te.borrow.iter().any(|(x, _)| *x == pl) && classes[pl].ok() && !classes[pl].immortal() {
                    te.borrow.push((pl, r));
                }
            }
        }
        effs.push(be);
        term_effs.push(te);
    }

    // ---- liveness over classes ----
    let compute_live = |effs: &Vec<Vec<Eff>>, term_effs: &Vec<Eff>| -> (Vec<Bits>, Vec<Bits>) {
        let mut live_in = vec![Bits::new(n); nb];
        let mut live_out = vec![Bits::new(n); nb];
        let mut changed = true;
        while changed {
            changed = false;
            for b in (0..nb).rev() {
                let mut out = Bits::new(n);
                for s in &succs[b] {
                    out.or(&live_in[idx_of[s]]);
                }
                let mut live = out.clone();
                for c in term_effs[b].used() {
                    live.set(c);
                }
                for e in effs[b].iter().rev() {
                    for (d, _) in &e.defs {
                        live.clear(*d);
                    }
                    for c in e.used() {
                        live.set(c);
                    }
                }
                if live_out[b] != out {
                    live_out[b] = out;
                    changed = true;
                }
                if live_in[b] != live {
                    live_in[b] = live;
                    changed = true;
                }
            }
        }
        (live_in, live_out)
    };

    // Pass 1 (no view extension): which views must pin their own reference because an instruction
    // that may mutate or free runs while they are live (or uses them).
    {
        let any_root = classes.iter().any(|c| c.root_slot.is_some());
        let keeps = crate::append_borrow::Keeps::new(func, writes);
        let facts = Facts::new(func);
        let (_, live_out) = compute_live(&effs, &term_effs);
        for b in 0..nb {
            if !reach[b] {
                continue;
            }
            let mut live = live_out[b].clone();
            for c in term_effs[b].used() {
                live.set(c);
            }
            for k in (0..effs[b].len()).rev() {
                let e = &effs[b][k];
                // (a scalar stored into a variable reaches no container, so nothing a view points into)
                let scalar_store = matches!(&func.blocks[b].instructions[k], Instruction::CellSet { ty, .. } | Instruction::GlobalValSet { ty, .. } if is_value_ty(ty));
                if clobbers(&func.temp_types, &func.blocks[b].instructions[k]) && !scalar_store {
                    let mut across = live.clone();
                    for c in e.used() {
                        across.set(c);
                    }
                    // A call of a function that provably stores nothing and makes no opaque call cannot change what a
                    // view points at; it still invalidates a view whose container the call itself consumes.
                    let leaves_heap = writes.call_leaves_heap(&func.temp_types, &func.blocks[b].instructions[k]);
                    // The view being all that is stored into: were a container it was read from stored into as
                    // well, under this or any other name, the slot it came from could be replaced.
                    let stored: BTreeSet<Option<usize>> = writes.stored_containers(&func.blocks[b].instructions[k]).into_iter().map(cls).collect();
                    let written = match stored.first() {
                        Some(&Some(w)) if stored.len() == 1 => Some(w).filter(|w| {
                            !classes[*w].is_union && e.cons.iter().all(|(x, _, _)| x != w) && e.consp.iter().all(|(x, _, _)| x != w)
                        }),
                        _ => None,
                    };
                    for c in across.iter() {
                        if classes[c].parent.is_some() && written != Some(c) {
                            // (a list element stays in its list past a store that cannot reach the list)
                            let kept = leaves_heap
                                || classes[c].rep.is_some_and(|t| keeps.keeps(t, &func.blocks[b].instructions[k]) || pinned_field_read(&facts, writes, t));
                            let mut pin = !kept;
                            if kept {
                                let mut a = classes[c].parent;
                                while let Some(p) = a {
                                    if e.cons.iter().any(|(x, _, _)| *x == p) || e.consp.iter().any(|(x, _, _)| *x == p) {
                                        pin = true;
                                    }
                                    a = classes[p].parent;
                                }
                            }
                            if pin {
                                classes[c].pinned = true;
                            }
                        }
                    }
                }
                // a read of a mutable module slot is only invalidated by something that may assign THAT slot
                // (not by a write into the container it points to, which the instruction using it does itself)
                if any_root {
                    let instr = &func.blocks[b].instructions[k];
                    let mut across = live.clone();
                    for c in e.used() {
                        across.set(c);
                    }
                    for c in across.iter() {
                        // (a view into the value of a slot read, `b["items"]`, is as valid as the slot read it borrows from)
                        let mut cur = Some(c);
                        while let Some(a) = cur {
                            if let Some(slot) = classes[a].root_slot {
                                if writes.may_write(&func.temp_types, instr, slot) {
                                    classes[a].pinned = true;
                                }
                            }
                            cur = classes[a].parent;
                        }
                    }
                }
                for (d, _) in &e.defs {
                    live.clear(*d);
                }
                for c in e.used() {
                    live.set(c);
                }
            }
        }
    }
    // Extend: a use of an unpinned view is also a use of the class it borrows from (transitively).
    let rep_of = |c: usize, classes: &Vec<Class>| -> Temp { classes[c].rep.expect("class without a defining temp") };
    for b in 0..nb {
        for k in 0..=effs[b].len() {
            let e = if k < effs[b].len() { &mut effs[b][k] } else { &mut term_effs[b] };
            let mut extra: Vec<(usize, Temp)> = Vec::new();
            let used: Vec<usize> = e.used().collect();
            for c in used {
                let mut cur = c;
                loop {
                    if let Some(pl) = classes[cur].payload {
                        extra.push((pl, rep_of(pl, &classes)));
                        cur = pl;
                        continue;
                    }
                    if classes[cur].pinned {
                        break;
                    }
                    let Some(p) = classes[cur].parent else { break };
                    extra.push((p, rep_of(p, &classes)));
                    cur = p;
                }
            }
            for (p, t) in extra {
                if !e.cons.iter().any(|(x, _, _)| *x == p) && !e.consp.iter().any(|(x, _, _)| *x == p) && !e.borrow.iter().any(|(x, _)| *x == p) {
                    e.borrow.push((p, t));
                }
            }
        }
    }
    let (live_in, live_out) = compute_live(&effs, &term_effs);

    // ---- insertion ----
    let mut edge_releases: Vec<(usize, BlockId, Vec<usize>)> = Vec::new();
    let mut new_blocks_content: Vec<(Vec<Instruction>, Vec<Option<lin_common::Span>>)> = Vec::new();
    let mut n_ret = 0usize;
    let mut n_rel = 0usize;
    let mk_retain = |t: Temp| Instruction::Retain { val: t, ty: ty_of(func, t) };
    let mk_release = |t: Temp| Instruction::Release { val: t, ty: ty_of(func, t) };
    // The end of a class's life: a full release, or (an alias box, which holds the shell only) a shell free.
    let mk_end = |c: usize, t: Temp| if classes[c].alias_box() { Instruction::FreeBoxShell { val: t } } else { mk_release(t) };
    // Boxed unions a consumer needs its OWN box of (`CloneBox`), and where the clone replaces the operand.
    let mut next_temp = func.temp_count;
    let mut new_temps: Vec<(Temp, Temp)> = Vec::new(); // (new, source)
    // (block ending in a `Return`, a `Jump` into phis or a `TailCall`; the class; how many consumers keep the original; the clones
    // the others take)
    let mut rewrites: Vec<(BlockId, usize, usize, Vec<Temp>)> = Vec::new();
    // the same for instructions that consume a union whole: (block index, instruction index) -> (operand, kept, clones)
    let mut instr_rw: HashMap<(usize, usize), Vec<(Temp, usize, Vec<Temp>)>> = HashMap::new();
    for bi in 0..nb {
        let b = &func.blocks[bi];
        let ni = b.instructions.len();
        let sync = b.instr_spans.len() == ni;
        let mut before: Vec<Vec<Instruction>> = vec![Vec::new(); ni + 1]; // [ni] = before the terminator
        let mut after: Vec<Vec<Instruction>> = vec![Vec::new(); ni];
        if reach[bi] {
            let nphi = b.instructions.iter().take_while(|i| matches!(i, Instruction::Phi { .. })).count();
            let mut live = live_out[bi].clone();
            // terminator: consumes only
            for (c, k, t) in &term_effs[bi].cons {
                let last = classes[*c].token() && !live.get(*c);
                if classes[*c].is_union {
                    // a union is consumed whole (shell and payload): the last use of an owning class moves both, the
                    // last use of an alias box takes the payload reference it lacks, every other consumer needs a box
                    // of its own
                    let (retains, keep) = match (last, classes[*c].alias_box()) {
                        (true, false) => (0, 1),
                        (true, true) => (1, 1),
                        _ => (0, 0),
                    };
                    for _ in 0..retains {
                        before[ni].push(mk_retain(*t));
                        n_ret += 1;
                    }
                    let mut clones = Vec::new();
                    for _ in keep.min(*k as usize)..(*k as usize) {
                        let nt = Temp(next_temp);
                        next_temp += 1;
                        new_temps.push((nt, *t));
                        before[ni].push(Instruction::CloneBox { dst: nt, src: *t, ty: ty_of(func, *t) });
                        n_ret += 1;
                        clones.push(nt);
                    }
                    if !clones.is_empty() {
                        rewrites.push((b.id, *c, keep.min(*k as usize), clones));
                    }
                    continue;
                }
                let retains = if last { k.saturating_sub(1) } else { *k };
                for _ in 0..retains {
                    before[ni].push(mk_retain(*t));
                    n_ret += 1;
                }
            }
            // classes only kept alive by the terminator (the parent of a viewed value that is returned or
            // handed to a phi): released after the retains above took their own reference
            for (c, t) in &term_effs[bi].borrow {
                if !term_effs[bi].cons.iter().any(|(x, _, _)| x == c) && classes[*c].token() && !live.get(*c) {
                    before[ni].push(mk_end(*c, *t));
                    n_rel += 1;
                }
            }
            for c in term_effs[bi].used() {
                live.set(c);
            }
            let mut live_after_phis: Option<Bits> = if nphi == ni { Some(live.clone()) } else { None };
            for k in (0..ni).rev() {
                let e = &effs[bi][k];
                // `live` = set live after instruction k.
                let mixed = |c: usize| e.borrow.iter().any(|(x, _)| *x == c) && e.cons.iter().any(|(x, _, _)| *x == c);
                // a boxed union whose payload reference is taken by the instruction while the shell stays
                for (c, cnt, t) in &e.consp {
                    let cl = &classes[*c];
                    let last = cl.token() && !live.get(*c);
                    let other = e.borrow.iter().any(|(x, _)| x == c) || e.cons.iter().any(|(x, _, _)| x == c);
                    // an owning class at its last use hands its payload reference to the store; only the shell is left
                    let moves = last && !cl.alias_box() && !other;
                    let retains = if moves { cnt.saturating_sub(1) } else { *cnt };
                    for _ in 0..retains {
                        before[k].push(mk_retain(*t));
                        n_ret += 1;
                    }
                    if last && !other {
                        after[k].push(Instruction::FreeBoxShell { val: *t });
                        n_rel += 1;
                    }
                }
                for (c, cnt, t) in &e.cons {
                    let last = classes[*c].token() && !live.get(*c);
                    if classes[*c].is_union {
                        // consumed whole by a cell, a closure environment or a module slot (see the terminator case)
                        let (retains, keep) = match (last && !mixed(*c), classes[*c].alias_box()) {
                            (true, false) => (0, 1),
                            (true, true) => (1, 1),
                            _ => (0, 0),
                        };
                        for _ in 0..retains {
                            before[k].push(mk_retain(*t));
                            n_ret += 1;
                        }
                        let keep = keep.min(*cnt as usize);
                        let mut clones = Vec::new();
                        for _ in keep..(*cnt as usize) {
                            let nt = Temp(next_temp);
                            next_temp += 1;
                            new_temps.push((nt, *t));
                            before[k].push(Instruction::CloneBox { dst: nt, src: *t, ty: ty_of(func, *t) });
                            n_ret += 1;
                            clones.push(nt);
                        }
                        if !clones.is_empty() {
                            instr_rw.entry((bi, k)).or_default().push((*t, keep, clones));
                        }
                        if last && mixed(*c) {
                            after[k].push(mk_end(*c, *t));
                            n_rel += 1;
                        }
                        continue;
                    }
                    let retains = if last && !mixed(*c) { cnt.saturating_sub(1) } else { *cnt };
                    for _ in 0..retains {
                        before[k].push(mk_retain(*t));
                        n_ret += 1;
                    }
                    if last && mixed(*c) {
                        after[k].push(mk_end(*c, *t));
                        n_rel += 1;
                    }
                }
                for (c, t) in &e.borrow {
                    if e.cons.iter().any(|(x, _, _)| x == c) {
                        continue;
                    }
                    if classes[*c].token() && !live.get(*c) {
                        after[k].push(mk_end(*c, *t));
                        n_rel += 1;
                    }
                }
                let is_phi = matches!(b.instructions[k], Instruction::Phi { .. });
                for (d, t) in &e.defs {
                    if classes[*d].pin_at_def() {
                        after[k].insert(0, mk_retain(*t));
                        n_ret += 1;
                    }
                    if !is_phi && classes[*d].token() && !live.get(*d) {
                        after[k].push(mk_end(*d, *t));
                        n_rel += 1;
                    }
                }
                for (d, _) in &e.defs {
                    live.clear(*d);
                }
                for c in e.used() {
                    live.set(c);
                }
                if k == nphi {
                    live_after_phis = Some(live.clone());
                }
            }
            // phi results never used: release right after the phi group (phis stay contiguous)
            if nphi > 0 {
                let l = live_after_phis.unwrap_or_else(|| live.clone());
                for k in 0..nphi {
                    for (d, t) in &effs[bi][k].defs {
                        if classes[*d].token() && !l.get(*d) {
                            after[nphi - 1].push(mk_end(*d, *t));
                            n_rel += 1;
                        }
                    }
                }
            }
            // owned parameters that are never used
            if bi == 0 {
                for (t, _) in &func.params {
                    if let Some(c) = cls(*t) {
                        if classes[c].ok() && classes[c].token() && !live.get(c) && classes[c].rep == Some(*t) {
                            before[0].push(mk_release(*t));
                            n_rel += 1;
                        }
                    }
                }
            }
            // edge releases for multi-successor blocks
            if succs[bi].len() > 1 {
                for s in &succs[bi] {
                    let si = idx_of[s];
                    // A bare `Unreachable` target is a fall-off the lowering proved cannot happen (the last
                    // arm of an exhaustive sum match). Releasing there would keep a real path alive for LLVM.
                    if func.blocks[si].instructions.is_empty() && matches!(func.blocks[si].terminator, Terminator::Unreachable) {
                        continue;
                    }
                    let rel: Vec<usize> = live_out[bi].iter().filter(|c| !live_in[si].get(*c) && classes[*c].token() && classes[*c].ok()).collect();
                    if !rel.is_empty() {
                        edge_releases.push((bi, *s, rel));
                    }
                }
            }
        }
        let mut ins_out = Vec::with_capacity(ni);
        let mut sp_out = Vec::new();
        for k in 0..ni {
            for x in std::mem::take(&mut before[k]) {
                ins_out.push(x);
                if sync {
                    sp_out.push(None);
                }
            }
            let mut ins = b.instructions[k].clone();
            if let Some(rws) = instr_rw.get(&(bi, k)) {
                for (old, keep, clones) in rws {
                    redirect_consumers(&mut ins, *old, *keep, clones);
                }
            }
            ins_out.push(ins);
            if sync {
                sp_out.push(b.instr_spans[k]);
            }
            for x in std::mem::take(&mut after[k]) {
                ins_out.push(x);
                if sync {
                    sp_out.push(None);
                }
            }
        }
        for x in std::mem::take(&mut before[ni]) {
            ins_out.push(x);
            if sync {
                sp_out.push(None);
            }
        }
        new_blocks_content.push((ins_out, sp_out));
    }
    for (bi, (ins, sp)) in new_blocks_content.into_iter().enumerate() {
        let ok = sp.len() == ins.len();
        func.blocks[bi].instructions = ins;
        func.blocks[bi].instr_spans = if ok { sp } else { Vec::new() };
    }
    let mut next_block = func.blocks.iter().map(|b| b.id.0).max().unwrap_or(0) + 1;
    for (pi, s, rel) in edge_releases {
        let si = idx_of[&s];
        let instrs: Vec<Instruction> = rel
            .iter()
            .map(|c| {
                let t = rep_of(*c, &classes);
                n_rel += 1;
                if classes[*c].alias_box() { Instruction::FreeBoxShell { val: t } } else { Instruction::Release { val: t, ty: ty_of(func, t) } }
            })
            .collect();
        if npreds[si] == 1 {
            let at = func.blocks[si].instructions.iter().take_while(|i| matches!(i, Instruction::Phi { .. })).count();
            let sync = func.blocks[si].instr_spans.len() == func.blocks[si].instructions.len();
            for (j, ins) in instrs.into_iter().enumerate() {
                func.blocks[si].instructions.insert(at + j, ins);
                if sync {
                    func.blocks[si].instr_spans.insert(at + j, None);
                }
            }
        } else {
            let pid = order[pi];
            let nid = BlockId(next_block);
            next_block += 1;
            retarget(func, pid, s, nid);
            let len = instrs.len();
            func.blocks.push(BasicBlock {
                id: nid,
                label: Some("rc_edge".into()),
                instructions: instrs,
                terminator: Terminator::Jump(s),
                span: None,
                instr_spans: vec![None; len],
            });
        }
    }
    // Boxed unions a consumer needed its own box of: register the clones and point the consumer at them.
    if !new_temps.is_empty() {
        func.temp_count = next_temp;
        if func.repr.len() < next_temp as usize {
            func.repr.resize(next_temp as usize, crate::repr::Repr::boxed_opaque());
        }
        for (t, src) in &new_temps {
            let ty = ty_of(func, *src);
            func.temp_types.insert(*t, ty);
            func.repr[t.0 as usize] = func.repr_of(*src);
        }
    }
    let func_params_cls: Vec<Temp> = func.user_params().iter().map(|(p, _)| *p).collect();
    for (bid, c, keep, clones) in rewrites {
        let succ_phis: Option<BlockId> = match &func.block(bid).unwrap().terminator {
            Terminator::Jump(s) => Some(*s),
            _ => None,
        };
        if let Some(sid) = succ_phis {
            let mut n = 0usize;
            let sb = func.blocks.iter_mut().find(|b| b.id == sid).unwrap();
            for i in sb.instructions.iter_mut() {
                let Instruction::Phi { incomings, .. } = i else { break };
                for (t, p) in incomings.iter_mut() {
                    if *p == bid && cls(*t) == Some(c) {
                        if n >= keep {
                            *t = clones[n - keep];
                        }
                        n += 1;
                    }
                }
            }
        } else if let Some(b) = func.blocks.iter_mut().find(|b| b.id == bid) {
            match &mut b.terminator {
                Terminator::Return(Some(t)) => {
                    if cls(*t) == Some(c) && keep == 0 {
                        *t = clones[0];
                    }
                }
                // a consumed tail argument is stored into its slot, which then owns the whole box: every consumer but the
                // first `keep` gets its own clone (a pass-through parameter is not a consumer)
                Terminator::TailCall { args, .. } => {
                    let mut n = 0usize;
                    for (i, a) in args.iter_mut().enumerate() {
                        let pass_through = cls(*a).is_some() && func_params_cls.get(i).is_some_and(|p| cls(*p) == cls(*a));
                        if pass_through || cls(*a) != Some(c) {
                            continue;
                        }
                        if n >= keep {
                            *a = clones[n - keep];
                        }
                        n += 1;
                    }
                }
                _ => {}
            }
        }
    }
    // Exact back-edge protocol for every slot whose parameter class is taken (`tco_exact_slots`): a parameter
    // passed straight through is the parameter temp itself (codegen recognises it by temp), every consumed
    // argument carries its own reference and is `fresh` (the slot's old loop-owned value is always dropped),
    // and `fresh` is rebuilt for the exact slots rather than only added to.
    let exact: Vec<usize> = func
        .user_params()
        .iter()
        .enumerate()
        .filter(|(_, (p, _))| cls(*p).is_some_and(|c| classes[c].ok() && !classes[c].immortal() ))
        .map(|(i, _)| i)
        .collect();
    let new_temp_set: HashSet<Temp> = new_temps.iter().map(|(t, _)| *t).collect();
    let params: Vec<Temp> = func.user_params().iter().map(|(p, _)| *p).collect();
    for b in func.blocks.iter_mut() {
        if let Terminator::TailCall { args, fresh } = &mut b.terminator {
            fresh.retain(|i| !exact.contains(i));
            for &i in &exact {
                let Some(a) = args.get(i).copied() else { continue };
                let pass_through = cls(a).is_some() && cls(a) == cls(params[i]);
                if pass_through {
                    args[i] = params[i];
                } else if cls(a).is_some_and(|c| classes[c].ok() && !classes[c].immortal()) || new_temp_set.contains(&a) {
                    fresh.push(i);
                }
            }
            fresh.sort_unstable();
        }
    }
    func.tco_exact_slots = exact;
    func.consumed_global_slots = func
        .blocks
        .iter()
        .flat_map(|b| b.instructions.iter())
        .filter_map(|i| match i {
            Instruction::GlobalValSet { slot, value, immutable: true, .. } if cls(*value).is_some_and(|c| classes[c].ok()) => Some(*slot),
            _ => None,
        })
        .collect();
    stats.retains += n_ret;
    stats.releases += n_rel;
    func.rc_inserted = true;
    func.read_parent = cx.box_parent.clone();
    let retain_clones: HashSet<Temp> = func.blocks.iter().flat_map(|b| b.instructions.iter()).filter_map(|i| match i {
        Instruction::CloneBox { dst, src, .. } if is_retain_clone(func, *dst, *src) => Some(*dst),
        _ => None,
    }).collect();
    // A clone that is only read and is not live across a mutation / free of its container is just the read: an alias,
    // no box of its own (the class holds no token; every use of it is also a use of the container). A clone between a
    // flat `Scalar | Null` and a box is a representation change, not an RC operation, and stays.
    let flat = flat_temps(func);
    for b in func.blocks.iter_mut() {
        for i in b.instructions.iter_mut() {
            if let Instruction::CloneBox { dst, src, .. } = i {
                if flat.contains(dst) != flat.contains(src) {
                    continue;
                }
                if cls(*dst).is_some_and(|c| classes[c].ok() && classes[c].clone_view && !classes[c].pinned) {
                    *i = Instruction::Copy { dst: *dst, src: *src };
                } else if retain_clones.contains(dst) && cls(*dst).is_some_and(|c| classes[c].ok()) {
                    // a retaining clone of a taken class: the pass placed its own retain where one is needed
                    *i = Instruction::Copy { dst: *dst, src: *src };
                }
            }
        }
    }
    func.rc_taken = cls_of.iter().filter(|(_, c)| classes[**c].ok()).map(|(t, _)| *t).collect();
    func.alias_boxes = cx.ubox_payload.iter().filter(|(b, _)| cls(**b).is_some_and(|c| classes[c].ok())).map(|(b, p)| (*b, *p)).collect();
    untaken
}

/// One line of the untaken-class internal compiler error: the function, the type of the class's representative and why
/// the pass could not take the class.
fn untaken_line(func: &LinFunction, why: &str, ty: Option<&Type>) -> String {
    let ty = ty.map_or_else(|| "?".to_string(), |t| t.to_string());
    let name = func.name.clone().unwrap_or_else(|| format!("fn#{}", func.id.0));
    format!("  function `{name}`: a `{ty}` value ({why})")
}

/// Point the consuming operands of `instr` that name `old` at `clones`, leaving the first `keep` of them alone.
/// Only the instructions that consume a boxed union whole (a cell, a closure environment, a mutable module slot).
fn redirect_consumers(instr: &mut Instruction, old: Temp, keep: usize, clones: &[Temp]) {
    let mut n = 0usize;
    let mut take = |slot: &mut Temp| {
        if *slot == old {
            if n >= keep {
                *slot = clones[n - keep];
            }
            n += 1;
        }
    };
    match instr {
        Instruction::MakeCell { init, .. } => take(init),
        Instruction::CellSet { value, .. } | Instruction::GlobalValSet { value, .. } => take(value),
        Instruction::CallIntrinsic { intrinsic: Intrinsic::StreamReduce, args, .. } => {
            if let Some(init) = args.get_mut(1) {
                take(init);
            }
        }
        Instruction::MakeClosure { captures, capture_kinds, .. } => {
            for (i, c) in captures.iter_mut().enumerate() {
                if capture_kinds.get(i).copied().unwrap_or(CaptureRelease::None).takes_value() {
                    take(c);
                }
            }
        }
        _ => {}
    }
}

/// Redirect the edge `pred -> old` to `new`, fixing the phis of `old`.
fn retarget(func: &mut LinFunction, pred: BlockId, old: BlockId, new: BlockId) {
    let b = func.blocks.iter_mut().find(|b| b.id == pred).unwrap();
    match &mut b.terminator {
        Terminator::Jump(t) => {
            if *t == old {
                *t = new;
            }
        }
        Terminator::CondJump { then_block, else_block, .. } => {
            if *then_block == old {
                *then_block = new;
            }
            if *else_block == old {
                *else_block = new;
            }
        }
        Terminator::Switch { cases, default, .. } => {
            for (_, t) in cases.iter_mut() {
                if *t == old {
                    *t = new;
                }
            }
            if *default == old {
                *default = new;
            }
        }
        _ => {}
    }
    if let Some(sb) = func.blocks.iter_mut().find(|b| b.id == old) {
        for i in sb.instructions.iter_mut() {
            if let Instruction::Phi { incomings, .. } = i {
                for (_, p) in incomings.iter_mut() {
                    if *p == pred {
                        *p = new;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rc_exact::tests::{blk, func};

    /// `a["b"]["c"]["d"]` of a nullable `a["b"]`, with `after_test` run behind the null test of the joined record.
    fn chain(after_test: Option<Instruction>) -> LinFunction {
        let ty = Type::Null;
        let read = |dst, object, field: &str| Instruction::FieldGet { dst: Temp(dst), object: Temp(object), field: field.into(), obj_ty: ty.clone(), result_ty: ty.clone() };
        let null = |dst| Instruction::Const { dst: Temp(dst), val: Const::Null };
        let is_null = |dst, lhs, rhs| Instruction::Binary { dst: Temp(dst), op: Op::Eq, lhs: Temp(lhs), rhs: Temp(rhs), operand_ty: ty.clone(), ty: Type::Bool };
        let branch = |cond, then, other| Terminator::CondJump { cond: Temp(cond), then_block: BlockId(then), else_block: BlockId(other) };
        let mut joined = vec![
            Instruction::Phi { dst: Temp(4), ty: ty.clone(), incomings: vec![(Temp(5), BlockId(1)), (Temp(6), BlockId(2))] },
            null(7),
            is_null(8, 4, 7),
        ];
        joined.extend(after_test);
        func(
            vec![
                blk(0, vec![read(1, 0, "b"), null(2), is_null(3, 1, 2)], branch(3, 1, 2)),
                blk(1, vec![null(5)], Terminator::Jump(BlockId(3))),
                blk(2, vec![read(6, 1, "c")], Terminator::Jump(BlockId(3))),
                blk(3, joined, branch(8, 4, 5)),
                blk(4, vec![], Terminator::Jump(BlockId(6))),
                blk(5, vec![read(9, 4, "d")], Terminator::Jump(BlockId(6))),
                blk(6, vec![], Terminator::Return(None)),
            ],
            vec![(Temp(0), ty.clone())],
            vec![],
            ty.clone(),
        )
    }

    #[test]
    fn a_chain_value_that_is_returned_is_not_a_view() {
        let mut f = chain(None);
        f.blocks[5].terminator = Terminator::Return(Some(Temp(4)));
        assert_eq!(borrowed_chain_links(&f, &Default::default(), &Default::default()), vec![]);
    }

    #[test]
    fn a_chain_link_has_nothing_run_between_it_and_the_next_read() {
        assert_eq!(borrowed_chain_links(&chain(None), &Default::default(), &Default::default()), vec![(Temp(4), Temp(6))]);
        let release = Instruction::Release { val: Temp(0), ty: Type::Null };
        assert_eq!(borrowed_chain_links(&chain(Some(release)), &Default::default(), &Default::default()), vec![]);
    }

    #[test]
    fn a_chain_value_stays_a_view_past_what_releases_nothing() {
        let other_read = Instruction::FieldGet { dst: Temp(10), object: Temp(0), field: "e".into(), obj_ty: Type::Null, result_ty: Type::Null };
        assert_eq!(borrowed_chain_links(&chain(Some(other_read)), &Default::default(), &Default::default()), vec![(Temp(4), Temp(6))]);
        let unknown = Instruction::Call { dst: Temp(10), callee: CallTarget::Indirect(Temp(0)), args: vec![], ret_ty: Type::Null };
        assert_eq!(borrowed_chain_links(&chain(Some(unknown)), &Default::default(), &Default::default()), vec![]);
    }
}
