//! Register-resident `Scalar | Object` unions (`Int64 | Error`).
//!
//! A union of exactly one fixed-width scalar and one object type is held as the pair
//! `{ i8 tag, i64 payload }` instead of a heap `TaggedVal*`: `tag` is the scalar's value tag or the
//! object's box tag, `payload` is the scalar's bits or the object pointer. The pair owns a +1 on the
//! payload exactly when the tag is not the scalar's, so a scalar costs no allocation and no release.
//!
//! The pair ABI is determined by the type alone: every function whose parameter or return type is
//! `Scalar | Object` takes or returns the pair. A temp is held as a pair (`Repr::FlatBox`) when every
//! definition can produce it and every use can consume it ([`flat_box_temps`]); any other temp of the
//! type stays a boxed `TaggedVal*`, converted once at its definition. A pair parameter with a use that
//! cannot consume it is read through a boxed twin cloned at entry.

use std::collections::HashSet;

use lin_check::types::Type;

use crate::ir::*;
use crate::repr::Repr;

/// The scalar member of `Scalar | Object` (either member order), or `None`.
pub fn flat_box_scalar(ty: &Type) -> Option<&Type> {
    let Type::Union(vs) = ty else { return None };
    match vs.as_slice() {
        [s, Type::Object { .. }] | [Type::Object { .. }, s] if matches!(s, Type::Int32 | Type::Int64 | Type::Float64) => Some(s),
        _ => None,
    }
}

fn same_scalar(a: Option<&Type>, b: Option<&Type>) -> bool {
    matches!((a.and_then(flat_box_scalar), b.and_then(flat_box_scalar)), (Some(x), Some(y)) if x == y)
}

fn is_object(t: &Type) -> bool {
    matches!(t, Type::Object { .. })
}

fn callee_has_lin_abi(callee: &CallTarget) -> bool {
    match callee {
        CallTarget::Direct(_) => true,
        CallTarget::Named(n) => crate::repr::has_pair_abi(n),
        CallTarget::Indirect(_) => false,
    }
}

fn violations(func: &LinFunction, instr: &Instruction, flat: &HashSet<Temp>, out: &mut Vec<Temp>) {
    let ty_of = |t: &Temp| func.temp_types.get(t);
    let f = |t: &Temp| flat.contains(t);
    match instr {
        Instruction::CloneBox { .. } => {}
        Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => {
            if f(dst) != f(src) || (f(dst) && !same_scalar(ty_of(dst), ty_of(src))) {
                out.push(*dst);
                out.push(*src);
            }
        }
        Instruction::Phi { dst, incomings, .. } => {
            for (t, _) in incomings {
                if f(dst) {
                    if !(f(t) && same_scalar(ty_of(t), ty_of(dst))) {
                        out.push(*dst);
                    }
                } else if f(t) {
                    out.push(*t);
                }
            }
        }
        Instruction::Coerce { dst, src, from_ty, to_ty } => {
            if f(dst) {
                let from_ok = flat_box_scalar(to_ty)
                    .map(|s| from_ty == s || is_object(from_ty) || same_scalar(Some(from_ty), Some(to_ty)))
                    .unwrap_or(false);
                if !from_ok || (f(src) && !same_scalar(ty_of(src), ty_of(dst))) {
                    out.push(*dst);
                }
            }
            if f(src) {
                let to_ok = flat_box_scalar(from_ty)
                    .map(|s| to_ty == s || is_object(to_ty) || same_scalar(Some(from_ty), Some(to_ty)))
                    .unwrap_or(false);
                let to_pair = same_scalar(Some(from_ty), Some(to_ty));
                if !to_ok || (to_pair && !f(dst)) {
                    out.push(*src);
                }
            }
        }
        Instruction::Call { dst, callee, args, ret_ty } => {
            if f(dst) && !(same_scalar(ty_of(dst), Some(ret_ty)) && callee_has_lin_abi(callee)) {
                out.push(*dst);
            }
            if !callee_has_lin_abi(callee) {
                out.extend(args.iter().filter(|a| f(a)).copied());
            }
            if let CallTarget::Indirect(t) = callee {
                if f(t) {
                    out.push(*t);
                }
            }
        }
        Instruction::IsType { .. } | Instruction::HasPattern { .. } | Instruction::MatchesSchema { .. } => {}
        Instruction::Retain { .. } | Instruction::Release { .. } => {}
        other => {
            let (uses, defs) = crate::liveness::instr_use_def(other);
            out.extend(uses.into_iter().chain(defs).filter(|t| f(t)));
        }
    }
}

