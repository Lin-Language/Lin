//! Destination-passing style for small fresh records with heap fields (issue #589, stage 2).
//!
//! A function that returns a record it just built (`parse*` returning `Cursor { node, pos }`)
//! heap-allocates it, and its caller reads a field or two and drops it. For such a function `f`
//! this pass adds a second entry `f$dps(dest, params...)` that builds the record into storage the
//! caller provides and returns nothing. A caller whose result record provably does not outlive the
//! call keeps that storage in an entry-block alloca instead of the heap.
//!
//! # The fresh-record fact
//!
//! `f` qualifies when its return type is a sealed record with at least one heap field and every
//! returned temp's carry class (`Copy` / `Bind` / `Phi` / layout-identical `Coerce`) is defined only
//! by record literals of that layout in `f` or by calls of other qualifying functions, contains no
//! parameter, and is used for nothing but field reads, reference counting and the `Return`. Such a
//! record is built in `f`, has no other alias, and is owned by whoever receives it. The fact is a
//! greatest fixed point over the call graph (a self tail call preserves it). It is computed for the
//! whole program before any module is lowered further, by name, and carried in the fact map as
//! `DPS_FACT_PREFIX + name`.
//!
//! # The clone
//!
//! `f$dps` is a copy of `f` with a leading `dest` parameter and no return value: the record
//! literals of the returned class construct into `dest` (`MakeObject { stack: true }` with fields,
//! inside a `$dps` function), a call that produced the returned class passes `dest` on, a `Return`
//! returns nothing and a self tail call forwards `dest`. Reference counting is untouched: `dest`
//! starts with refcount 1, which is the +1 the original returned.
//!
//! # The caller
//!
//! A call of a qualifying function whose result class is closed (no parameter, no `Phi`, no other
//! definition, uses limited to field reads, reference counting and carries) becomes
//! `dst = MakeObject { fields: [], stack: true }` (an entry-block alloca with a full header and zeroed
//! payload) followed by `f$dps(dst, args...)`. `dst` then behaves as the owned heap record it
//! replaces: its `Release` at zero runs the generated drop, which skips the free because the header
//! size of a stack-resident record is 0.
//!
//! Anything doubtful keeps the heap path.

use std::collections::{HashMap, HashSet};

use lin_check::types::Type;

use crate::carry::UnionFind;
use crate::ir::*;
use crate::liveness::instr_use_def;

/// Suffix of the destination-passing entry of a function.
pub const DPS_SUFFIX: &str = "$dps";
/// Key prefix of the fresh-record facts in the whole-program fact map.
pub const DPS_FACT_PREFIX: &str = "\0dps:";

static DISABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Payload of the unwind raised when the post-RC check of a fresh-record function disagrees with the
/// pre-RC fact its callers were already compiled against. The compile driver catches it and compiles the
/// program again with destination passing off ([`disable`]), so an imprecision costs speed, never a build.
pub struct Mismatch(pub String);

/// Turn the pass off for the rest of the process (every later compile keeps the heap path).
pub fn disable() {
    DISABLED.store(true, std::sync::atomic::Ordering::Relaxed);
}

fn disabled() -> bool {
    DISABLED.load(std::sync::atomic::Ordering::Relaxed) || std::env::var_os("LIN_NO_DPS").is_some()
}

/// True for the name of a destination-passing entry.
pub fn is_dps_name(name: &str) -> bool {
    name.ends_with(DPS_SUFFIX)
}

/// A sealed record with at least one heap (or tagged) field: the records whose generated drop
/// function exists and which a stack-resident (header size 0) block can be dropped through.
pub fn is_dps_record_type(ty: &Type) -> bool {
    match Type::sealed_fields(ty) {
        Some(fields) => fields.values().any(|t| !t.is_sealed_scalar_field()),
        None => false,
    }
}

