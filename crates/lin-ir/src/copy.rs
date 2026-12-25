//! Copy records: immutable all-scalar records and sums held by value (issue #885, PERFORMANCE.md § Copy records).
//!
//! A record layout that no instruction of the program writes (`immut`) behaves the same under value
//! and reference semantics. Where such a layout is small and holds only scalars, a temp of it need
//! not be a counted reference to a heap object: this pass gives it `Repr::Copy`, storage private to
//! the function that holds the object's bytes. A `Repr::Copy` temp has no reference count (the
//! ownership passes treat it as a scalar), reads its fields at the offsets of the packed form, and
//! is copied, never shared, when it flows on.
//!
//! # What becomes a copy
//!
//! Temps are grouped into carry classes (`Copy` / `Bind` / `Phi` / a layout-identical `Coerce`, and
//! a self tail call's argument with the parameter it becomes). A class is held by value when
//!
//! - every member is a packed record or sum node of one eligible layout (`Eligible`), and
//! - every use of every member only reads it: a field read, a tag test, a carry, or an argument
//!   of a direct call whose parameter is itself held by value in the callee.
//!
//! Anything else (stored into a container or a cell, captured, boxed, returned, compared, handed to
//! the runtime or to an indirect call) keeps the class a heap reference, exactly as before. The
//! parameter verdicts are a greatest fixed point over the direct and named calls of the whole program.
//!
//! # How a copy is made
//!
//! - A record literal of the class builds straight into the temp's storage (no allocation).
//! - Any other definition (an element or field read, a call result, a module value, a capture)
//!   keeps defining a heap reference, in a fresh temp, and a [`Instruction::CopyOut`] snapshots it.
//!   The reference is only read by the snapshot, so the ownership pass never has to pin it.
//! - A parameter of the class stays a pointer at the ABI and is read in place: the caller keeps
//!   what it points at alive and nothing can write it, so a caller may pass a heap record or its
//!   own copy. A self tail call snapshots its arguments before it overwrites the parameter slots.
//!
//! # Returns
//!
//! A function whose every returned value is a packed object of one eligible layout, and which
//! builds what it returns (a record literal, or the result of another such function), also gets a
//! `$copy` entry: the same body with a leading parameter naming storage of the caller, into which
//! each `Return` copies its value ([`Instruction::CopyInto`]) before returning nothing. A direct
//! call whose result is held by value in the caller calls that entry on the result's own storage,
//! so a record built and returned costs no allocation. Entries no call uses are dropped.
//!
//! The pass runs once the whole program is lowered and the immutability facts are known, before
//! ownership insertion. `LIN_NO_COPY=1` turns it off; `LIN_COPY_MAX_FIELDS` overrides the width limit;
//! `LIN_COPY_REPORT=1` prints every verdict.

use std::collections::{HashMap, HashSet};

use lin_check::types::Type;

use crate::carry::{self, UnionFind};
use crate::immut::Facts;
use crate::ir::*;
use crate::liveness::instr_use_def;
use crate::repr::{Layout, Repr};

/// The most fields (a variant's discriminant included) a layout held by value may have: every field
/// is at most a word and a snapshot loads all of them, so a value stays within a cache line.
pub const DEFAULT_MAX_FIELDS: usize = 8;

fn max_fields() -> usize {
    static W: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *W.get_or_init(|| std::env::var("LIN_COPY_MAX_FIELDS").ok().and_then(|v| v.parse().ok()).unwrap_or(DEFAULT_MAX_FIELDS))
}

/// `LIN_COPY_REPORT=1`: print, per function, each value of an eligible layout and whether it is held by
/// value, with the first use that keeps it a reference.
fn report_on() -> bool {
    static R: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *R.get_or_init(|| std::env::var_os("LIN_COPY_REPORT").is_some())
}

thread_local! {
    static REPORT: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn instr_name(instr: &Instruction) -> String {
    let d = format!("{instr:?}");
    let head: String = d.chars().take_while(|c| c.is_alphanumeric()).collect();
    match instr {
        Instruction::Call { callee: CallTarget::Named(n), .. } => format!("{head} {n}"),
        Instruction::Call { callee: CallTarget::Indirect(_), .. } => format!("{head} (indirect)"),
        Instruction::CallIntrinsic { intrinsic, .. } => format!("{head} {intrinsic:?}"),
        Instruction::Coerce { to_ty, .. } => format!("{head} to {to_ty}"),
        _ => head,
    }
}

fn disabled() -> bool {
    std::env::var_os("LIN_NO_COPY").is_some()
}

fn is_scalar(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Bool
            | Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64
            | Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::UInt64
            | Type::Float32 | Type::Float64
    )
}