fn terminator_violations(func: &LinFunction, term: &Terminator, flat: &HashSet<Temp>, out: &mut Vec<Temp>) {
    match term {
        Terminator::Return(Some(t)) => {
            if flat.contains(t) && !same_scalar(func.temp_types.get(t), Some(&func.ret_ty)) {
                out.push(*t);
            }
        }
        Terminator::CondJump { cond: t, .. } | Terminator::Switch { val: t, .. } => {
            if flat.contains(t) {
                out.push(*t);
            }
        }
        Terminator::TailCall { args, .. } => {
            for (i, a) in args.iter().enumerate() {
                let slot_flat = func.params.get(i).map(|(_, ty)| flat_box_scalar(ty).is_some()).unwrap_or(false);
                if flat.contains(a) && !slot_flat {
                    out.push(*a);
                }
            }
        }
        Terminator::Return(None) | Terminator::Jump(_) | Terminator::Unreachable => {}
    }
}

fn set_violations(func: &LinFunction, flat: &HashSet<Temp>) -> Vec<Temp> {
    let mut out = Vec::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            violations(func, instr, flat, &mut out);
        }
        terminator_violations(func, &block.terminator, flat, &mut out);
    }
    out
}

/// Parameters whose type is `Scalar | Object` are always pairs (the ABI is by type); every other
/// `Scalar | Object` temp that is defined by an instruction is a candidate.
fn candidates(func: &LinFunction) -> (HashSet<Temp>, HashSet<Temp>) {
    let params: HashSet<Temp> = func
        .params
        .iter()
        .filter(|(_, ty)| flat_box_scalar(ty).is_some())
        .map(|(t, _)| *t)
        .collect();
    let mut defined: HashSet<Temp> = HashSet::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            defined.extend(crate::liveness::instr_use_def(instr).1);
        }
    }
    let mut all = params.clone();
    all.extend(
        func.temp_types
            .iter()
            .filter(|(t, ty)| flat_box_scalar(ty).is_some() && defined.contains(t))
            .map(|(t, _)| *t),
    );
    (all, params)
}

/// Move every use of the pair parameter `p` to a boxed twin cloned at entry.
fn twin_param(func: &mut LinFunction, p: Temp) -> Temp {
    let ty = func.temp_types.get(&p).cloned().unwrap();
    let twin = Temp(func.temp_count);
    func.temp_count += 1;
    func.temp_types.insert(twin, ty.clone());
    for block in &mut func.blocks {
        for instr in &mut block.instructions {
            crate::rc_elide::substitute_temp_in_instr(instr, p, twin);
        }
        match &mut block.terminator {
            Terminator::Return(Some(t)) | Terminator::CondJump { cond: t, .. } | Terminator::Switch { val: t, .. } => {
                if *t == p {
                    *t = twin;
                }
            }
            Terminator::TailCall { args, .. } => {
                for a in args.iter_mut() {
                    if *a == p {
                        *a = twin;
                    }
                }
            }
            _ => {}
        }
    }
    func.blocks[0].insert_instruction(0, Instruction::CloneBox { dst: twin, src: p, ty }, None);
    twin
}