/// The temps of the stack shells that are never retained: each holds its record's only reference, so
/// its release is the record's death and can release the heap fields without reading the header.
pub fn exclusive_shells(func: &LinFunction) -> HashSet<Temp> {
    let mut uf = build_classes(func);
    let mut shells: HashSet<u32> = HashSet::new();
    let mut defs: HashMap<u32, usize> = HashMap::new();
    let mut tainted: HashSet<u32> = HashSet::new();
    for (t, _) in &func.params {
        tainted.insert(uf.find(*t));
    }
    for block in &func.blocks {
        for instr in &block.instructions {
            let (uses, ds) = instr_use_def(instr);
            match instr {
                Instruction::MakeObject { dst, fields, stack: true, ty, .. } if fields.is_empty() && is_dps_record_type(ty) => {
                    shells.insert(uf.find(*dst));
                }
                Instruction::Phi { .. } => {
                    for t in uses.iter().chain(ds.iter()) {
                        tainted.insert(uf.find(*t));
                    }
                }
                _ => {}
            }
            if !is_carry(instr) {
                for d in &ds {
                    *defs.entry(uf.find(*d)).or_default() += 1;
                }
            }
            let allowed = matches!(instr, Instruction::Call { .. }) || (is_read_or_rc(instr) && !matches!(instr, Instruction::Retain { .. }));
            if !allowed {
                for u in &uses {
                    tainted.insert(uf.find(*u));
                }
            }
        }
        match &block.terminator {
            Terminator::Return(Some(t)) => {
                tainted.insert(uf.find(*t));
            }
            Terminator::TailCall { args, .. } => {
                for a in args {
                    tainted.insert(uf.find(*a));
                }
            }
            _ => {}
        }
    }
    (0..func.temp_count)
        .map(Temp)
        .filter(|t| {
            let root = uf.find(*t);
            shells.contains(&root) && !tainted.contains(&root) && defs.get(&root) == Some(&1)
        })
        .collect()
}

fn id_names(module: &LinModule) -> HashMap<FuncId, String> {
    module.functions.iter().filter_map(|f| f.name.clone().map(|n| (f.id, n))).collect()
}

fn callee_name(callee: &CallTarget, id_name: &HashMap<FuncId, String>) -> Option<String> {
    match callee {
        CallTarget::Direct(id) => id_name.get(id).cloned(),
        CallTarget::Named(n) => Some(n.clone()),
        CallTarget::Indirect(_) => None,
    }
}

fn carry_coerce(from: &Type, to: &Type) -> bool {
    is_dps_record_type(from) && is_dps_record_type(to) && from.layout_eq(to)
}

fn build_classes(func: &LinFunction) -> UnionFind {
    let mut uf = UnionFind::new(func.temp_count);
    for block in &func.blocks {
        for instr in &block.instructions {
            match instr {
                Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => uf.union(*dst, *src),
                Instruction::Phi { dst, incomings, .. } => {
                    for (t, _) in incomings {
                        uf.union(*dst, *t);
                    }
                }
                Instruction::Coerce { dst, src, from_ty, to_ty } if carry_coerce(from_ty, to_ty) => uf.union(*dst, *src),
                _ => {}
            }
        }
    }
    uf
}

fn is_carry(instr: &Instruction) -> bool {
    match instr {
        Instruction::Copy { .. } | Instruction::Bind { .. } | Instruction::Phi { .. } => true,
        Instruction::Coerce { from_ty, to_ty, .. } => carry_coerce(from_ty, to_ty),
        _ => false,
    }
}

/// An instruction that may use a record of a closed class without letting it outlive its owner:
/// a field read, reference counting, or a carry.
fn is_read_or_rc(instr: &Instruction) -> bool {
    matches!(instr, Instruction::FieldGet { .. } | Instruction::Index { .. } | Instruction::Retain { .. } | Instruction::Release { .. }) || is_carry(instr)
}

fn cfg_has_cycle(func: &LinFunction) -> bool {
    let index: HashMap<BlockId, usize> = func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
    // 0 = unvisited, 1 = on the stack, 2 = done
    let mut state = vec![0u8; func.blocks.len()];
    fn succs(t: &Terminator) -> Vec<BlockId> {
        match t {
            Terminator::Jump(b) => vec![*b],
            Terminator::CondJump { then_block, else_block, .. } => vec![*then_block, *else_block],
            Terminator::Switch { cases, default, .. } => {
                let mut v: Vec<BlockId> = cases.iter().map(|(_, b)| *b).collect();
                v.push(*default);
                v
            }
            _ => vec![],
        }
    }
    for start in 0..func.blocks.len() {
        if state[start] != 0 {
            continue;
        }
        let mut stack: Vec<(usize, Vec<BlockId>)> = vec![(start, succs(&func.blocks[start].terminator))];
        state[start] = 1;
        while let Some((b, rest)) = stack.last_mut() {
            match rest.pop() {
                Some(next) => {
                    let Some(&ni) = index.get(&next) else { return true };
                    match state[ni] {
                        1 => return true,
                        0 => {
                            state[ni] = 1;
                            let s = succs(&func.blocks[ni].terminator);
                            stack.push((ni, s));
                        }
                        _ => {}
                    }
                }
                None => {
                    state[*b] = 2;
                    stack.pop();
                }
            }
        }
    }
    false
}