/// A sum whose variants hold only scalars besides the discriminant, each of at most `max` fields.
fn sum_all_scalar(sum_ty: &Type, max: usize) -> bool {
    let canon = Type::sum_canon(sum_ty);
    let (Type::Union(variants), Some(disc)) = (&canon, Type::sum_type_discriminant(&canon)) else { return false };
    !variants.is_empty()
        && variants.iter().all(|v| match v {
            Type::Object { fields, .. } => fields.len() <= max && fields.iter().all(|(k, t)| if *k == disc { matches!(t, Type::StrLit(_)) } else { is_scalar(t) }),
            _ => false,
        })
}

/// Which layouts can be held by value: a packed record or sum node, all scalar, at most `max`
/// fields, that the program never writes. The answer is per layout, so it is computed once.
struct Eligible<'a> {
    facts: &'a Facts,
    max: usize,
    known: std::cell::RefCell<Vec<(Layout, bool)>>,
}

impl<'a> Eligible<'a> {
    fn new(facts: &'a Facts, max: usize) -> Self {
        Eligible { facts, max, known: std::cell::RefCell::new(Vec::new()) }
    }

    fn layout(&self, layout: &Layout) -> bool {
        if let Some((_, ok)) = self.known.borrow().iter().find(|(l, _)| l == layout) {
            return *ok;
        }
        let ok = match layout {
            Layout::PackedStruct { fields } => {
                !fields.is_empty()
                    && fields.len() <= self.max
                    && fields.values().all(is_scalar)
                    && self.facts.immutable_value(&Type::Object { fields: fields.clone().into(), sealed: true, name: None })
            }
            Layout::SumNode { sum_ty } => sum_all_scalar(sum_ty, self.max) && self.facts.immutable_value(sum_ty),
            _ => false,
        };
        self.known.borrow_mut().push((layout.clone(), ok));
        ok
    }

    /// The layout a temp of representation `repr` can be held by value under.
    fn of(&self, repr: Option<&Repr>) -> Option<Layout> {
        match repr {
            Some(Repr::Packed(layout)) if self.layout(layout) => Some(layout.clone()),
            _ => None,
        }
    }

    fn any_in(&self, func: &LinFunction) -> bool {
        func.repr.iter().any(|r| self.of(Some(r)).is_some())
    }
}

/// The definition slot of an instruction whose result is a heap reference a snapshot can follow.
fn heap_def_slot(instr: &mut Instruction) -> Option<&mut Temp> {
    match instr {
        Instruction::Index { dst, .. }
        | Instruction::FieldGet { dst, .. }
        | Instruction::GlobalValGet { dst, .. }
        | Instruction::CellGet { dst, .. }
        | Instruction::EnvCapture { dst, .. }
        | Instruction::Call { dst, .. }
        | Instruction::CallIntrinsic { dst, .. }
        | Instruction::Coerce { dst, .. }
        | Instruction::Unbox { dst, .. }
        | Instruction::MakeObject { dst, .. } => Some(dst),
        _ => None,
    }
}

fn has_heap_def_slot(instr: &Instruction) -> bool {
    matches!(
        instr,
        Instruction::Index { .. }
            | Instruction::FieldGet { .. }
            | Instruction::GlobalValGet { .. }
            | Instruction::CellGet { .. }
            | Instruction::EnvCapture { .. }
            | Instruction::Call { .. }
            | Instruction::CallIntrinsic { .. }
            | Instruction::Coerce { .. }
            | Instruction::Unbox { .. }
            | Instruction::MakeObject { .. }
    )
}

/// The variant a literal of the sum `sum_ty` builds, when its discriminant field is a string literal.
pub fn sum_literal_variant(func: &LinFunction, sum_ty: &Type, fields: &[(String, Temp)]) -> Option<String> {
    let disc = Type::sum_type_discriminant(&Type::sum_canon(sum_ty))?;
    fields.iter().find_map(|(k, t)| match func.temp_types.get(t) {
        Some(Type::StrLit(s)) if *k == disc => Some(s.clone()),
        _ => None,
    })
}

