//! Static numeric arrays: a module-level array literal of scalars that nothing resizes, reassigns or
//! lets escape becomes static storage (issue #885, option G).
//!
//! The array stays a `LinArray`: codegen gives it a constant immortal header whose length and data
//! pointer are link-time constants, pointing at a private mutable `[N x T]` buffer. Every runtime
//! function and generated sequence that takes an array still works on it. What changes is what LLVM
//! can prove: the length is a constant, the data address is a constant, and two static arrays are
//! distinct objects, so element reads and writes fold their bounds checks, forward through stores
//! and no longer alias one another.
//!
//! # What is eligible
//!
//! A `val` whose initialiser is an array literal of flat scalar elements (no spreads, at most
//! [`MAX_LEN`] of them), stored once by the module's init function in a block that runs once, and
//! whose every use (followed through `Copy`/`Bind`/`Phi`) is one of
//!
//! - an element read or write (`Index`, `IndexSet` with the array as the object),
//! - a `length`,
//! - a retain or release (inert on an immortal count),
//! - an argument of a direct call, or the argument of a self tail call, whose parameter is itself
//!   only used in these ways ([`element_only_params`], a greatest fixed point over the module).
//!
//! Anything else (returned, stored, captured, boxed, handed to a runtime function, compared,
//! printed, pushed to, concatenated, passed to a closure or an imported function) keeps the array
//! an ordinary heap array. `LIN_STATIC_ARRAY_REPORT=1` prints each array and the first use that
//! rejected it; `LIN_NO_STATIC_ARRAY=1` turns the pass off.
//!
//! Only the entry module is analysed: its globals cannot be reached from any other module, so all
//! uses are in the IR given here.

use std::collections::{HashMap, HashSet};

use lin_check::types::Type;

use crate::ir::*;
use crate::liveness::{instr_use_def, terminator_uses};

/// The longest literal made static: the buffer lives in the binary's writable data.
pub const MAX_LEN: usize = 4096;

#[derive(Debug, Clone)]
pub struct StaticArray {
    pub elem_ty: Type,
    pub len: usize,
}

/// The arrays chosen to be static, and the `MakeArray` instructions that fill them.
#[derive(Debug, Clone, Default)]
pub struct StaticArrays {
    pub slots: HashMap<usize, StaticArray>,
    /// `(function, dst of the MakeArray)` of each static array's literal, mapped to its slot.
    pub inits: HashMap<(FuncId, Temp), usize>,
}

