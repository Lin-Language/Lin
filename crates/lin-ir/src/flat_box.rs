//! Register-resident unions: `Scalar | Object` (`Int64 | Error`) and unions of heap types (`Acc | Error`).
//!
//! Such a value is held as the pair `{ i8 tag, i64 payload }` instead of a heap `TaggedVal*`: `tag` is
//! the value tag or box tag, `payload` is the scalar's bits or the object pointer. The pair owns a +1 on
//! the payload exactly when it holds an object, so it costs no allocation.
//!
//! For `Scalar | Object` the pair ABI is determined by the type alone. A function whose return type is a
//! union of heap types ([`is_heap_union`]) returns the pair when every value it returns is one it builds,
//! is passed or is handed as a pair, and a box when it returns one it already holds
//! ([`mark_flat_box`] decides this over the whole program). Parameters of such types stay boxed. A temp is held as a pair (`Repr::FlatBox`) when every
//! definition can produce it and every use can consume it ([`flat_box_temps`]); any other temp of the
//! type stays a boxed `TaggedVal*`, converted once at its definition. A pair parameter with a use that
//! cannot consume it is read through a boxed twin cloned at entry.

use std::collections::{HashMap, HashSet, VecDeque};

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

/// A member of a heap union that a pair's payload can point to, besides `Null`.
fn is_heap_member(t: &Type) -> bool {
    matches!(t, Type::Object { .. } | Type::Map { .. } | Type::Array(_) | Type::FixedArray(_) | Type::Str | Type::StrLit(_))
}

/// A union held as a `TaggedVal*` whose members, `Null` aside, are two or more heap types.
pub fn is_heap_union(ty: &Type) -> bool {
    let Type::Union(vs) = ty else { return false };
    let mut heap = vs.iter().filter(|v| !matches!(v, Type::Null));
    heap.clone().count() >= 2
        && heap.all(is_heap_member)
        && vs.iter().any(|v| matches!(v, Type::Object { .. } | Type::Map { .. } | Type::Array(_) | Type::FixedArray(_)))
        && crate::lower::is_union_ty(ty)
        && !crate::repr::sum_type_eligible(ty)
        && crate::repr::nullable_sum(ty).is_none()
}

/// Whether a function returning `ty` returns the pair.
pub fn returns_pair(ty: &Type) -> bool {
    flat_box_scalar(ty).is_some() || is_heap_union(ty)
}

/// Whether a pair of type `a` is a pair of type `b` as it stands.
fn same_pair(a: Option<&Type>, b: Option<&Type>) -> bool {
    let (Some(a), Some(b)) = (a, b) else { return false };
    match (flat_box_scalar(a), flat_box_scalar(b)) {
        (Some(x), Some(y)) => x == y,
        (None, None) => a == b && is_heap_union(a),
        _ => false,
    }
}

/// Whether coercing a pair of type `from` into the pair type `to` leaves it as it is: the same pair, or a
/// heap union whose box would be passed on unchanged.
fn passes_as_pair(from: &Type, to: &Type) -> bool {
    same_pair(Some(from), Some(to)) || is_heap_union(from) && returns_pair(to) && crate::lower::aliases_source(from, to)
}

/// Whether the boxed value `t` is a parameter's box that can be cloned straight into a pair of heap union
/// `to`, which takes a reference and allocates nothing. (A box the function owns is moved into the pair.)
fn clones_into_pair(func: &LinFunction, t: Temp, to: Option<&Type>) -> bool {
    let (Some(from), Some(to)) = (func.temp_types.get(&t), to) else { return false };
    if !func.params.iter().any(|(p, _)| *p == t) {
        return false;
    }
    matches!(from, Type::Union(_)) && is_heap_union(to) && passes_as_pair(from, to)
}

/// Whether a value of type `member` can enter a pair of type `union` from its own representation.
fn enters_pair(member: &Type, union: &Type) -> bool {
    match flat_box_scalar(union) {
        Some(s) => member == s || matches!(member, Type::Object { .. }),
        None => is_heap_union(union) && (is_heap_member(member) || matches!(member, Type::Null)),
    }
}