/// A record literal that codegen can build straight into by-value storage: no spread or computed
/// key, and for a sum a variant known from the literal itself.
fn is_plain_literal(func: &LinFunction, instr: &Instruction) -> bool {
    let Instruction::MakeObject { dst, fields, spreads, computed_fields, .. } = instr else { return false };
    if !spreads.is_empty() || !computed_fields.is_empty() {
        return false;
    }
    match func.repr.get(dst.0 as usize) {
        Some(Repr::Packed(Layout::SumNode { sum_ty }) | Repr::Copy(Layout::SumNode { sum_ty })) => sum_literal_variant(func, sum_ty, fields).is_some(),
        _ => true,
    }
}

fn is_carry(instr: &Instruction) -> bool {
    match instr {
        Instruction::Copy { .. } | Instruction::Bind { .. } | Instruction::Phi { .. } => true,
        Instruction::Coerce { from_ty, to_ty, .. } => coerce_is_identity(from_ty, to_ty),
        _ => false,
    }
}

/// A `Coerce` that hands its source on unchanged (`lower::convert` plans nothing): the two temps are
/// one value. Whether that value is of one eligible layout is the class's question.
fn coerce_is_identity(from_ty: &Type, to_ty: &Type) -> bool {
    carry::coerce_is_carry(from_ty, to_ty) || crate::lower::convert(from_ty, to_ty).is_none()
}

/// Where a function is: its module's index, and its index in that module's `functions`.
type Key = (usize, usize);

/// The program's functions by what a call names them with.
struct Index {
    by_id: Vec<HashMap<FuncId, usize>>,
    by_name: HashMap<String, Key>,
}

impl Index {
    fn build(modules: &[&mut LinModule]) -> Index {
        let by_id = modules.iter().map(|m| m.functions.iter().enumerate().map(|(i, f)| (f.id, i)).collect()).collect();
        let mut by_name: HashMap<String, Key> = HashMap::new();
        let mut twice: HashSet<String> = HashSet::new();
        for (mi, m) in modules.iter().enumerate() {
            for (fi, f) in m.functions.iter().enumerate() {
                if let Some(n) = &f.name {
                    if by_name.insert(n.clone(), (mi, fi)).is_some() {
                        twice.insert(n.clone());
                    }
                }
            }
        }
        // A name two functions carry does not say which one a call reaches.
        for n in twice {
            by_name.remove(&n);
        }
        Index { by_id, by_name }
    }

    fn resolve(&self, module: usize, callee: &CallTarget) -> Option<Key> {
        match callee {
            CallTarget::Direct(id) => self.by_id[module].get(id).map(|fi| (module, *fi)),
            CallTarget::Named(n) => self.by_name.get(n).copied(),
            CallTarget::Indirect(_) => None,
        }
    }
}

/// Per function: which parameters (by index into `params`) are held by value. A function with no
/// entry takes every parameter by reference.
type ParamVerdicts = HashMap<Key, Vec<bool>>;

struct Verdict {
    uf: UnionFind,
    /// Roots of the classes held by value, with their layout.
    classes: HashMap<u32, Layout>,
}