/// Does `func` return a fresh record, given the names currently believed to (`fresh`)?
fn returns_fresh(func: &LinFunction, id_name: &HashMap<FuncId, String>, fresh: &HashSet<String>) -> bool {
    if func.is_closure || func.name.is_none() || !is_dps_record_type(&func.ret_ty) {
        return false;
    }
    let mut uf = build_classes(func);
    let mut roots: HashSet<u32> = HashSet::new();
    let mut any_return = false;
    for block in &func.blocks {
        match &block.terminator {
            Terminator::Return(Some(t)) => {
                if func.repr_of(*t).packed_struct_fields().is_none() {
                    return false;
                }
                roots.insert(uf.find(*t));
                any_return = true;
            }
            Terminator::Return(None) => return false,
            _ => {}
        }
    }
    if !any_return {
        return false;
    }
    for (t, _) in &func.params {
        if roots.contains(&uf.find(*t)) {
            return false;
        }
    }
    let in_class = |uf: &mut UnionFind, t: Temp| roots.contains(&uf.find(t));
    let mut has_phi = false;
    for block in &func.blocks {
        for instr in &block.instructions {
            let (uses, defs) = instr_use_def(instr);
            let defines_member = defs.iter().any(|d| in_class(&mut uf, *d));
            let uses_member = uses.iter().any(|u| in_class(&mut uf, *u));
            if matches!(instr, Instruction::Phi { .. }) && (defines_member || uses_member) {
                has_phi = true;
            }
            if defines_member {
                let ok = match instr {
                    Instruction::MakeObject { ty, spreads, computed_fields, stack, dst, .. } => {
                        !*stack
                            && spreads.is_empty()
                            && computed_fields.is_empty()
                            && ty.layout_eq(&func.ret_ty)
                            && func.repr_of(*dst).packed_struct_fields().is_some()
                    }
                    Instruction::Call { callee, ret_ty, .. } => {
                        ret_ty.layout_eq(&func.ret_ty) && callee_name(callee, id_name).is_some_and(|n| fresh.contains(&n))
                    }
                    other => is_carry(other),
                };
                if !ok {
                    return false;
                }
            }
            if uses_member && !is_read_or_rc(instr) {
                return false;
            }
            if uses_member {
                if let Instruction::Index { key, .. } = instr {
                    if in_class(&mut uf, *key) {
                        return false;
                    }
                }
            }
        }
        match &block.terminator {
            Terminator::Return(_) | Terminator::Jump(_) | Terminator::Unreachable => {}
            Terminator::TailCall { args, .. } => {
                if args.iter().any(|a| in_class(&mut uf, *a)) {
                    return false;
                }
            }
            Terminator::CondJump { cond, .. } => {
                if in_class(&mut uf, *cond) {
                    return false;
                }
            }
            Terminator::Switch { val, .. } => {
                if in_class(&mut uf, *val) {
                    return false;
                }
            }
        }
    }
    if has_phi && cfg_has_cycle(func) {
        return false;
    }
    class_values_never_coexist(func, &mut uf, &roots)
}

