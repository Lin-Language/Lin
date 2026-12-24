//! Which sum-array element reads may skip their form checks (issue #883, scoped A5).
//!
//! An `S[]` over a sum type usually holds packed nodes of `S`, but not always: an array that came
//! from `fromJson`, a checked `AnyVal` unbox, a thread transfer, a `Shared`, `groupBy` or `entries`
//! holds its elements as maps, and a write through a dynamically typed alias can put a map into any
//! array. A read therefore tests the element's form and falls back to a general runtime read.
//!
//! This pass finds the reads whose array is known to hold only packed nodes, from what the module
//! itself shows. A module-level `val` qualifies when
//!
//! - it is assigned exactly once, an immutable slot, from an array literal with no spread, every
//!   element of which the literal stores as a packed node of the array's sum type, and
//! - every use of that literal, and of every read of the slot anywhere in the module, is one of:
//!   the object of an element read, a refcount instruction, a copy to another temp under the same
//!   rule, or the slot's one store.
//!
//! The array then never reaches code that could store into it or alias it under another type: it is
//! not passed, returned, captured, stored in a container, coerced or written. A module's slots are
//! reached only by its own `GlobalValGet` / `GlobalValSet` (an exported value is handed out by a
//! wrapper function, whose `Return` is a disqualifying use), so the module's IR is the whole story.
//!
//! `LIN_VERIFY_ARRAY_FORM=1` compiles the checks back in and aborts if a trusted read misses.

use std::collections::{HashMap, HashSet};

use lin_check::types::Type;

use crate::ir::*;
use crate::liveness::{instr_use_def, terminator_uses};

fn sum_array_elem(ty: &Type) -> Option<&Type> {
    match ty {
        Type::Array(elem) if crate::repr::sum_type_eligible(elem) => Some(elem),
        _ => None,
    }
}

/// The array-literal elements stored keep-packed. A packed sum node coerced to a box solely to be an
/// element of an array literal of that sum type is stored as the node itself (`TAG_SUMNODE`) instead of
/// being materialised to a map: the box is consumed only by the `MakeArray` move and its shell free.
/// Codegen stores exactly these elements keep-packed, and every other boxed element as it arrives.
pub fn keep_packed_literal_elems(func: &LinFunction) -> HashSet<Temp> {
    let mut uses: HashMap<Temp, usize> = HashMap::new();
    let mut arr_elem_uses: HashMap<Temp, usize> = HashMap::new();
    let mut shell_frees: HashMap<Temp, usize> = HashMap::new();
    for blk in &func.blocks {
        for ins in &blk.instructions {
            for t in crate::substr_map_fuse::temps_used(ins) {
                *uses.entry(t).or_insert(0) += 1;
            }
            match ins {
                Instruction::MakeArray { dst, elements, .. } => {
                    if matches!(func.temp_types.get(dst), Some(Type::Array(_))) {
                        for e in elements {
                            *arr_elem_uses.entry(*e).or_insert(0) += 1;
                        }
                    }
                }
                Instruction::FreeBoxShell { val } => {
                    *shell_frees.entry(*val).or_insert(0) += 1;
                }
                _ => {}
            }
        }
        for t in terminator_uses(&blk.terminator) {
            *uses.entry(t).or_insert(0) += 1;
        }
    }
    let mut set = HashSet::new();
    for blk in &func.blocks {
        let coerces: HashMap<Temp, (Temp, &Type)> = blk
            .instructions
            .iter()
            .rev()
            .filter_map(|i| match i {
                Instruction::Coerce { dst, src, from_ty, .. } => Some((*dst, (*src, from_ty))),
                _ => None,
            })
            .collect();
        for ins in &blk.instructions {
            if let Instruction::MakeArray { dst, elements, .. } = ins {
                let Some(Type::Array(arr_elem)) = func.temp_types.get(dst) else { continue };
                for e in elements {
                    let used = uses.get(e).copied().unwrap_or(0);
                    if arr_elem_uses.get(e).copied() != Some(1) || used != 1 + shell_frees.get(e).copied().unwrap_or(0) {
                        continue;
                    }
                    if let Some(&(src, from_ty)) = coerces.get(e) {
                        if func.repr_of(src).sumnode_sum_ty().is_some()
                            && func.repr_of(*e).sumnode_sum_ty().is_none()
                            && Type::sum_type_eligible(from_ty)
                            && Type::same_sum_tags(arr_elem, from_ty)
                        {
                            set.insert(*e);
                        }
                    }
                }
            }
        }
    }
    set
}