fn analyze(func: &LinFunction, module: usize, eligible: &Eligible, index: &Index, callee_params: &ParamVerdicts) -> Verdict {
    let n = func.temp_count;
    let mut uf = UnionFind::new(n);
    let mut bad: HashMap<Temp, String> = HashMap::new();
    let report = report_on();
    let mark = |bad: &mut HashMap<Temp, String>, ts: Vec<Temp>, what: &dyn Fn() -> String| {
        for t in ts {
            bad.entry(t).or_insert_with(|| if report { what() } else { String::new() });
        }
    };
    let mut seen: HashSet<Temp> = func.params.iter().map(|(t, _)| *t).collect();
    for block in &func.blocks {
        for instr in &block.instructions {
            carry::classify_carry_edges(instr, &mut uf);
            if let Instruction::Coerce { dst, src, from_ty, to_ty } = instr {
                if coerce_is_identity(from_ty, to_ty) {
                    uf.union(*dst, *src);
                }
            }
            let (uses, defs) = instr_use_def(instr);
            seen.extend(uses.iter().copied());
            seen.extend(defs.iter().copied());
            match instr {
                _ if is_carry(instr) => {}
                Instruction::FieldGet { .. } | Instruction::SumTagEq { .. } | Instruction::DebugDeclare { .. } | Instruction::CopyInto { .. } => {}
                // The conversion copies the record's fields into a new object and keeps no pointer to it.
                Instruction::Coerce { from_ty, to_ty, .. } if crate::escape::coerce_copies_scalar_record(from_ty, to_ty) => {}
                Instruction::Call { callee: callee @ (CallTarget::Direct(_) | CallTarget::Named(_)), args, .. } => {
                    let verdicts = index.resolve(module, callee).and_then(|k| callee_params.get(&k)).filter(|v| v.len() == args.len());
                    let escaping: Vec<Temp> = args.iter().enumerate().filter(|(i, _)| !verdicts.is_some_and(|v| v[*i])).map(|(_, a)| *a).collect();
                    mark(&mut bad, escaping, &|| "passed to a parameter that is not held by value".to_string());
                }
                _ => mark(&mut bad, uses, &|| format!("used by {}", instr_name(instr))),
            }
            if !is_carry(instr) && !has_heap_def_slot(instr) {
                mark(&mut bad, defs, &|| format!("defined by {}", instr_name(instr)));
            }
        }
        match &block.terminator {
            Terminator::TailCall { args, .. } => {
                let unmatched = carry::classify_tailcall_carry(args, func.user_params(), &mut uf);
                mark(&mut bad, unmatched, &|| "tail-call argument without a parameter".to_string());
            }
            Terminator::Return(Some(t)) => mark(&mut bad, vec![*t], &|| "returned".to_string()),
            other => mark(&mut bad, crate::liveness::terminator_uses(other), &|| "used by a branch".to_string()),
        }
    }
    let mut layouts: HashMap<u32, Option<Layout>> = HashMap::new();
    let mut eligible_why: HashMap<u32, (Temp, Option<String>)> = HashMap::new();
    for t in &seen {
        let root = uf.find(*t);
        let own = eligible.of(func.repr.get(t.0 as usize));
        if report && own.is_some() {
            let e = eligible_why.entry(root).or_insert((*t, None));
            if e.1.is_none() {
                e.1 = bad.get(t).cloned();
            }
        }
        let own = if bad.contains_key(t) { None } else { own };
        layouts
            .entry(root)
            .and_modify(|l| {
                if *l != own {
                    *l = None;
                }
            })
            .or_insert(own);
    }
    if report {
        let name = func.name.clone().unwrap_or_else(|| format!("fn#{}", func.id.0));
        let mut lines: Vec<String> = eligible_why
            .iter()
            .map(|(root, (t, why))| {
                let ty = func.temp_types.get(t).map(|ty| format!("{ty}")).unwrap_or_default();
                match (layouts.get(root).is_some_and(|l| l.is_some()), why) {
                    (true, _) => format!("[copy]   {name}: {ty} held by value"),
                    (false, Some(w)) => format!("[copy]   {name}: {ty} stays a reference: {w}"),
                    (false, None) => format!("[copy]   {name}: {ty} stays a reference: shares a value with a temp of another representation"),
                }
            })
            .collect();
        lines.sort();
        lines.dedup();
        REPORT.with(|r| r.borrow_mut().extend(lines));
    }
    let classes = layouts.into_iter().filter_map(|(r, l)| l.map(|l| (r, l))).collect();
    Verdict { uf, classes }
}

fn param_verdicts(func: &LinFunction, v: &mut Verdict) -> Vec<bool> {
    func.params.iter().map(|(p, _)| v.classes.contains_key(&v.uf.find(*p))).collect()
}

fn fresh_temp(func: &mut LinFunction, ty: Type, repr: Repr) -> Temp {
    let t = Temp(func.temp_count);
    func.temp_count += 1;
    func.temp_types.insert(t, ty);
    if func.repr.len() < func.temp_count as usize {
        func.repr.resize(func.temp_count as usize, Repr::boxed_opaque());
    }
    func.repr[t.0 as usize] = repr;
    t
}