/// Whether a pair of type `union` can be read as `member` without a box.
fn leaves_pair(union: &Type, member: &Type) -> bool {
    match flat_box_scalar(union) {
        Some(s) => member == s || matches!(member, Type::Object { .. }),
        None => is_heap_union(union) && is_heap_member(member),
    }
}

fn callee_has_lin_abi(callee: &CallTarget) -> bool {
    match callee {
        CallTarget::Direct(_) => true,
        CallTarget::Named(n) => crate::repr::has_pair_abi(n),
        CallTarget::Indirect(_) => false,
    }
}

fn violations(func: &LinFunction, instr: &Instruction, flat: &HashSet<Temp>, boxed: &BoxedReturns, out: &mut Vec<Temp>) {
    let ty_of = |t: &Temp| func.temp_types.get(t);
    let f = |t: &Temp| flat.contains(t);
    match instr {
        Instruction::CloneBox { .. } => {}
        Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => {
            if f(dst) != f(src) || (f(dst) && !same_pair(ty_of(dst), ty_of(src))) {
                out.push(*dst);
                out.push(*src);
            }
        }
        Instruction::Phi { dst, incomings, .. } => {
            for (t, _) in incomings {
                if f(dst) {
                    let cloned_on_edge = !f(t) && clones_into_pair(func, *t, ty_of(dst));
                    if !(cloned_on_edge || f(t) && same_pair(ty_of(t), ty_of(dst))) {
                        out.push(*dst);
                    }
                } else if f(t) {
                    out.push(*t);
                }
            }
        }
        Instruction::Coerce { dst, src, from_ty, to_ty } => {
            if f(dst) {
                let from_ok = enters_pair(from_ty, to_ty) || passes_as_pair(from_ty, to_ty);
                if !from_ok || (f(src) && !passes_as_pair(from_ty, to_ty)) {
                    out.push(*dst);
                }
            }
            if f(src) {
                let to_pair = passes_as_pair(from_ty, to_ty);
                let to_ok = leaves_pair(from_ty, to_ty) || to_pair;
                if !to_ok || (to_pair && !f(dst)) {
                    out.push(*src);
                }
            }
        }
        Instruction::Call { dst, callee, args, ret_ty } => {
            if f(dst) && !(same_pair(ty_of(dst), Some(ret_ty)) && callee_has_lin_abi(callee) && !boxed.has(callee)) {
                out.push(*dst);
            }
            let takes_pair = |a: &Temp| callee_has_lin_abi(callee) && ty_of(a).is_some_and(|t| flat_box_scalar(t).is_some());
            out.extend(args.iter().filter(|a| f(a) && !takes_pair(a)).copied());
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
            if flat.contains(t) && (func.boxed_return || !func.temp_types.get(t).is_some_and(|ty| passes_as_pair(ty, &func.ret_ty))) {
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

fn set_violations(func: &LinFunction, flat: &HashSet<Temp>, boxed: &BoxedReturns) -> Vec<Temp> {
    let mut out = Vec::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            violations(func, instr, flat, boxed, &mut out);
        }
        terminator_violations(func, &block.terminator, flat, &mut out);
    }
    out
}

/// Parameters whose type is `Scalar | Object` are always pairs (the ABI is by type); every other temp of a
/// pair type that is defined by an instruction is a candidate.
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
            .filter(|(t, ty)| returns_pair(ty) && defined.contains(t) && !func.params.iter().any(|(p, _)| p == *t))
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

/// The temps of a function held as pairs, and its pair parameters with a use that cannot consume one.
struct Pairs {
    flat: HashSet<Temp>,
    /// In the order found; each is read through a boxed twin ([`twin_param`]).
    twinned: Vec<Temp>,
}

/// The greatest set of temps closed under [`violations`]. A pair parameter is always a pair; its uses
/// that cannot consume it count as uses of its boxed twin, which is not one, so they are judged as if
/// the parameter were not.
fn pair_temps(func: &LinFunction, boxed: &BoxedReturns) -> Pairs {
    let (mut flat, params) = candidates(func);
    let mut twinned: Vec<Temp> = Vec::new();
    loop {
        let bad = set_violations(func, &flat, boxed);
        if bad.is_empty() {
            return Pairs { flat, twinned };
        }
        for t in bad {
            if flat.remove(&t) && params.contains(&t) {
                twinned.push(t);
            }
        }
    }
}

/// [`pair_temps`], with the boxed twins it calls for put into `func`.
fn flat_box_temps(func: &mut LinFunction, boxed: &BoxedReturns) -> HashSet<Temp> {
    let Pairs { mut flat, twinned } = pair_temps(func, boxed);
    for p in twinned {
        twin_param(func, p);
        flat.insert(p);
    }
    flat
}

/// Marks the functions that return boxes and holds every module's pairs; gives the symbols of those
/// functions. Pair returns are the greatest set in which every function [`returns_built_values`]: a
/// function is judged once, and again only when something it calls turns out to return a box.
pub fn mark_flat_box(modules: &mut [&mut LinModule]) -> HashSet<String> {
    for module in modules.iter_mut() {
        for func in &mut module.functions {
            declare_params(func);
        }
    }
    let (ids, names) = boxed_returns(modules);
    for (module, ids) in modules.iter_mut().zip(&ids) {
        let boxed = BoxedReturns { ids, names: &names };
        for func in &mut module.functions {
            func.boxed_return = ids.contains(&func.id);
            mark_flat_box_fn(func, &boxed);
        }
    }
    names
}

/// The functions that return boxes, by id in each module and by symbol.
fn boxed_returns(modules: &[&mut LinModule]) -> (Vec<HashSet<FuncId>>, HashSet<String>) {
    type At = (usize, usize);
    let mut work: VecDeque<At> = VecDeque::new();
    let mut named: HashMap<&str, Vec<At>> = HashMap::new();
    let mut callers_by_id: HashMap<(usize, FuncId), Vec<At>> = HashMap::new();
    let mut callers_by_name: HashMap<&str, Vec<At>> = HashMap::new();
    for (m, module) in modules.iter().enumerate() {
        for (f, func) in module.functions.iter().enumerate() {
            if !is_heap_union(&func.ret_ty) {
                continue;
            }
            work.push_back((m, f));
            if let Some(name) = &func.name {
                named.entry(name).or_default().push((m, f));
            }
            for instr in func.blocks.iter().flat_map(|b| &b.instructions) {
                match instr {
                    Instruction::Call { callee: CallTarget::Direct(id), .. } => callers_by_id.entry((m, *id)).or_default().push((m, f)),
                    Instruction::Call { callee: CallTarget::Named(n), .. } => callers_by_name.entry(n).or_default().push((m, f)),
                    _ => {}
                }
            }
        }
    }
    let mut waiting: HashSet<At> = work.iter().copied().collect();
    let mut ids: Vec<HashSet<FuncId>> = modules.iter().map(|_| HashSet::new()).collect();
    let mut names: HashSet<String> = HashSet::new();
    while let Some((m, f)) = work.pop_front() {
        waiting.remove(&(m, f));
        let func = &modules[m].functions[f];
        if ids[m].contains(&func.id) {
            continue;
        }
        let boxed = BoxedReturns { ids: &ids[m], names: &names };
        let keeps_box = func.name.as_ref().is_some_and(|n| names.contains(n))
            || !returns_built_values(func, &pair_temps(func, &boxed), &boxed);
        if !keeps_box {
            continue;
        }
        ids[m].insert(func.id);
        let mut again: Vec<At> = callers_by_id.get(&(m, func.id)).into_iter().flatten().copied().collect();
        if let Some(name) = &func.name {
            if names.insert(name.clone()) {
                again.extend(named.get(name.as_str()).into_iter().chain(callers_by_name.get(name.as_str())).flatten().copied());
            }
        }
        work.extend(again.into_iter().filter(|&at| waiting.insert(at)));
    }
    (ids, names)
}

fn declare_params(func: &mut LinFunction) {
    for (t, ty) in &func.params {
        func.temp_types.entry(*t).or_insert_with(|| ty.clone());
    }
}

fn mark_flat_box_fn(func: &mut LinFunction, boxed: &BoxedReturns) {
    if !func.temp_types.values().any(returns_pair) && !is_heap_union(&func.ret_ty) {
        return;
    }
    let mut flat = flat_box_temps(func, boxed);
    pair_up_boxed_edges(func, &mut flat);
    if flat.is_empty() {
        return;
    }
    adapt_boundaries(func, &mut flat);
    if func.repr.len() < func.temp_count as usize {
        func.repr.resize(func.temp_count as usize, Repr::boxed_opaque());
    }
    for t in &flat {
        let scalar = func.temp_types.get(t).and_then(flat_box_scalar).cloned();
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

/// A boxed value returned by a function that returns the pair of a heap union, or entering a pair phi of
/// one, is cloned into a pair where it is, so that no box is made only to be emptied into the pair.
fn pair_up_boxed_edges(func: &mut LinFunction, flat: &mut HashSet<Temp>) {
    let mut edges: Vec<(usize, Temp, Temp, Type)> = Vec::new();
    for bi in 0..func.blocks.len() {
        for ii in 0..func.blocks[bi].instructions.len() {
            let Instruction::Phi { dst, ty, incomings } = &func.blocks[bi].instructions[ii] else { continue };
            if !flat.contains(dst) || !is_heap_union(ty) {
                continue;
            }
            let (ty, mut incomings) = (ty.clone(), incomings.clone());
            for (t, pred) in &mut incomings {
                if !flat.contains(t) {
                    let r = fresh_temp(func, ty.clone());
                    let at = func.blocks.iter().position(|b| b.id == *pred).expect("phi predecessor");
                    edges.push((at, r, *t, ty.clone()));
                    *t = r;
                }
            }
            if let Instruction::Phi { incomings: slot, .. } = &mut func.blocks[bi].instructions[ii] {
                *slot = incomings;
            }
        }
    }
    if is_heap_union(&func.ret_ty) && !func.boxed_return {
        let ret = func.ret_ty.clone();
        for bi in 0..func.blocks.len() {
            let Terminator::Return(Some(t)) = func.blocks[bi].terminator else { continue };
            if !flat.contains(&t) && clones_into_pair(func, t, Some(&ret)) {
                let r = fresh_temp(func, ret.clone());
                edges.push((bi, r, t, ret.clone()));
                func.blocks[bi].terminator = Terminator::Return(Some(r));
            }
        }
    }
    for (at, dst, src, ty) in edges {
        let end = func.blocks[at].instructions.len();
        func.blocks[at].insert_instruction(end, Instruction::CloneBox { dst, src, ty }, None);
        flat.insert(dst);
    }
}

/// A value other than a sealed record entering a union that lists its type, whose box would hold the
/// value as it is: the pair is its tag and word, with one retain and no box.
pub fn heap_enters_pair_directly(from_ty: &Type, to_ty: &Type) -> bool {
    if !is_heap_union(to_ty) {
        return false;
    }
    let Type::Union(members) = to_ty else { return false };
    match from_ty {
        Type::Null => true,
        Type::Str | Type::StrLit(_) => members.iter().any(|m| m == from_ty || matches!(m, Type::Str)),
        Type::Map { .. } | Type::Array(_) => members.contains(from_ty),
        Type::Object { .. } => Type::sealed_fields(from_ty).is_none() && members.contains(from_ty),
        _ => false,
    }
}

/// A packed sealed record entering a union that holds it as a map, such as one that lists an open
/// record: the pair owns the map built from it.
pub fn record_enters_pair_as_map(func: &LinFunction, src: Temp, from_ty: &Type, to_ty: &Type) -> bool {
    is_heap_union(to_ty)
        && !to_ty.union_keeps_record_packed(from_ty)
        && Type::sealed_fields(from_ty).is_some()
        && func.repr.get(src.0 as usize).is_some_and(|r| r.packed_struct_fields().is_some())
}

fn enters_pair_directly(func: &LinFunction, src: Temp, from_ty: &Type, to_ty: &Type) -> bool {
    record_enters_pair_directly(func, src, from_ty, to_ty)
        || record_enters_pair_as_map(func, src, from_ty, to_ty)
        || heap_enters_pair_directly(from_ty, to_ty)
}

/// The functions that hand back a union of heap types as a box, not as a pair: by id in the module at
/// hand, and by symbol across modules.
struct BoxedReturns<'a> {
    ids: &'a HashSet<FuncId>,
    names: &'a HashSet<String>,
}

impl BoxedReturns<'_> {
    fn has(&self, callee: &CallTarget) -> bool {
        match callee {
            CallTarget::Direct(id) => self.ids.contains(id),
            CallTarget::Named(n) => self.names.contains(n),
            CallTarget::Indirect(_) => false,
        }
    }
}

/// Whether every value `func` returns is one it builds, is passed, or is handed as a pair. A function
/// that returns a box it already holds (read from a map, a list, a field or a global, or given back by
/// a function value) keeps returning boxes, since a pair would have its caller allocate a second one.
fn returns_built_values(func: &LinFunction, pairs: &Pairs, boxed: &BoxedReturns) -> bool {
    let mut defs: HashMap<Temp, &Instruction> = HashMap::new();
    let mut work: Vec<Temp> = Vec::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            for d in crate::liveness::instr_use_def(instr).1 {
                defs.insert(d, instr);
            }
        }
        if let Terminator::Return(Some(t)) = block.terminator {
            work.push(t);
        }
    }
    let is_param = |t: &Temp| func.params.iter().any(|(p, _)| p == t);
    let mut seen: HashSet<Temp> = HashSet::new();
    while let Some(t) = work.pop() {
        if !seen.insert(t) || is_param(&t) && !pairs.twinned.contains(&t) {
            continue;
        }
        if is_param(&t) || !pairs.flat.contains(&t) {
            return false;
        }
        match defs.get(&t) {
            Some(Instruction::Copy { src, .. } | Instruction::Bind { src, .. }) => work.push(*src),
            Some(Instruction::Phi { incomings, .. }) => work.extend(incomings.iter().map(|(t, _)| *t)),
            Some(Instruction::Coerce { src, from_ty, to_ty, .. }) if pairs.flat.contains(src) && passes_as_pair(from_ty, to_ty) => {
                work.push(*src)
            }
            Some(Instruction::Coerce { src, from_ty, to_ty, .. }) if enters_pair_directly(func, *src, from_ty, to_ty) => {}
            Some(Instruction::Call { callee, .. }) if !boxed.has(callee) => {}
            Some(Instruction::CloneBox { src, .. }) if is_param(src) => {}
            _ => return false,
        }
    }
    true
}

/// Shape the IR around the pair temps. A pair built from an object that is not a packed record
/// ([`record_enters_pair_directly`]) or another value of a member's type ([`heap_enters_pair_directly`]) goes
/// through a boxed temp and a `CloneBox` (the box keeps its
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
                if flat.contains(dst) && !flat.contains(src) && passes_as_pair(from_ty, to_ty) {
                    out.push(Instruction::CloneBox { dst: *dst, src: *src, ty: to_ty.clone() });
                    out_spans.push(span);
                    continue;
                }
                if flat.contains(dst) && enters_pair_directly(func, *src, from_ty, to_ty) {
                    out.push(instr);
                    out_spans.push(span);
                    continue;
                }
            }
            match &mut instr {
                Instruction::Coerce { dst, from_ty, to_ty, .. }
                    if flat.contains(dst) && enters_pair(from_ty, to_ty) && flat_box_scalar(to_ty) != Some(from_ty) =>
                {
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