/// The members of the returned classes all share one destination, so no member may still be live when
/// another is built into it (`{ a } ... { b } ... use(a)` would overwrite `a`). Liveness over the member
/// temps only, with a `Phi` operand live at the end of its own predecessor: at every instruction that
/// defines a member from scratch (a literal or a forwarded call), nothing else of the class is live
/// after it.
fn class_values_never_coexist(func: &LinFunction, uf: &mut UnionFind, roots: &HashSet<u32>) -> bool {
    let index: HashMap<BlockId, usize> = func.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
    let n = func.blocks.len();
    let member = |uf: &mut UnionFind, t: Temp| roots.contains(&uf.find(t));
    let mut uses: Vec<HashSet<Temp>> = vec![HashSet::new(); n];
    let mut defs: Vec<HashSet<Temp>> = vec![HashSet::new(); n];
    let mut edge_uses: Vec<HashSet<Temp>> = vec![HashSet::new(); n];
    for (bi, b) in func.blocks.iter().enumerate() {
        for instr in &b.instructions {
            if let Instruction::Phi { dst, incomings, .. } = instr {
                if member(uf, *dst) {
                    defs[bi].insert(*dst);
                }
                for (t, pred) in incomings {
                    if member(uf, *t) {
                        if let Some(&pi) = index.get(pred) {
                            edge_uses[pi].insert(*t);
                        }
                    }
                }
                continue;
            }
            let (us, ds) = instr_use_def(instr);
            for u in us {
                if member(uf, u) && !defs[bi].contains(&u) {
                    uses[bi].insert(u);
                }
            }
            for d in ds {
                if member(uf, d) {
                    defs[bi].insert(d);
                }
            }
        }
        for u in crate::liveness::terminator_uses(&b.terminator) {
            if member(uf, u) && !defs[bi].contains(&u) {
                uses[bi].insert(u);
            }
        }
    }
    let succs = |t: &Terminator| -> Vec<BlockId> {
        match t {
            Terminator::Jump(b) => vec![*b],
            Terminator::CondJump { then_block, else_block, .. } => vec![*then_block, *else_block],
            Terminator::Switch { cases, default, .. } => {
                let mut v: Vec<BlockId> = cases.iter().map(|(_, b)| *b).collect();
                v.push(*default);
                v
            }
            _ => vec![],
        }
    };
    // Reference counting places a member's release anywhere after its last use, up to the function exit (a borrowed
    // field read keeps its base alive for as long as the value read is used). Before that pass runs the release
    // point is unknown, so a member is taken to live from its definition to every exit it can reach: the members
    // maybe defined at an exit are live-out of it.
    // A member a `Phi` of the successor takes over on an edge lives on as the phi's result, so it leaves the set
    // along that edge only.
    let mut phi_taken: HashMap<(usize, usize), HashSet<Temp>> = HashMap::new();
    for (bi, b) in func.blocks.iter().enumerate() {
        for instr in &b.instructions {
            if let Instruction::Phi { incomings, .. } = instr {
                for (t, pred) in incomings {
                    if let Some(&pi) = index.get(pred) {
                        phi_taken.entry((pi, bi)).or_default().insert(*t);
                    }
                }
            }
        }
    }
    let mut def_out: Vec<HashSet<Temp>> = vec![HashSet::new(); n];
    loop {
        let mut changed = false;
        for bi in 0..n {
            let mut inn: HashSet<Temp> = HashSet::new();
            for (pi, p) in func.blocks.iter().enumerate() {
                if succs(&p.terminator).iter().any(|s| index.get(s) == Some(&bi)) {
                    let taken = phi_taken.get(&(pi, bi));
                    inn.extend(def_out[pi].iter().copied().filter(|t| taken.is_none_or(|k| !k.contains(t))));
                }
            }
            inn.extend(defs[bi].iter().copied());
            if inn != def_out[bi] {
                def_out[bi] = inn;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut live_in: Vec<HashSet<Temp>> = vec![HashSet::new(); n];
    let mut live_out: Vec<HashSet<Temp>> = vec![HashSet::new(); n];
    loop {
        let mut changed = false;
        for bi in (0..n).rev() {
            let mut out: HashSet<Temp> = edge_uses[bi].clone();
            if succs(&func.blocks[bi].terminator).is_empty() {
                out.extend(def_out[bi].iter().copied());
            }
            for s in succs(&func.blocks[bi].terminator) {
                if let Some(&si) = index.get(&s) {
                    out.extend(live_in[si].iter().copied());
                }
            }
            let mut inn = uses[bi].clone();
            inn.extend(out.iter().copied().filter(|t| !defs[bi].contains(t)));
            if out != live_out[bi] {
                live_out[bi] = out;
                changed = true;
            }
            if inn != live_in[bi] {
                live_in[bi] = inn;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for (bi, b) in func.blocks.iter().enumerate() {
        let mut live = live_out[bi].clone();
        for u in crate::liveness::terminator_uses(&b.terminator) {
            if member(uf, u) {
                live.insert(u);
            }
        }
        for instr in b.instructions.iter().rev() {
            if let Instruction::Phi { dst, .. } = instr {
                live.remove(dst);
                continue;
            }
            let (us, ds) = instr_use_def(instr);
            let from_scratch = matches!(instr, Instruction::MakeObject { .. } | Instruction::Call { .. })
                && ds.iter().any(|d| member(uf, *d));
            if from_scratch && live.iter().any(|t| !ds.contains(t)) {
                return false;
            }
            for d in &ds {
                live.remove(d);
            }
            for u in us {
                if member(uf, u) {
                    live.insert(u);
                }
            }
        }
    }
    true
}

/// The fresh-record facts of a whole program (every module): `DPS_FACT_PREFIX + name -> true` for
/// each uniquely named function that returns a fresh record. A greatest fixed point: every function
/// that passes the cheap gates starts fresh and is demoted until nothing changes.
pub fn fresh_facts(modules: &[&LinModule]) -> HashMap<String, bool> {
    if disabled() {
        return HashMap::new();
    }
    let mut count: HashMap<&str, usize> = HashMap::new();
    for m in modules {
        for f in &m.functions {
            if let Some(n) = &f.name {
                *count.entry(n.as_str()).or_default() += 1;
            }
        }
    }
    let names: Vec<HashMap<FuncId, String>> = modules.iter().map(|m| id_names(m)).collect();
    let mut fresh: HashSet<String> = HashSet::new();
    for m in modules {
        for f in &m.functions {
            if let Some(n) = &f.name {
                if count[n.as_str()] == 1 && n != "main" && !f.is_closure && is_dps_record_type(&f.ret_ty) {
                    fresh.insert(n.clone());
                }
            }
        }
    }
    loop {
        let mut changed = false;
        for (mi, m) in modules.iter().enumerate() {
            for f in &m.functions {
                let Some(n) = &f.name else { continue };
                if fresh.contains(n) && !returns_fresh(f, &names[mi], &fresh) {
                    fresh.remove(n);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    fresh.into_iter().map(|n| (format!("{DPS_FACT_PREFIX}{n}"), true)).collect()
}

fn is_fresh_fact(facts: &HashMap<String, bool>, name: &str) -> bool {
    facts.get(&format!("{DPS_FACT_PREFIX}{name}")).copied().unwrap_or(false)
}

/// Apply the pass to one module: add the `$dps` entries of its fresh-record functions and rewrite
/// the calls whose result record does not outlive them. `facts` is the whole-program fact map.
pub fn run(module: &mut LinModule, facts: &HashMap<String, bool>) {
    if disabled() || !facts.keys().any(|k| k.starts_with(DPS_FACT_PREFIX)) {
        return;
    }
    let id_name = id_names(module);
    let fresh_here: HashSet<String> =
        module.functions.iter().filter_map(|f| f.name.clone()).filter(|n| is_fresh_fact(facts, n)).collect();
    // Every fresh function of the program, as the fixed point left it.
    let fresh_all: HashSet<String> =
        facts.keys().filter_map(|k| k.strip_prefix(DPS_FACT_PREFIX).map(|n| n.to_string())).collect();

    let mut next_id = module.functions.iter().map(|f| f.id.0).max().unwrap_or(0) + 1;
    let mut clone_of: HashMap<FuncId, FuncId> = HashMap::new();
    for f in &module.functions {
        if f.name.as_ref().is_some_and(|n| fresh_here.contains(n)) {
            clone_of.insert(f.id, FuncId(next_id));
            next_id += 1;
        }
    }

    if !clone_of.is_empty() && std::env::var_os("LIN_DPS_FORCE_MISMATCH").is_some() {
        std::panic::resume_unwind(Box::new(Mismatch("forced".into())));
    }
    let mut clones: Vec<LinFunction> = Vec::new();
    for f in &module.functions {
        if !clone_of.contains_key(&f.id) {
            continue;
        }
        if !returns_fresh(f, &id_name, &fresh_all) {
            std::panic::resume_unwind(Box::new(Mismatch(f.name.clone().unwrap_or_default())));
        }
        clones.push(build_clone(f, clone_of[&f.id], &clone_of, &id_name, &fresh_all));
    }
    for f in module.functions.iter_mut() {
        rewrite_calls(f, &clone_of, &id_name, &fresh_all);
    }
    for c in clones.iter_mut() {
        rewrite_calls(c, &clone_of, &id_name, &fresh_all);
    }
    module.functions.extend(clones);
}

fn new_temp(f: &mut LinFunction, ty: Type, repr: crate::repr::Repr) -> Temp {
    let t = Temp(f.temp_count);
    f.temp_count += 1;
    f.temp_types.insert(t, ty);
    if f.repr.len() < t.0 as usize {
        f.repr.resize(t.0 as usize, crate::repr::Repr::boxed_opaque());
    }
    if f.repr.len() == t.0 as usize {
        f.repr.push(repr);
    } else {
        f.repr[t.0 as usize] = repr;
    }
    t
}

fn build_clone(
    f: &LinFunction,
    new_id: FuncId,
    clone_of: &HashMap<FuncId, FuncId>,
    id_name: &HashMap<FuncId, String>,
    fresh: &HashSet<String>,
) -> LinFunction {
    let mut uf = build_classes(f);
    let mut roots: HashSet<u32> = HashSet::new();
    let mut ret_repr = crate::repr::Repr::boxed_opaque();
    for b in &f.blocks {
        if let Terminator::Return(Some(t)) = &b.terminator {
            roots.insert(uf.find(*t));
            ret_repr = f.repr_of(*t);
        }
    }
    let mut c = f.clone();
    c.id = new_id;
    let base = f.name.clone().unwrap();
    c.name = Some(format!("{base}{DPS_SUFFIX}"));
    let record_ty = f.ret_ty.clone();
    let dest = new_temp(&mut c, record_ty.clone(), ret_repr);
    c.params.insert(0, (dest, record_ty));
    if !c.param_conventions.is_empty() {
        c.param_conventions.insert(0, Convention::Borrow);
    }
    for s in c.tco_exact_slots.iter_mut() {
        *s += 1;
    }
    c.ret_ty = Type::Null;
    for bi in 0..c.blocks.len() {
        let old = std::mem::take(&mut c.blocks[bi].instructions);
        let old_spans = std::mem::take(&mut c.blocks[bi].instr_spans);
        let have_spans = old_spans.len() == old.len();
        let mut instrs: Vec<Instruction> = Vec::with_capacity(old.len() + 2);
        let mut spans: Vec<Option<lin_common::Span>> = Vec::with_capacity(old.len() + 2);
        for (ii, instr) in old.into_iter().enumerate() {
            let span = if have_spans { old_spans[ii] } else { None };
            match instr {
                Instruction::MakeObject { dst, fields, spreads, computed_fields, order, ty, .. } if roots.contains(&uf.find(dst)) => {
                    instrs.push(Instruction::MakeObject { dst, fields, spreads, computed_fields, order, ty, stack: true });
                    spans.push(span);
                }
                Instruction::Call { dst, callee, args, ret_ty } if roots.contains(&uf.find(dst)) => {
                    let name = callee_name(&callee, id_name).expect("a forwarded call has a known callee");
                    debug_assert!(fresh.contains(&name));
                    let target = match &callee {
                        CallTarget::Direct(id) => CallTarget::Direct(clone_of.get(id).copied().unwrap_or_else(|| {
                            panic!("internal error: no destination-passing entry for `{name}`")
                        })),
                        _ => CallTarget::Named(format!("{name}{DPS_SUFFIX}")),
                    };
                    let nul = new_temp(&mut c, Type::Null, crate::repr::Repr::Unknown);
                    let mut dargs = vec![dest];
                    dargs.extend(args);
                    instrs.push(Instruction::Call { dst: nul, callee: target, args: dargs, ret_ty: Type::Null });
                    spans.push(span);
                    instrs.push(Instruction::Copy { dst, src: dest });
                    spans.push(span);
                    let _ = ret_ty;
                }
                other => {
                    instrs.push(other);
                    spans.push(span);
                }
            }
        }
        c.blocks[bi].instructions = instrs;
        c.blocks[bi].instr_spans = if have_spans { spans } else { Vec::new() };
        match &mut c.blocks[bi].terminator {
            Terminator::Return(r) => *r = None,
            Terminator::TailCall { args, fresh } => {
                args.insert(0, dest);
                for i in fresh.iter_mut() {
                    *i += 1;
                }
            }
            _ => {}
        }
    }
    c
}

/// Turn each call of a fresh-record function whose result does not outlive it into a stack shell
/// plus a call of the destination-passing entry.
fn rewrite_calls(
    f: &mut LinFunction,
    clone_of: &HashMap<FuncId, FuncId>,
    id_name: &HashMap<FuncId, String>,
    fresh: &HashSet<String>,
) {
    let mut uf = build_classes(f);
    // Per class root: how many non-carry definitions it has, whether a parameter, a Phi or an
    // escaping use touches it.
    let mut defs: HashMap<u32, usize> = HashMap::new();
    let mut tainted: HashSet<u32> = HashSet::new();
    for (t, _) in &f.params {
        tainted.insert(uf.find(*t));
    }
    for block in &f.blocks {
        for instr in &block.instructions {
            let (uses, ds) = instr_use_def(instr);
            if matches!(instr, Instruction::Phi { .. }) {
                for t in uses.iter().chain(ds.iter()) {
                    tainted.insert(uf.find(*t));
                }
            }
            if !is_carry(instr) {
                for d in &ds {
                    *defs.entry(uf.find(*d)).or_default() += 1;
                }
            }
            if !is_read_or_rc(instr) {
                for u in &uses {
                    tainted.insert(uf.find(*u));
                }
            } else if let Instruction::Index { key, .. } = instr {
                tainted.insert(uf.find(*key));
            }
        }
        match &block.terminator {
            Terminator::Return(Some(t)) => {
                tainted.insert(uf.find(*t));
            }
            Terminator::TailCall { args, .. } => {
                for a in args {
                    tainted.insert(uf.find(*a));
                }
            }
            Terminator::CondJump { cond, .. } => {
                tainted.insert(uf.find(*cond));
            }
            Terminator::Switch { val, .. } => {
                tainted.insert(uf.find(*val));
            }
            _ => {}
        }
    }
    for bi in 0..f.blocks.len() {
        let old = std::mem::take(&mut f.blocks[bi].instructions);
        let old_spans = std::mem::take(&mut f.blocks[bi].instr_spans);
        let have_spans = old_spans.len() == old.len();
        let mut instrs: Vec<Instruction> = Vec::with_capacity(old.len() + 1);
        let mut spans: Vec<Option<lin_common::Span>> = Vec::with_capacity(old.len() + 1);
        for (ii, instr) in old.into_iter().enumerate() {
            let span = if have_spans { old_spans[ii] } else { None };
            if let Instruction::Call { dst, callee, args, ret_ty } = &instr {
                let root = uf.find(*dst);
                let name = callee_name(callee, id_name);
                let eligible = name.as_ref().is_some_and(|n| fresh.contains(n))
                    && is_dps_record_type(ret_ty)
                    && f.temp_types.get(dst).is_some_and(|t| t.layout_eq(ret_ty))
                    && f.repr_of(*dst).packed_struct_fields().is_some()
                    && defs.get(&root).copied().unwrap_or(0) == 1
                    && !tainted.contains(&root);
                let target = if eligible {
                    match callee {
                        CallTarget::Direct(id) => clone_of.get(id).map(|c| CallTarget::Direct(*c)),
                        _ => Some(CallTarget::Named(format!("{}{DPS_SUFFIX}", name.unwrap()))),
                    }
                } else {
                    None
                };
                if let Some(target) = target {
                    let nul = new_temp(f, Type::Null, crate::repr::Repr::Unknown);
                    instrs.push(Instruction::MakeObject {
                        dst: *dst,
                        fields: vec![],
                        spreads: vec![],
                        computed_fields: vec![],
                        order: vec![],
                        ty: ret_ty.clone(),
                        stack: true,
                    });
                    spans.push(span);
                    let mut dargs = vec![*dst];
                    dargs.extend(args.iter().copied());
                    instrs.push(Instruction::Call { dst: nul, callee: target, args: dargs, ret_ty: Type::Null });
                    spans.push(span);
                    continue;
                }
            }
            instrs.push(instr);
            spans.push(span);
        }
        f.blocks[bi].instructions = instrs;
        f.blocks[bi].instr_spans = if have_spans { spans } else { Vec::new() };
    }
}