fn insert_instr(block: &mut BasicBlock, at: usize, instr: Instruction) {
    if block.instr_spans.len() == block.instructions.len() {
        let span = if at < block.instr_spans.len() { block.instr_spans[at] } else { block.instr_spans.last().copied().flatten() };
        block.instr_spans.insert(at, span);
    }
    block.instructions.insert(at, instr);
}

/// Suffix of the entry of a function that writes its result into storage its caller passes.
pub const COPY_RET_SUFFIX: &str = "$copy";

/// What a function returns, when every value it returns is a packed object of one eligible layout.
struct Returned {
    layout: Layout,
    /// The static type of one returned value.
    ty: Type,
    /// A returned value is (or carries) a record literal of the function.
    literal: bool,
    /// The calls whose results the function returns.
    calls: Vec<CallTarget>,
}

fn returned(f: &LinFunction, eligible: &Eligible) -> Option<Returned> {
    if f.is_closure {
        return None;
    }
    let mut found: Option<(Layout, Type)> = None;
    let mut rets: Vec<Temp> = Vec::new();
    for b in &f.blocks {
        if let Terminator::Return(Some(t)) = &b.terminator {
            let ty = f.temp_types.get(t)?;
            let l = eligible.of(f.repr.get(t.0 as usize))?;
            match &found {
                None => found = Some((l, ty.clone())),
                Some((x, _)) if *x == l => {}
                Some(_) => return None,
            }
            rets.push(*t);
        }
    }
    let (layout, ty) = found?;
    let mut uf = UnionFind::new(f.temp_count);
    for instr in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
        carry::classify_carry_edges(instr, &mut uf);
        if let Instruction::Coerce { dst, src, from_ty, to_ty } = instr {
            if coerce_is_identity(from_ty, to_ty) {
                uf.union(*dst, *src);
            }
        }
    }
    let roots: HashSet<u32> = rets.iter().map(|t| uf.find(*t)).collect();
    let mut literal = false;
    let mut calls = Vec::new();
    for instr in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
        match instr {
            Instruction::MakeObject { dst, .. } if is_plain_literal(f, instr) && roots.contains(&uf.find(*dst)) => literal = true,
            Instruction::Call { dst, callee, .. } if !matches!(callee, CallTarget::Indirect(_)) && roots.contains(&uf.find(*dst)) => calls.push(callee.clone()),
            _ => {}
        }
    }
    Some(Returned { layout, ty, literal, calls })
}