impl StaticArrays {
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

fn report_on() -> bool {
    static R: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *R.get_or_init(|| std::env::var_os("LIN_STATIC_ARRAY_REPORT").is_some())
}

fn disabled() -> bool {
    static R: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *R.get_or_init(|| std::env::var_os("LIN_NO_STATIC_ARRAY").is_some())
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Key {
    Slot(usize),
    Param(usize),
}

fn is_flat_array(ty: &Type) -> bool {
    matches!(ty, Type::Array(e) if FlatElemKind::from_type(e).is_some())
}

fn instr_head(instr: &Instruction) -> String {
    let d = format!("{instr:?}");
    let head: String = d.chars().take_while(|c| c.is_alphanumeric()).collect();
    match instr {
        Instruction::Call { callee: CallTarget::Named(n), .. } => format!("{head} {n}"),
        Instruction::CallIntrinsic { intrinsic, .. } => format!("{head} {intrinsic:?}"),
        _ => head,
    }
}

/// Every use, in `func`, of a temp that carries one of the `roots` (and of whatever it is copied
/// into) that is not an element access, a length, a reference count operation, or a pass to an
/// element-only parameter. Returns the first offending use per key.
fn violations(
    module: &LinModule,
    func: &LinFunction,
    roots: &HashMap<Temp, Key>,
    eo: &HashMap<(FuncId, usize), bool>,
) -> HashMap<Key, String> {
    let mut carries: HashMap<Temp, Key> = roots.clone();
    let mut bad: HashMap<Key, String> = HashMap::new();
    let note = |k: Key, why: String, bad: &mut HashMap<Key, String>| {
        bad.entry(k).or_insert(why);
    };
    loop {
        let mut grew = false;
        for blk in &func.blocks {
            for ins in &blk.instructions {
                let (dst, srcs): (Option<Temp>, Vec<Temp>) = match ins {
                    Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => (Some(*dst), vec![*src]),
                    Instruction::Phi { dst, incomings, .. } => (Some(*dst), incomings.iter().map(|(t, _)| *t).collect()),
                    _ => continue,
                };
                let dst = dst.unwrap();
                for s in srcs {
                    let Some(&k) = carries.get(&s) else { continue };
                    match carries.get(&dst) {
                        None => {
                            carries.insert(dst, k);
                            grew = true;
                        }
                        Some(&other) if other != k => {
                            note(k, "merged with another array".into(), &mut bad);
                            note(other, "merged with another array".into(), &mut bad);
                        }
                        _ => {}
                    }
                }
            }
        }
        if !grew {
            break;
        }
    }
    let call_arg_ok = |callee: FuncId, pos: usize| -> bool {
        module.function(callee).is_some_and(|c| !c.is_closure && eo.get(&(callee, pos)).copied().unwrap_or(false))
    };
    for blk in &func.blocks {
        for ins in &blk.instructions {
            match ins {
                Instruction::Copy { .. } | Instruction::Bind { .. } | Instruction::Phi { .. } => continue,
                Instruction::Const { .. } | Instruction::DebugDeclare { .. } => continue,
                _ => {}
            }
            let (uses, _) = instr_use_def(ins);
            for t in uses {
                let Some(&k) = carries.get(&t) else { continue };
                let ok = match ins {
                    Instruction::Retain { .. }
                    | Instruction::Release { .. }
                    | Instruction::ReleaseIfDistinct { .. }
                    | Instruction::ReleaseRawIfDistinct { .. } => true,
                    Instruction::Index { object, key, .. } => *object == t && *key != t,
                    Instruction::IndexSet { object, key, value, .. } => *object == t && *key != t && *value != t,
                    // Its other operands are integers, and it reads only the list's length and marks.
                    Instruction::RangeInBounds { list, .. } => *list == t,
                    Instruction::CallIntrinsic { intrinsic: Intrinsic::Length | Intrinsic::ArrayLength, args, .. } => args.len() == 1,
                    Instruction::GlobalValSet { slot, .. } => k == Key::Slot(*slot),
                    Instruction::Call { callee: CallTarget::Direct(f), args, .. } => {
                        args.iter().enumerate().all(|(p, a)| *a != t || call_arg_ok(*f, p))
                    }
                    _ => false,
                };
                if !ok {
                    note(k, format!("{} in {}", instr_head(ins), func.name.as_deref().unwrap_or("<anon>")), &mut bad);
                }
            }
        }
        let tuses = terminator_uses(&blk.terminator);
        for t in tuses {
            let Some(&k) = carries.get(&t) else { continue };
            let ok = match &blk.terminator {
                Terminator::TailCall { args, .. } => args.iter().enumerate().all(|(p, a)| *a != t || (!func.is_closure && eo.get(&(func.id, p)).copied().unwrap_or(false))),
                _ => false,
            };
            if !ok {
                let what = match &blk.terminator {
                    Terminator::Return(_) => "returned",
                    Terminator::TailCall { .. } => "tail call",
                    _ => "terminator",
                };
                note(k, format!("{what} in {}", func.name.as_deref().unwrap_or("<anon>")), &mut bad);
            }
        }
    }
    bad
}

/// The array parameters of module functions that are only read, written by element, measured or
/// handed on to another such parameter: `(function, parameter position)` to verdict.
fn element_only_params(module: &LinModule) -> HashMap<(FuncId, usize), bool> {
    let mut eo: HashMap<(FuncId, usize), bool> = HashMap::new();
    for f in &module.functions {
        if f.is_closure {
            continue;
        }
        for (p, (_, ty)) in f.params.iter().enumerate() {
            if is_flat_array(ty) {
                eo.insert((f.id, p), true);
            }
        }
    }
    loop {
        let mut changed = false;
        for f in &module.functions {
            let roots: HashMap<Temp, Key> = f
                .params
                .iter()
                .enumerate()
                .filter(|(p, _)| eo.get(&(f.id, *p)).copied() == Some(true))
                .map(|(p, (t, _))| (*t, Key::Param(p)))
                .collect();
            if roots.is_empty() {
                continue;
            }
            for (k, _) in violations(module, f, &roots, &eo) {
                if let Key::Param(p) = k {
                    eo.insert((f.id, p), false);
                    changed = true;
                }
            }
        }
        if !changed {
            return eo;
        }
    }
}

/// Whether `block` of `func` can reach itself: a block that runs more than once must not hold the
/// one-time initialisation of a static array.
fn block_in_cycle(func: &LinFunction, block: BlockId) -> bool {
    let succs = |b: BlockId| -> Vec<BlockId> {
        match func.block(b).map(|b| &b.terminator) {
            Some(Terminator::Jump(t)) => vec![*t],
            Some(Terminator::CondJump { then_block, else_block, .. }) => vec![*then_block, *else_block],
            Some(Terminator::Switch { cases, default, .. }) => cases.iter().map(|(_, b)| *b).chain(std::iter::once(*default)).collect(),
            _ => vec![],
        }
    };
    let mut seen: HashSet<BlockId> = HashSet::new();
    let mut work = succs(block);
    while let Some(b) = work.pop() {
        if b == block {
            return true;
        }
        if seen.insert(b) {
            work.extend(succs(b));
        }
    }
    false
}

struct Candidate {
    slot: usize,
    func: FuncId,
    dst: Temp,
    elem_ty: Type,
    len: usize,
}

/// Choose the static arrays of the entry module `module`.
pub fn analyze(module: &LinModule) -> StaticArrays {
    if disabled() {
        return StaticArrays::default();
    }
    let mut sets: HashMap<usize, Vec<(FuncId, BlockId, Temp, Type)>> = HashMap::new();
    for f in &module.functions {
        for blk in &f.blocks {
            for ins in &blk.instructions {
                if let Instruction::GlobalValSet { slot, value, ty, .. } = ins {
                    if matches!(ty, Type::Array(_)) {
                        sets.entry(*slot).or_default().push((f.id, blk.id, *value, ty.clone()));
                    }
                }
            }
        }
    }
    let mut verdicts: HashMap<usize, Result<(), String>> = HashMap::new();
    let mut cands: Vec<Candidate> = Vec::new();
    let mut slots: Vec<usize> = sets.keys().copied().collect();
    slots.sort();
    for slot in slots {
        let v = &sets[&slot];
        let reject = |why: &str, verdicts: &mut HashMap<usize, Result<(), String>>| {
            verdicts.insert(slot, Err(why.to_string()));
        };
        if v.len() != 1 {
            reject("stored more than once", &mut verdicts);
            continue;
        }
        let (fid, bid, value, ty) = &v[0];
        if *fid != FuncId(0) {
            reject("not stored by the module initialiser", &mut verdicts);
            continue;
        }
        let Type::Array(elem) = ty else { continue };
        if FlatElemKind::from_type(elem).is_none() {
            reject("elements are not flat scalars", &mut verdicts);
            continue;
        }
        let func = module.function(*fid).unwrap();
        if block_in_cycle(func, *bid) {
            reject("initialised inside a loop", &mut verdicts);
            continue;
        }
        let mut lit = None;
        for ins in func.blocks.iter().flat_map(|b| b.instructions.iter()) {
            if let Instruction::MakeArray { dst, elements, spreads, elem_ty } = ins {
                if dst == value {
                    lit = Some((elements.len(), spreads.is_empty(), elem_ty.clone()));
                }
            }
        }
        let Some((len, no_spreads, elem_ty)) = lit else {
            reject("not an array literal", &mut verdicts);
            continue;
        };
        if !no_spreads {
            reject("literal has a spread", &mut verdicts);
        } else if len == 0 {
            reject("literal is empty", &mut verdicts);
        } else if len > MAX_LEN {
            reject(&format!("literal has {len} elements, more than the static limit of {MAX_LEN}"), &mut verdicts);
        } else if elem_ty != **elem {
            reject("literal element type differs from the declared one", &mut verdicts);
        } else {
            cands.push(Candidate { slot, func: *fid, dst: *value, elem_ty, len });
        }
    }
    // One literal stored under several globals (`val ys = xs` forwards the literal's temp) is one
    // object with several names, so none of the names may be static.
    let mut shared: HashMap<usize, String> = HashMap::new();
    for c in &cands {
        if cands.iter().any(|o| o.slot != c.slot && o.func == c.func && o.dst == c.dst) {
            shared.insert(c.slot, "one array literal is stored under several globals".to_string());
        }
    }
    let by_slot: HashMap<usize, &Candidate> = cands.iter().map(|c| (c.slot, c)).collect();
    let eo = element_only_params(module);
    let mut rejected: HashMap<usize, String> = shared;
    for f in &module.functions {
        let mut roots: HashMap<Temp, Key> = HashMap::new();
        for ins in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
            match ins {
                Instruction::GlobalValGet { dst, slot, .. } if by_slot.contains_key(slot) => {
                    roots.insert(*dst, Key::Slot(*slot));
                }
                Instruction::MakeArray { dst, .. } => {
                    if let Some(c) = cands.iter().find(|c| c.func == f.id && c.dst == *dst) {
                        roots.insert(*dst, Key::Slot(c.slot));
                    }
                }
                _ => {}
            }
        }
        if roots.is_empty() {
            continue;
        }
        for (k, why) in violations(module, f, &roots, &eo) {
            if let Key::Slot(s) = k {
                rejected.entry(s).or_insert(why);
            }
        }
    }
    let mut out = StaticArrays::default();
    for c in &cands {
        match rejected.get(&c.slot) {
            Some(why) => {
                verdicts.insert(c.slot, Err(format!("used by: {why}")));
            }
            None => {
                verdicts.insert(c.slot, Ok(()));
                out.slots.insert(c.slot, StaticArray { elem_ty: c.elem_ty.clone(), len: c.len });
                out.inits.insert((c.func, c.dst), c.slot);
            }
        }
    }
    if report_on() {
        let mut keys: Vec<_> = verdicts.keys().copied().collect();
        keys.sort();
        for s in keys {
            match &verdicts[&s] {
                Ok(()) => {
                    let a = &out.slots[&s];
                    eprintln!("[static_array] slot {s}: static, {:?}[{}]", a.elem_ty, a.len);
                }
                Err(why) => eprintln!("[static_array] slot {s}: heap array, {why}"),
            }
        }
    }
    out
}