/// Whether codegen stores element `e` of a sum-array literal as a packed node: a keep-packed coerce,
/// a node, or a boxed value, which the literal projects to a node once (a box that holds no variant of
/// the sum faults there). A packed record or a nullable node is stored as it is.
fn literal_elem_becomes_node(func: &LinFunction, e: Temp, keep_packed: &HashSet<Temp>) -> bool {
    let r = func.repr_of(e);
    keep_packed.contains(&e) || r.sumnode_sum_ty().is_some() || matches!(r, crate::repr::Repr::Boxed(_))
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Origin {
    Local(FuncId, Temp),
    Slot(usize),
    Param(FuncId, usize),
}

/// Whether `e` is stored into an array of sum type `arr_elem` by `Push` as a packed node: a node of
/// the same sum, or a boxed sum value, which the push projects to a node first.
fn push_elem_becomes_node(func: &LinFunction, e: Temp, arr_elem: &Type) -> bool {
    let r = func.repr_of(e);
    (r.sumnode_sum_ty().is_some() || matches!(r, crate::repr::Repr::Boxed(_)))
        && func.temp_types.get(&e).is_some_and(|t| Type::sum_type_eligible(t) && Type::same_sum_tags(arr_elem, t))
}

/// The element reads of `module` that need no form check: `(function, Index dst)`.
pub fn trusted_sum_reads(module: &LinModule) -> HashSet<(FuncId, Temp)> {
    let mut stores: HashMap<usize, u32> = HashMap::new();
    let mut slot_ok: HashMap<usize, bool> = HashMap::new();
    for func in &module.functions {
        for block in &func.blocks {
            for instr in &block.instructions {
                if let Instruction::GlobalValSet { slot, ty, immutable, .. } = instr {
                    *stores.entry(*slot).or_insert(0) += 1;
                    if !(*immutable && sum_array_elem(ty).is_some()) {
                        slot_ok.insert(*slot, false);
                    }
                }
            }
        }
    }
    let mut bad_slots: HashSet<usize> = stores
        .iter()
        .filter(|(s, n)| **n != 1 || slot_ok.get(s) == Some(&false))
        .map(|(s, _)| *s)
        .collect();
    let candidate = |s: &usize| stores.contains_key(s);

    let mut violated: HashSet<Origin> = HashSet::new();
    let mut sinks: Vec<(Origin, usize)> = Vec::new();
    let mut passes: Vec<(Origin, Origin)> = Vec::new();
    let by_name: HashMap<&str, &LinFunction> =
        module.functions.iter().filter_map(|f| f.name.as_deref().filter(|n| !n.is_empty()).map(|n| (n, f))).collect();
    let mut reads: Vec<(Origin, FuncId, Temp)> = Vec::new();

    for func in &module.functions {
        let keep_packed = keep_packed_literal_elems(func);
        let mut defs: HashMap<Temp, u32> = HashMap::new();
        for block in &func.blocks {
            for instr in &block.instructions {
                for d in instr_use_def(instr).1 {
                    *defs.entry(d).or_insert(0) += 1;
                }
            }
        }
        let single = |t: &Temp| defs.get(t).copied().unwrap_or(0) == 1;

        let mut holds: HashMap<Temp, Origin> = HashMap::new();
        for (i, (t, ty)) in func.params.iter().enumerate() {
            if !func.is_closure && sum_array_elem(ty).is_some() && !defs.contains_key(t) {
                holds.insert(*t, Origin::Param(func.id, i));
            }
        }
        for block in &func.blocks {
            for instr in &block.instructions {
                match instr {
                    Instruction::MakeArray { dst, elements, spreads, .. }
                        if spreads.is_empty()
                            && single(dst)
                            && func.temp_types.get(dst).is_some_and(|t| sum_array_elem(t).is_some())
                            && elements.iter().all(|e| literal_elem_becomes_node(func, *e, &keep_packed)) =>
                    {
                        holds.insert(*dst, Origin::Local(func.id, *dst));
                    }
                    Instruction::CallIntrinsic { dst, intrinsic: Intrinsic::ArrayAlloc, ret_ty, .. }
                        if single(dst) && sum_array_elem(ret_ty).is_some() =>
                    {
                        holds.insert(*dst, Origin::Local(func.id, *dst));
                    }
                    _ => {}
                }
            }
        }
        // A copy can precede its source in block order only across a back edge; iterate to a fixpoint.
        loop {
            let before = holds.len();
            for block in &func.blocks {
                for instr in &block.instructions {
                    match instr {
                        Instruction::GlobalValGet { dst, slot, ty, .. }
                            if candidate(slot) && single(dst) && sum_array_elem(ty).is_some() =>
                        {
                            holds.insert(*dst, Origin::Slot(*slot));
                        }
                        Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } if single(dst) => {
                            if let Some(o) = holds.get(src).copied() {
                                holds.insert(*dst, o);
                            }
                        }
                        _ => {}
                    }
                }
            }
            if holds.len() == before {
                break;
            }
        }
        // A copy whose destination is defined more than once is not a holder, and its source escapes.
        for block in &func.blocks {
            for instr in &block.instructions {
                if let Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } = instr {
                    if !single(dst) {
                        if let Some(o) = holds.get(src) {
                            violated.insert(*o);
                        }
                    }
                }
                if let Instruction::GlobalValSet { slot, value, .. } = instr {
                    if !holds.contains_key(value) {
                        bad_slots.insert(*slot);
                    }
                }
            }
        }
        if holds.is_empty() {
            continue;
        }
        for block in &func.blocks {
            for instr in &block.instructions {
                let (uses, _) = instr_use_def(instr);
                for t in &uses {
                    let Some(origin) = holds.get(t).copied() else { continue };
                    let allowed = match instr {
                        Instruction::Index { object, key, obj_ty, .. } => object == t && key != t && sum_array_elem(obj_ty).is_some(),
                        Instruction::Retain { .. } | Instruction::Release { .. } => true,
                        Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => src == t && holds.contains_key(dst),
                        Instruction::GlobalValSet { slot, value, .. } if value == t => {
                            sinks.push((origin, *slot));
                            !matches!(origin, Origin::Param(..))
                        }
                        Instruction::CallIntrinsic { intrinsic: Intrinsic::Length, args, .. } => args.len() == 1,
                        Instruction::Call { callee, args, .. } => {
                            let target = match callee {
                                CallTarget::Direct(id) => module.function(*id),
                                CallTarget::Named(n) => by_name.get(n.as_str()).copied(),
                                CallTarget::Indirect(_) => None,
                            };
                            match target {
                                Some(g) if !g.is_closure && g.params.len() == args.len() && !matches!(callee, CallTarget::Indirect(_)) => {
                                    let mut all = true;
                                    for (j, a) in args.iter().enumerate() {
                                        if a == t {
                                            if sum_array_elem(&g.params[j].1).is_some() {
                                                passes.push((origin, Origin::Param(g.id, j)));
                                            } else {
                                                all = false;
                                            }
                                        }
                                    }
                                    all
                                }
                                _ => false,
                            }
                        }
                        Instruction::CallIntrinsic { intrinsic: Intrinsic::Push, args, .. } => {
                            args.len() == 2
                                && args[0] == *t
                                && args[1] != *t
                                && func.temp_types.get(t).and_then(sum_array_elem).is_some_and(|el| push_elem_becomes_node(func, args[1], el))
                        }
                        _ => false,
                    };
                    if !allowed {
                        violated.insert(origin);
                    }
                }
                if let Instruction::Index { dst, object, obj_ty, result_ty, .. } = instr {
                    if let (Some(origin), Some(elem)) = (holds.get(object), sum_array_elem(obj_ty)) {
                        if Type::same_sum_tags(elem, result_ty) && !matches!(origin, Origin::Param(..)) {
                            reads.push((*origin, func.id, *dst));
                        }
                    }
                }
            }
            for t in terminator_uses(&block.terminator) {
                if let Some(origin) = holds.get(&t) {
                    violated.insert(*origin);
                }
            }
        }
    }

    // A slot stays trusted only while every array it holds is clean, and an array that is stored into
    // a slot is clean only while the slot stays trusted: both directions are propagated to a fixpoint.
    let mut dirty: HashSet<Origin> = violated;
    loop {
        let before = (dirty.len(), bad_slots.len());
        for o in dirty.clone() {
            if let Origin::Slot(s) = o {
                bad_slots.insert(s);
            }
        }
        for s in bad_slots.clone() {
            dirty.insert(Origin::Slot(s));
        }
        for (o, target) in &passes {
            if dirty.contains(target) {
                dirty.insert(*o);
            }
        }
        for (o, s) in &sinks {
            if dirty.contains(o) || bad_slots.contains(s) {
                dirty.insert(*o);
                dirty.insert(Origin::Slot(*s));
                bad_slots.insert(*s);
            }
        }
        if (dirty.len(), bad_slots.len()) == before {
            break;
        }
    }
    reads.into_iter().filter(|(o, _, _)| !dirty.contains(o)).map(|(_, f, d)| (f, d)).collect()
}