fn build_copy_entry(f: &LinFunction, id: FuncId, layout: &Layout, ty: Type) -> LinFunction {
    let mut c = f.clone();
    c.id = id;
    c.name = f.name.as_ref().map(|n| format!("{n}{COPY_RET_SUFFIX}"));
    let dest = fresh_temp(&mut c, ty.clone(), Repr::Packed(layout.clone()));
    c.params.insert(0, (dest, ty.clone()));
    if !c.param_conventions.is_empty() {
        c.param_conventions.insert(0, Convention::Borrow);
    }
    c.ret_ty = Type::Null;
    c.ret_may_alias = false;
    for block in &mut c.blocks {
        match &mut block.terminator {
            Terminator::Return(Some(t)) => {
                let src = *t;
                block.terminator = Terminator::Return(None);
                let at = block.instructions.len();
                insert_instr(block, at, Instruction::CopyInto { dest, src, ty: ty.clone() });
            }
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

/// The `$copy` entry of a function: where it is, how a call names it, and the layout it returns.
struct Entry {
    key: Key,
    id: FuncId,
    name: Option<String>,
    layout: Layout,
}

type CopyEntries = HashMap<Key, Entry>;

fn apply(func: &mut LinFunction, module: usize, mut v: Verdict, index: &Index, entries: &CopyEntries, params: &ParamVerdicts) -> usize {
    if v.classes.is_empty() {
        return 0;
    }
    if func.repr.len() < func.temp_count as usize {
        func.repr.resize(func.temp_count as usize, Repr::boxed_opaque());
    }
    let mut made = 0;
    for t in 0..func.temp_count {
        let t = Temp(t);
        if let Some(layout) = v.classes.get(&v.uf.find(t)) {
            func.repr[t.0 as usize] = Repr::Copy(layout.clone());
            made += 1;
        }
    }
    for bi in 0..func.blocks.len() {
        let mut ii = 0;
        while ii < func.blocks[bi].instructions.len() {
            let instr = &func.blocks[bi].instructions[ii];
            if let Instruction::Call { dst, callee, args, .. } = instr {
                // The entry is called on the result's own storage when it returns this layout and takes its
                // destination (and so every argument it is handed) the way this call passes them.
                let entry = index.resolve(module, callee).and_then(|k| entries.get(&k)).filter(|e| {
                    let reachable = match callee {
                        CallTarget::Direct(_) => true,
                        _ => e.name.as_ref().is_some_and(|n| index.by_name.get(n) == Some(&e.key)),
                    };
                    reachable
                        && func.repr[dst.0 as usize].copy_layout() == Some(&e.layout)
                        && params.get(&e.key).is_some_and(|p| {
                            p.len() == args.len() + 1 && p[0] && args.iter().enumerate().all(|(i, a)| p[i + 1] || !func.repr[a.0 as usize].is_copy())
                        })
                });
                if let Some(entry) = entry {
                    let target = match callee {
                        CallTarget::Direct(_) => CallTarget::Direct(entry.id),
                        _ => CallTarget::Named(entry.name.clone().unwrap()),
                    };
                    let dst = *dst;
                    let mut entry_args = vec![dst];
                    entry_args.extend(args.iter().copied());
                    let ty = func.temp_types.get(&dst).cloned().unwrap_or(Type::Null);
                    let nul = fresh_temp(func, Type::Null, Repr::Unknown);
                    func.blocks[bi].instructions[ii] =
                        Instruction::MakeObject { dst, fields: vec![], spreads: vec![], computed_fields: vec![], order: vec![], ty, stack: false };
                    insert_instr(&mut func.blocks[bi], ii + 1, Instruction::Call { dst: nul, callee: target, args: entry_args, ret_ty: Type::Null });
                    ii += 2;
                    continue;
                }
            }
            let instr = &func.blocks[bi].instructions[ii];
            let split = !is_carry(instr) && !is_plain_literal(func, instr);
            let dst = if split { heap_def_slot(&mut func.blocks[bi].instructions[ii].clone()).copied() } else { None };
            if let Some(dst) = dst.filter(|d| func.repr[d.0 as usize].is_copy()) {
                let Repr::Copy(layout) = func.repr[dst.0 as usize].clone() else { unreachable!() };
                let ty = func.temp_types.get(&dst).cloned().unwrap_or(Type::Null);
                let heap = fresh_temp(func, ty.clone(), Repr::Packed(layout));
                *heap_def_slot(&mut func.blocks[bi].instructions[ii]).unwrap() = heap;
                insert_instr(&mut func.blocks[bi], ii + 1, Instruction::CopyOut { dst, src: heap, ty });
                ii += 1;
            }
            ii += 1;
        }
    }
    made
}

/// Remove the `$copy` entries (each module's functions from index `first[module]` on) no call reaches.
fn drop_unused_entries(modules: &mut [&mut LinModule], first: &[usize]) {
    let index = Index::build(modules);
    let is_entry = |(mi, fi): Key| fi >= first[mi];
    let callees = |mi: usize, f: &LinFunction| -> Vec<Key> {
        f.blocks
            .iter()
            .flat_map(|b| b.instructions.iter())
            .filter_map(|i| match i {
                Instruction::Call { callee, .. } => index.resolve(mi, callee),
                _ => None,
            })
            .filter(|k| is_entry(*k))
            .collect()
    };
    let mut used: HashSet<Key> = HashSet::new();
    let mut work: Vec<Key> = Vec::new();
    for (mi, m) in modules.iter().enumerate() {
        for f in &m.functions[..first[mi]] {
            work.extend(callees(mi, f));
        }
    }
    while let Some(k) = work.pop() {
        if used.insert(k) {
            work.extend(callees(k.0, &modules[k.0].functions[k.1]));
        }
    }
    for (mi, m) in modules.iter_mut().enumerate() {
        let mut fi = 0;
        m.functions.retain(|_| {
            fi += 1;
            fi <= first[mi] || used.contains(&(mi, fi - 1))
        });
    }
}

/// Hold the eligible values of every function of the program by value. `modules` is every lowered
/// module of the program; each needs its `immutable` facts set.
pub fn run(modules: &mut [&mut LinModule]) -> usize {
    let Some(facts) = modules.first().and_then(|m| m.immutable.clone()) else { return 0 };
    if disabled() {
        return 0;
    }
    let eligible = Eligible::new(&facts, max_fields());
    // A function no temp of which has an eligible layout is left alone and never looked at again.
    let candidates: Vec<Vec<bool>> = modules.iter().map(|m| m.functions.iter().map(|f| eligible.any_in(f)).collect()).collect();
    if !candidates.iter().flatten().any(|c| *c) {
        return 0;
    }
    let first: Vec<usize> = modules.iter().map(|m| m.functions.len()).collect();
    // A `$copy` entry pays where the function BUILDS what it returns (a record literal, or the result of
    // another such function): that allocation is what the entry removes. A function that hands back an
    // object that already exists (a module value, a field, an element) keeps returning the pointer, which
    // its caller snapshots.
    let mut returns: HashMap<Key, Returned> = HashMap::new();
    for (mi, m) in modules.iter().enumerate() {
        for (fi, f) in m.functions.iter().enumerate() {
            if candidates[mi][fi] {
                if let Some(r) = returned(f, &eligible) {
                    returns.insert((mi, fi), r);
                }
            }
        }
    }
    let plain_index = Index::build(modules);
    let mut builds: HashSet<Key> = returns.iter().filter(|(_, r)| r.literal).map(|(k, _)| *k).collect();
    loop {
        let more: Vec<Key> = returns
            .iter()
            .filter(|(k, r)| !builds.contains(*k) && r.calls.iter().any(|c| plain_index.resolve(k.0, c).is_some_and(|callee| builds.contains(&callee))))
            .map(|(k, _)| *k)
            .collect();
        if more.is_empty() {
            break;
        }
        builds.extend(more);
    }
    let mut entries: CopyEntries = HashMap::new();
    for (mi, m) in modules.iter_mut().enumerate() {
        let mut next_id = m.functions.iter().map(|f| f.id.0).max().unwrap_or(0) + 1;
        let mut built: Vec<LinFunction> = Vec::new();
        for fi in 0..first[mi] {
            let Some(r) = returns.get(&(mi, fi)).filter(|_| builds.contains(&(mi, fi))) else { continue };
            let entry = build_copy_entry(&m.functions[fi], FuncId(next_id), &r.layout, r.ty.clone());
            entries.insert((mi, fi), Entry { key: (mi, first[mi] + built.len()), id: entry.id, name: entry.name.clone(), layout: r.layout.clone() });
            built.push(entry);
            next_id += 1;
        }
        m.functions.extend(built);
    }
    let index = Index::build(modules);
    let is_candidate = |(mi, fi): Key| fi >= first[mi] || candidates[mi][fi];
    let mut params: ParamVerdicts = HashMap::new();
    for (mi, m) in modules.iter().enumerate() {
        for (fi, f) in m.functions.iter().enumerate() {
            if is_candidate((mi, fi)) && !f.is_closure {
                params.insert((mi, fi), vec![true; f.params.len()]);
            }
        }
    }
    loop {
        let mut changed = false;
        for (mi, m) in modules.iter().enumerate() {
            for (fi, f) in m.functions.iter().enumerate() {
                if !params.contains_key(&(mi, fi)) {
                    continue;
                }
                let mut v = analyze(f, mi, &eligible, &index, &params);
                let now = param_verdicts(f, &mut v);
                let old = params.get_mut(&(mi, fi)).unwrap();
                if *old != now {
                    debug_assert!(old.iter().zip(&now).all(|(o, n)| *o || !*n));
                    *old = now;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    REPORT.with(|r| r.borrow_mut().clear());
    let mut made = 0;
    for mi in 0..modules.len() {
        for fi in 0..modules[mi].functions.len() {
            if !is_candidate((mi, fi)) {
                continue;
            }
            let v = analyze(&modules[mi].functions[fi], mi, &eligible, &index, &params);
            made += apply(&mut modules[mi].functions[fi], mi, v, &index, &entries, &params);
        }
    }
    drop_unused_entries(modules, &first);
    if report_on() {
        for line in REPORT.with(|r| std::mem::take(&mut *r.borrow_mut())) {
            eprintln!("{line}");
        }
    }
    made
}