/// The temps of `func` held as pairs: the greatest set closed under [`violations`]. A pair parameter
/// with a use that cannot consume it is twinned, which can change the verdict on its neighbours, so
/// the analysis repeats until it is stable.
pub fn flat_box_temps(func: &mut LinFunction) -> HashSet<Temp> {
    let (mut flat, params) = candidates(func);
    loop {
        let bad = set_violations(func, &flat);
        if bad.is_empty() {
            return flat;
        }
        let mut twin: Vec<Temp> = Vec::new();
        for t in bad {
            if params.contains(&t) {
                if !twin.contains(&t) {
                    twin.push(t);
                }
            } else {
                flat.remove(&t);
            }
        }
        for p in twin {
            twin_param(func, p);
        }
    }
}

pub fn mark_flat_box(module: &mut LinModule) {
    for func in &mut module.functions {
        mark_flat_box_fn(func);
    }
}

pub fn mark_flat_box_fn(func: &mut LinFunction) {
    for (t, ty) in &func.params {
        func.temp_types.entry(*t).or_insert_with(|| ty.clone());
    }
    if !func.temp_types.values().any(|t| flat_box_scalar(t).is_some()) {
        return;
    }
    let mut flat = flat_box_temps(func);
    if flat.is_empty() {
        return;
    }
    adapt_boundaries(func, &mut flat);
    if func.repr.len() < func.temp_count as usize {
        func.repr.resize(func.temp_count as usize, Repr::boxed_opaque());
    }
    for t in &flat {
        let scalar = func.temp_types.get(t).and_then(flat_box_scalar).cloned().unwrap();
        func.repr[t.0 as usize] = Repr::FlatBox { scalar };
    }
}

fn fresh_temp(func: &mut LinFunction, ty: Type) -> Temp {
    let t = Temp(func.temp_count);
    func.temp_count += 1;
    func.temp_types.insert(t, ty);
    t
}

/// A packed sealed record entering a union that keeps it by pointer: the pair is the record's tag
/// and pointer with one retain, built directly with no box in between.
pub fn record_enters_pair_directly(func: &LinFunction, src: Temp, from_ty: &Type, to_ty: &Type) -> bool {
    to_ty.union_keeps_record_packed(from_ty)
        && Type::sealed_fields(from_ty).is_some()
        && func.repr.get(src.0 as usize).is_some_and(|r| r.packed_struct_fields().is_some())
}

/// Shape the IR around the pair temps. A pair built from an object that is not a packed record
/// ([`record_enters_pair_directly`]) goes through a boxed temp and a `CloneBox` (the box keeps its
/// own reference, released by the ownership pass), and a boxed temp passed where the callee takes a
/// pair is cloned into one.
fn adapt_boundaries(func: &mut LinFunction, flat: &mut HashSet<Temp>) {
    for bi in 0..func.blocks.len() {
        let old = std::mem::take(&mut func.blocks[bi].instructions);
        let mut spans = std::mem::take(&mut func.blocks[bi].instr_spans).into_iter();
        let mut out: Vec<Instruction> = Vec::with_capacity(old.len());
        let mut out_spans = Vec::with_capacity(old.len());
        for mut instr in old {
            let span = spans.next().flatten();
            if let Instruction::Coerce { dst, src, from_ty, to_ty } = &instr {
                if flat.contains(dst) && record_enters_pair_directly(func, *src, from_ty, to_ty) {
                    out.push(instr);
                    out_spans.push(span);
                    continue;
                }
            }
            match &mut instr {
                Instruction::Coerce { dst, from_ty, to_ty, .. } if flat.contains(dst) && is_object(from_ty) => {
                    let tmp = fresh_temp(func, to_ty.clone());
                    let (d, ty) = (*dst, to_ty.clone());
                    *dst = tmp;
                    out.push(instr);
                    out.push(Instruction::CloneBox { dst: d, src: tmp, ty });
                    out_spans.extend([span, span]);
                    continue;
                }
                _ => {}
            }
            out.push(instr);
            out_spans.push(span);
        }
        func.blocks[bi].instructions = out;
        func.blocks[bi].instr_spans = out_spans;
    }
}
