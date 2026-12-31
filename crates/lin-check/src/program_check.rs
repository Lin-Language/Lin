//! ADR-042, whole-program half: a thread may read a module-level aggregate only if nothing in the
//! program can mutate it.
//!
//! The per-module pass (`checker::thread_globals`) records every module-level array, record, map or
//! dynamic value that thread-spawned code reaches (`TypedModule::thread_reads`), in this module and
//! through imported bindings and functions (`TypedModule::agg_reach`). This pass runs over the whole
//! program, after the main module is checked, and judges each: for the global it starts a
//! flow-insensitive taint analysis over every function of every module and rejects the read when
//! some use of the value, or of anything derived from it, could change it.
//!
//! # Model
//!
//! A tracked value is one that may be, or may contain a reference into, the global. Its level is
//! `Whole` (it may BE the global's object, or an element or field of it) or a depth: a fresh
//! container whose elements may be such objects (`[g[0], g[1]]`, `g.filter(..)`), or a container of
//! those, up to three deep (deeper is treated as `Whole`). Scalars, strings
//! and functions are never tracked: a read of one cannot reach the global's storage.
//!
//! Flows are followed through bindings, destructuring, `match` bindings, containers, `var`
//! assignment, argument passing into functions of any module (a parameter becomes tracked), and
//! return values (a function whose result may be tracked). The analysis is context-insensitive but
//! only ever tracks values that came from the global, so a function used for both tracked and
//! untracked arguments costs nothing unless a tracked one reaches a write.
//!
//! The read is rejected (the global counts as mutable) when a tracked value
//! - is the target of an element or field assignment, or of `push` or another in-place stdlib or
//!   runtime mutator, at level `Whole`;
//! - is stored into a container the analysis cannot name (not rooted at a binding), or into a
//!   container: the container becomes a depth-1 holder of it, which is fine until an element of it
//!   is written;
//! - is passed to a function value it cannot resolve, an `import foreign` function outside
//!   `lin-runtime`, or an intrinsic it has no model for.
//!
//! A tracked argument of a call that cannot be resolved rejects the read, so an unseen caller of a
//! function value that escapes (stored, returned, passed to something unresolved) holds no tracked
//! value unless one got out of sight some other way: an escaped function returns it, or it went to
//! the runtime together with a callback. Once that happens, every escaped function is assumed to be
//! called with tracked arguments, and an unresolved call may return what they return.
//!
//! # Limits
//!
//! The global's initialiser contributes the globals it directly reads (`val h = g.items`), not the
//! globals a function it calls may return. A function value captured inside a value (`val f =
//! makeLookup(table)`) is not followed. Runtime-internal aliasing that never appears in the typed IR
//! is out of reach; `frozen(...)` is the escape hatch.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use lin_common::Diagnostic;

use crate::checker::thread_globals::{for_each_child, immutable_shareable, strip_coerce};
use crate::typed_ir::*;
use crate::types::Type;

mod frozen_writes;
pub use frozen_writes::check_frozen_writes;

type Key = (usize, usize);

/// How a value relates to the global's objects, most dangerous last. `Whole`: the value is one of
/// them. `D1`: a fresh container whose elements are. `D2`, `D3`: containers of those.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Lvl {
    None,
    D3,
    D2,
    D1,
    Whole,
}

impl Lvl {
    /// The level of an element read out of a value of this level.
    fn elem(self) -> Lvl {
        match self {
            Lvl::None => Lvl::None,
            Lvl::D3 => Lvl::D2,
            Lvl::D2 => Lvl::D1,
            Lvl::D1 | Lvl::Whole => Lvl::Whole,
        }
    }

    /// The level of a fresh container holding values of this level.
    fn container(self) -> Lvl {
        match self {
            Lvl::None => Lvl::None,
            Lvl::Whole => Lvl::D1,
            Lvl::D1 => Lvl::D2,
            Lvl::D2 => Lvl::D3,
            Lvl::D3 => Lvl::Whole,
        }
    }
}

struct TopVal<'a> {
    name: &'a str,
    ty: &'a Type,
    init: &'a TypedExpr,
    is_var: bool,
}

struct ModInfo<'a> {
    module: &'a TypedModule,
    key: Option<&'a str>,
    tops: BTreeMap<usize, TopVal<'a>>,
    by_name: HashMap<&'a str, Vec<usize>>,
    fn_by_slot: HashMap<usize, &'a TypedExpr>,
    /// import binding slot -> (target module if loaded, path, exported name)
    imports: HashMap<usize, (Option<usize>, &'a str, &'a str)>,
    foreign: HashMap<usize, (&'a str, &'a str)>,
}

struct Prog<'a> {
    mods: Vec<ModInfo<'a>>,
    by_key: HashMap<&'a str, usize>,
    fn_info: HashMap<usize, (usize, &'a TypedExpr)>,
}

fn ptr_of(e: &TypedExpr) -> usize {
    e as *const TypedExpr as usize
}

fn collect_fns<'a>(
    m: usize,
    e: &'a TypedExpr,
    fn_by_slot: &mut HashMap<usize, &'a TypedExpr>,
    fn_info: &mut HashMap<usize, (usize, &'a TypedExpr)>,
) {
    if let TypedExpr::Function { .. } = e {
        fn_info.insert(ptr_of(e), (m, e));
    }
    if let TypedExpr::Block { stmts, .. } = e {
        for s in stmts {
            if let TypedStmt::Val { slot, value, .. } = s {
                if let f @ TypedExpr::Function { .. } = strip_coerce(value) {
                    fn_by_slot.insert(*slot, f);
                }
            }
        }
    }
    for_each_child(e, &mut |c| collect_fns(m, c, fn_by_slot, fn_info));
}

impl<'a> Prog<'a> {
    fn new(main: &'a TypedModule, imports: &'a std::collections::BTreeMap<String, TypedModule>, entry_key: &'a str) -> Self {
        let mut keys: Vec<&'a String> = imports.keys().collect();
        keys.sort();
        let mut mods: Vec<ModInfo<'a>> = Vec::new();
        let mut by_key: HashMap<&'a str, usize> = HashMap::new();
        // A module that imports the entry module back names it by the entry's key.
        by_key.insert(entry_key, 0);
        let mut entries: Vec<(Option<&'a str>, &'a TypedModule)> = vec![(None, main)];
        for k in keys {
            entries.push((Some(k.as_str()), &imports[k]));
        }
        for (i, (key, module)) in entries.iter().enumerate() {
            if let Some(k) = key {
                by_key.insert(*k, i);
            }
            mods.push(ModInfo {
                module: *module,
                key: *key,
                tops: BTreeMap::new(),
                by_name: HashMap::new(),
                fn_by_slot: HashMap::new(),
                imports: HashMap::new(),
                foreign: HashMap::new(),
            });
        }
        let mut fn_info: HashMap<usize, (usize, &'a TypedExpr)> = HashMap::new();
        for (m, (_, module)) in entries.iter().enumerate() {
            let mut tops: BTreeMap<usize, TopVal<'a>> = BTreeMap::new();
            let mut by_name: HashMap<&'a str, Vec<usize>> = HashMap::new();
            let mut fn_by_slot: HashMap<usize, &'a TypedExpr> = HashMap::new();
            let mut imps: HashMap<usize, (Option<usize>, &'a str, &'a str)> = HashMap::new();
            let mut foreign: HashMap<usize, (&'a str, &'a str)> = HashMap::new();
            for s in &module.statements {
                match s {
                    TypedStmt::Val { slot, name, value, ty, .. }
                    | TypedStmt::Var { slot, name, value, ty, .. } => {
                        let is_var = matches!(s, TypedStmt::Var { .. });
                        if let Some(n) = name {
                            by_name.entry(n.as_str()).or_default().push(*slot);
                            tops.insert(*slot, TopVal { name: n, ty, init: value, is_var });
                        }
                        if let f @ TypedExpr::Function { .. } = strip_coerce(value) {
                            fn_by_slot.insert(*slot, f);
                        }
                        collect_fns(m, value, &mut fn_by_slot, &mut fn_info);
                    }
                    TypedStmt::Destructure { fields, rest, value, obj_ty, .. } => {
                        for (name, slot, ty) in fields {
                            by_name.entry(name.as_str()).or_default().push(*slot);
                            tops.insert(*slot, TopVal { name, ty, init: value, is_var: false });
                        }
                        if let Some(r) = rest {
                            tops.insert(*r, TopVal { name: "...rest", ty: obj_ty, init: value, is_var: false });
                        }
                        collect_fns(m, value, &mut fn_by_slot, &mut fn_info);
                    }
                    TypedStmt::ArrayDestructure { elements, value, elem_ty, rest, .. } => {
                        for (_, slot, ty) in elements {
                            tops.insert(*slot, TopVal { name: "element", ty, init: value, is_var: false });
                        }
                        if let Some((r, _)) = rest {
                            tops.insert(*r, TopVal { name: "...rest", ty: elem_ty, init: value, is_var: false });
                        }
                        collect_fns(m, value, &mut fn_by_slot, &mut fn_info);
                    }
                    TypedStmt::Expr(e) => collect_fns(m, e, &mut fn_by_slot, &mut fn_info),
                    TypedStmt::Import { path, bindings, .. } => {
                        for b in bindings {
                            imps.insert(b.slot, (by_key.get(path.as_str()).copied(), path.as_str(), b.name.as_str()));
                        }
                    }
                    TypedStmt::ForeignImport { path, bindings, .. } => {
                        for b in bindings {
                            foreign.insert(b.slot, (path.as_str(), b.name.as_str()));
                        }
                    }
                }
            }
            let info = &mut mods[m];
            info.tops = tops;
            info.by_name = by_name;
            info.fn_by_slot = fn_by_slot;
            info.imports = imps;
            info.foreign = foreign;
        }
        Prog { mods, by_key, fn_info }
    }

    /// The module-level aggregates a recorded thread read stands for.
    fn expand(&self, m: usize, root: &ThreadRoot, out: &mut Vec<Key>, seen: &mut HashSet<(usize, String)>) {
        match root {
            ThreadRoot::Own { slot, name } => {
                if seen.insert((m, format!("{name}#{slot}"))) {
                    out.push((m, *slot));
                }
            }
            ThreadRoot::Imported { path, name } => {
                let Some(&tm) = self.by_key.get(path.as_str()) else { return };
                if !seen.insert((tm, name.clone())) {
                    return;
                }
                if let Some(reach) = self.mods[tm].module.agg_reach.get(name) {
                    for r in reach {
                        self.expand(tm, r, out, seen);
                    }
                }
                if let Some(slots) = self.mods[tm].by_name.get(name.as_str()) {
                    for s in slots {
                        let t = &self.mods[tm].tops[s];
                        if !t.is_var && !matches!(strip_coerce(t.init), TypedExpr::Function { .. }) {
                            out.push((tm, *s));
                        }
                    }
                }
            }
        }
    }
}

/// True when the expression is a call of the stdlib `frozen` / the `lin_freeze` intrinsic.
fn is_frozen_init(p: &Prog, m: usize, e: &TypedExpr) -> bool {
    let TypedExpr::Call { func, .. } = strip_coerce(e) else { return false };
    let TypedExpr::LocalGet { slot, .. } = strip_coerce(func) else { return false };
    let info = &p.mods[m];
    info.module.intrinsics.get(slot).is_some_and(|n| n == "lin_freeze")
        || info.imports.get(slot).is_some_and(|(_, path, name)| *path == "std/async" && *name == "frozen")
}

fn base_slot(e: &TypedExpr) -> Option<usize> {
    match strip_coerce(e) {
        TypedExpr::LocalGet { slot, .. } => Some(*slot),
        TypedExpr::Index { object, .. } | TypedExpr::FieldGet { object, .. } => base_slot(object),
        _ => None,
    }
}

fn ty_of(e: &TypedExpr) -> Option<&Type> {
    Some(match e {
        TypedExpr::LocalGet { ty, .. } => ty,
        TypedExpr::Coerce { to, .. } | TypedExpr::Retag { to, .. } => to,
        TypedExpr::Call { result_type, .. } => result_type,
        TypedExpr::Index { result_type, .. } | TypedExpr::FieldGet { result_type, .. } => result_type,
        TypedExpr::If { result_type, .. } | TypedExpr::Match { result_type, .. } => result_type,
        TypedExpr::Block { ty, .. } => ty,
        _ => return None,
    })
}

fn is_fn_typed(e: &TypedExpr) -> bool {
    match e {
        TypedExpr::Function { .. } => true,
        other => ty_of(other).is_some_and(|t| matches!(t, Type::Function { .. })),
    }
}

/// Runtime functions that copy their array arguments into a fresh array (documented in std/array).
const FRESH_CONTAINER_RESULT: [&str; 5] = [
    "lin_array_slice_dyn",
    "lin_array_append_dyn",
    "lin_array_prepend_dyn",
    "lin_array_unique",
    "lin_array_concat_dyn",
];

fn is_runtime_mutator(name: &str) -> bool {
    const MARKS: [&str; 10] =
        ["push", "_set", "insert", "remove", "pop", "splice", "swap", "shuffle", "truncate", "clear"];
    MARKS.iter().any(|m| name.contains(m))
}

#[derive(Default, Clone)]
struct FnSet {
    fns: BTreeSet<usize>,
    unknown: bool,
}

enum Callee {
    Intrinsic(String),
    Foreign(&'static str, String),
    Fns(FnSet),
}

struct Analysis<'p, 'a> {
    p: &'p Prog<'a>,
    v: HashMap<Key, Lvl>,
    r: HashMap<usize, Lvl>,
    ff: HashMap<Key, FnSet>,
    escaped: HashSet<usize>,
    /// A tracked value can reach a caller of an escaped function.
    leaked: bool,
    violation: Option<String>,
    /// A violation that depends on a function set still being filled in: only trusted once a
    /// pass changes nothing.
    soft: Option<String>,
    changed: bool,
    /// Highest level reached by a `return` value of each function being walked (innermost last).
    early_returns: Vec<Lvl>,
}

impl<'p, 'a> Analysis<'p, 'a> {
    fn new(p: &'p Prog<'a>) -> Self {
        Self {
            p,
            v: HashMap::new(),
            r: HashMap::new(),
            ff: HashMap::new(),
            escaped: HashSet::new(),
            leaked: false,
            violation: None,
            soft: None,
            changed: false,
            early_returns: Vec::new(),
        }
    }

    fn violate(&mut self, m: usize, what: &str) {
        if self.violation.is_none() {
            let place = match self.p.mods[m].key {
                Some(k) if !k.starts_with("std/") => format!(" in module \"{k}\""),
                _ => String::new(),
            };
            self.violation = Some(format!("{what}{place}"));
        }
    }

    fn violate_soft(&mut self, m: usize, what: &str) {
        if self.soft.is_none() {
            let place = match self.p.mods[m].key {
                Some(k) if !k.starts_with("std/") => format!(" in module \"{k}\""),
                _ => String::new(),
            };
            self.soft = Some(format!("{what}{place}"));
        }
    }

    fn lvl(&self, key: Key) -> Lvl {
        self.v.get(&key).copied().unwrap_or(Lvl::None)
    }

    fn raise_any(&mut self, key: Key, l: Lvl) {
        if l == Lvl::None {
            return;
        }
        let e = self.v.entry(key).or_insert(Lvl::None);
        if l > *e {
            *e = l;
            self.changed = true;
        }
        if let Some((Some(tm), _, name)) = self.p.mods[key.0].imports.get(&key.1) {
            let slots = self.p.mods[*tm].by_name.get(name).cloned().unwrap_or_default();
            for s in slots {
                let e = self.v.entry((*tm, s)).or_insert(Lvl::None);
                if l > *e {
                    *e = l;
                    self.changed = true;
                }
            }
        }
    }

    fn raise(&mut self, key: Key, l: Lvl, ty: &Type) {
        if !immutable_shareable(ty) {
            self.raise_any(key, l);
        }
    }

    fn sync_imports(&mut self) {
        let p = self.p;
        for (m, info) in p.mods.iter().enumerate() {
            for (slot, (tm, _, name)) in &info.imports {
                let Some(tm) = tm else { continue };
                let Some(slots) = p.mods[*tm].by_name.get(name) else { continue };
                for s in slots {
                    let a = self.lvl((m, *slot));
                    let b = self.lvl((*tm, *s));
                    if a > b {
                        self.v.insert((*tm, *s), a);
                        self.changed = true;
                    } else if b > a {
                        self.v.insert((m, *slot), b);
                        self.changed = true;
                    }
                }
            }
        }
    }

    /// The functions an expression of function type may evaluate to.
    fn fv(&self, m: usize, e: &TypedExpr) -> FnSet {
        let mut out = FnSet::default();
        self.fv_into(m, e, &mut out, 0);
        out
    }

    fn fv_into(&self, m: usize, e: &TypedExpr, out: &mut FnSet, depth: usize) {
        if depth > 6 {
            out.unknown = true;
            return;
        }
        match strip_coerce(e) {
            f @ TypedExpr::Function { .. } => {
                out.fns.insert(ptr_of(f));
            }
            TypedExpr::LocalGet { slot, .. } => {
                let info = &self.p.mods[m];
                if let Some(f) = info.fn_by_slot.get(slot) {
                    out.fns.insert(ptr_of(f));
                } else if let Some((tm, _, name)) = info.imports.get(slot) {
                    let Some(tm) = tm else {
                        out.unknown = true;
                        return;
                    };
                    let slots = self.p.mods[*tm].by_name.get(name);
                    let mut any = false;
                    for s in slots.into_iter().flatten() {
                        if let Some(f) = self.p.mods[*tm].fn_by_slot.get(s) {
                            out.fns.insert(ptr_of(f));
                            any = true;
                        }
                    }
                    if !any {
                        out.unknown = true;
                    }
                } else if let Some(set) = self.ff.get(&(m, *slot)) {
                    out.fns.extend(set.fns.iter().copied());
                    out.unknown |= set.unknown;
                } else {
                    out.unknown = true;
                }
            }
            TypedExpr::If { then_br, else_br, .. } => {
                self.fv_into(m, then_br, out, depth + 1);
                self.fv_into(m, else_br, out, depth + 1);
            }
            TypedExpr::Block { expr, .. } => self.fv_into(m, expr, out, depth + 1),
            _ => out.unknown = true,
        }
    }

    fn escape(&mut self, ptr: usize) {
        if !self.escaped.insert(ptr) {
            return;
        }
        self.changed = true;
        if self.leaked {
            self.track_params(ptr);
        }
    }

    fn track_params(&mut self, ptr: usize) {
        let p = self.p;
        if let Some((fm, TypedExpr::Function { params, .. })) = p.fn_info.get(&ptr) {
            for prm in params {
                self.raise((*fm, prm.slot), Lvl::Whole, &prm.ty);
            }
        }
    }

    fn leak(&mut self) {
        if self.leaked {
            return;
        }
        self.leaked = true;
        self.changed = true;
        for f in self.escaped.clone() {
            self.track_params(f);
        }
    }

    /// The level an escaped function returns: what a call of an unknown function may give back.
    fn escaped_return(&self) -> Lvl {
        self.escaped.iter().filter_map(|f| self.r.get(f).copied()).max().unwrap_or(Lvl::None)
    }

    fn escape_set(&mut self, set: &FnSet) {
        for f in set.fns.clone() {
            self.escape(f);
        }
    }

    fn resolve(&self, m: usize, func: &TypedExpr) -> Callee {
        let info = &self.p.mods[m];
        if let TypedExpr::LocalGet { slot, .. } = strip_coerce(func) {
            if let Some(n) = info.module.intrinsics.get(slot) {
                return Callee::Intrinsic(n.clone());
            }
            if let Some((path, name)) = info.foreign.get(slot) {
                let path: &'static str = if *path == "lin-runtime" { "lin-runtime" } else { "foreign" };
                return Callee::Foreign(path, (*name).to_string());
            }
            if let Some((Some(tm), _, name)) = info.imports.get(slot) {
                let target = &self.p.mods[*tm];
                for s in target.by_name.get(name).into_iter().flatten() {
                    if let Some(TypedExpr::LocalGet { slot: s2, .. }) = target.tops.get(s).map(|t| strip_coerce(t.init)) {
                        if let Some(n) = target.module.intrinsics.get(s2) {
                            return Callee::Intrinsic(n.clone());
                        }
                    }
                }
            }
        }
        Callee::Fns(self.fv(m, func))
    }

    /// A function whose whole body is one intrinsic call fed by its own parameters
    /// (`val map = (arr, f) => lin_map(arr, f)`): the intrinsic name and, per intrinsic argument,
    /// the parameter it forwards. Calls of it are modelled as the intrinsic itself so a callback
    /// passed at one call site is not mixed with those of every other.
    fn forwarding(&self, ptr: usize) -> Option<(String, Vec<usize>)> {
        let (fm, TypedExpr::Function { params, body, .. }) = self.p.fn_info.get(&ptr)? else { return None };
        let mut b: &TypedExpr = strip_coerce(body);
        while let TypedExpr::Block { stmts, expr, .. } = b {
            if !stmts.is_empty() {
                return None;
            }
            b = strip_coerce(expr);
        }
        let TypedExpr::Call { func, args, .. } = b else { return None };
        let TypedExpr::LocalGet { slot, .. } = strip_coerce(func) else { return None };
        let name = self.p.mods[*fm].module.intrinsics.get(slot)?.clone();
        let mut idx = Vec::new();
        for a in args {
            let TypedExpr::LocalGet { slot: s, .. } = strip_coerce(a) else { return None };
            idx.push(params.iter().position(|p| p.slot == *s)?);
        }
        Some((name, idx))
    }

    fn walk_fn_body(&mut self, m: usize, f: &'a TypedExpr) {
        let TypedExpr::Function { params, body, ret_type, .. } = f else { return };
        for prm in params {
            if let Some(d) = &prm.default {
                self.walk(m, d);
            }
        }
        self.early_returns.push(Lvl::None);
        let tail = self.walk(m, body);
        let l = tail.max(self.early_returns.pop().unwrap_or(Lvl::None));
        if !immutable_shareable(ret_type) && l > Lvl::None {
            let e = self.r.entry(ptr_of(f)).or_insert(Lvl::None);
            if l > *e {
                *e = l;
                self.changed = true;
            }
        }
    }

    fn fn_arg(&mut self, m: usize, a: &'a TypedExpr) {
        match strip_coerce(a) {
            f @ TypedExpr::Function { .. } => self.walk_fn_body(m, f),
            TypedExpr::LocalGet { .. } => {}
            other => {
                self.walk(m, other);
            }
        }
    }

    fn walk_arg(&mut self, m: usize, a: &'a TypedExpr) -> Lvl {
        if is_fn_typed(a) {
            self.fn_arg(m, a);
            Lvl::None
        } else {
            self.walk(m, a)
        }
    }

    fn ret_of(&self, set: &FnSet) -> Lvl {
        let known = set.fns.iter().map(|f| self.r.get(f).copied().unwrap_or(Lvl::None)).max().unwrap_or(Lvl::None);
        if set.unknown {
            known.max(self.escaped_return())
        } else {
            known
        }
    }

    /// Hand `levels` to the parameters of every function the callback expression may be, and
    /// return the level of what they return.
    fn apply_cb(&mut self, m: usize, cb: &'a TypedExpr, levels: &[Lvl]) -> Lvl {
        let set = self.fv(m, cb);
        if set.unknown && levels.iter().any(|l| *l > Lvl::None) {
            self.violate_soft(m, "an element of it is handed to a function the analysis cannot resolve");
        }
        let p = self.p;
        for f in &set.fns {
            if let Some((fm, TypedExpr::Function { params, .. })) = p.fn_info.get(f) {
                for (i, l) in levels.iter().enumerate() {
                    if let Some(prm) = params.get(i) {
                        self.raise((*fm, prm.slot), *l, &prm.ty);
                    }
                }
            }
        }
        self.ret_of(&set)
    }

    fn store(&mut self, m: usize, container: &TypedExpr, v: Lvl) {
        if v == Lvl::None {
            return;
        }
        match base_slot(container) {
            Some(s) => self.raise_any((m, s), v.container()),
            None => self.violate(m, "it is stored into a container the analysis cannot follow"),
        }
    }

    fn bind_pattern(&mut self, m: usize, pat: &'a TypedPattern, l: Lvl, top: bool) {
        let inner = l.elem();
        match pat {
            TypedPattern::Binding(slot, ty, _) => {
                self.raise((m, *slot), if top { l } else { inner }, ty);
            }
            TypedPattern::Object { fields, rest, .. } => {
                for f in fields {
                    if let Some(bs) = f.binding_slot {
                        self.raise((m, bs), inner, &f.ty);
                    }
                    if let Some(v) = &f.value_pattern {
                        self.walk(m, v);
                    }
                }
                if let Some(r) = rest {
                    self.raise_any((m, *r), inner.container());
                }
            }
            TypedPattern::Array { elements, rest, rest_ty, .. } => {
                for e in elements {
                    self.bind_pattern(m, e, l, false);
                }
                if let Some(r) = rest {
                    self.raise((m, *r), inner.container(), rest_ty);
                }
            }
            TypedPattern::Literal(e) => {
                self.walk(m, e);
            }
            TypedPattern::TypeCheck(..) | TypedPattern::TypeCheckDeep(..) | TypedPattern::Wildcard(_) => {}
        }
    }

    fn walk_stmt(&mut self, m: usize, s: &'a TypedStmt) {
        match s {
            TypedStmt::Val { slot, value, ty, .. } | TypedStmt::Var { slot, value, ty, .. } => {
                if let f @ TypedExpr::Function { .. } = strip_coerce(value) {
                    self.walk_fn_body(m, f);
                } else {
                    let l = self.walk(m, value);
                    self.raise((m, *slot), l, ty);
                }
            }
            TypedStmt::Destructure { obj_slot, value, obj_ty, fields, rest, .. } => {
                let l = self.walk(m, value);
                self.raise((m, *obj_slot), l, obj_ty);
                let inner = l.elem();
                for (_, slot, ty) in fields {
                    self.raise((m, *slot), inner, ty);
                }
                if let Some(r) = rest {
                    self.raise_any((m, *r), inner.container());
                }
            }
            TypedStmt::ArrayDestructure { arr_slot, value, elem_ty, elements, rest, .. } => {
                let l = self.walk(m, value);
                self.raise((m, *arr_slot), l, &Type::Array(Box::new(elem_ty.clone())));
                let inner = l.elem();
                for (_, slot, ty) in elements {
                    self.raise((m, *slot), inner, ty);
                }
                if let Some((r, _)) = rest {
                    self.raise_any((m, *r), inner.container());
                }
            }
            TypedStmt::Expr(e) => {
                self.walk(m, e);
            }
            TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => {}
        }
    }

    fn walk(&mut self, m: usize, e: &'a TypedExpr) -> Lvl {
        if self.violation.is_some() {
            return Lvl::None;
        }
        match e {
            TypedExpr::IntLit(..)
            | TypedExpr::FloatLit(..)
            | TypedExpr::StringLit(..)
            | TypedExpr::BoolLit(..)
            | TypedExpr::NullLit(_)
            | TypedExpr::Fault { .. } => Lvl::None,
            TypedExpr::LocalGet { slot, .. } => {
                let p = self.p;
                let info = &p.mods[m];
                if let Some(f) = info.fn_by_slot.get(slot) {
                    self.escape(ptr_of(f));
                } else if let Some((Some(tm), _, name)) = info.imports.get(slot) {
                    for s in p.mods[*tm].by_name.get(name).into_iter().flatten() {
                        if let Some(f) = p.mods[*tm].fn_by_slot.get(s) {
                            self.escape(ptr_of(f));
                        }
                    }
                } else if let Some(held) = self.ff.get(&(m, *slot)).cloned() {
                    self.escape_set(&held);
                }
                self.lvl((m, *slot))
            }
            TypedExpr::LocalSet { slot, value, ty, .. } => {
                let l = self.walk(m, value);
                self.raise((m, *slot), l, ty);
                l
            }
            TypedExpr::BinaryOp { left, right, result_type, .. } => {
                let l = self.walk(m, left).max(self.walk(m, right));
                if immutable_shareable(result_type) {
                    Lvl::None
                } else {
                    l.elem().container()
                }
            }
            TypedExpr::UnaryOp { operand, .. } => {
                self.walk(m, operand);
                Lvl::None
            }
            TypedExpr::Coerce { expr, .. } | TypedExpr::Retag { expr, .. } => self.walk(m, expr),
            TypedExpr::Call { func, args, result_type, .. } => self.walk_call(m, func, args, result_type),
            TypedExpr::If { cond, then_br, else_br, .. } => {
                self.walk(m, cond);
                self.walk(m, then_br).max(self.walk(m, else_br))
            }
            TypedExpr::FromJson { value, .. } => {
                self.walk(m, value);
                Lvl::None
            }
            TypedExpr::Match { scrutinee, arms, .. } => {
                let s = self.walk(m, scrutinee);
                let mut out = Lvl::None;
                for arm in arms {
                    match &arm.pattern {
                        TypedMatchPattern::Is(p) | TypedMatchPattern::Has(p) => self.bind_pattern(m, p, s, true),
                        TypedMatchPattern::Else => {}
                    }
                    if let Some(g) = &arm.guard {
                        self.walk(m, g);
                    }
                    out = out.max(self.walk(m, &arm.body));
                }
                out
            }
            TypedExpr::Block { stmts, expr, .. } => {
                for s in stmts {
                    self.walk_stmt(m, s);
                }
                self.walk(m, expr)
            }
            f @ TypedExpr::Function { .. } => {
                self.walk_fn_body(m, f);
                self.escape(ptr_of(f));
                Lvl::None
            }
            TypedExpr::MakeObject { fields, spreads, computed_fields, .. } => {
                let mut l = Lvl::None;
                for (_, v) in fields {
                    l = l.max(self.walk(m, v));
                }
                for s in spreads {
                    l = l.max(self.walk(m, s).elem());
                }
                for (k, v) in computed_fields {
                    self.walk(m, k);
                    l = l.max(self.walk(m, v));
                }
                l.container()
            }
            TypedExpr::MakeArray { elements, spreads, .. } => {
                let mut l = Lvl::None;
                for v in elements {
                    l = l.max(self.walk(m, v));
                }
                for (_, s) in spreads {
                    l = l.max(self.walk(m, s).elem());
                }
                l.container()
            }
            TypedExpr::Index { object, key, result_type, .. } => {
                let o = self.walk(m, object);
                self.walk(m, key);
                if immutable_shareable(result_type) {
                    Lvl::None
                } else {
                    o.elem()
                }
            }
            TypedExpr::FieldGet { object, result_type, .. } => {
                let o = self.walk(m, object);
                if immutable_shareable(result_type) {
                    Lvl::None
                } else {
                    o.elem()
                }
            }
            TypedExpr::IndexSet { object, key, value, .. } => {
                let o = self.walk(m, object);
                self.walk(m, key);
                let v = self.walk(m, value);
                if o == Lvl::Whole {
                    self.violate(m, "an element or field of it is assigned");
                } else {
                    self.store(m, object, v);
                }
                v
            }
            TypedExpr::StringInterp { parts, .. } => {
                for part in parts {
                    if let TypedStringPart::Expr(x) = part {
                        self.walk(m, x);
                    }
                }
                Lvl::None
            }
            TypedExpr::Is { expr, pattern, .. } => {
                let l = self.walk(m, expr);
                self.bind_pattern(m, pattern, l, true);
                Lvl::None
            }
            TypedExpr::Return { value, .. } => {
                let l = self.walk(m, value);
                if let Some(acc) = self.early_returns.last_mut() {
                    *acc = (*acc).max(l);
                }
                Lvl::None
            }
        }
    }

    fn walk_call(&mut self, m: usize, func: &'a TypedExpr, args: &'a [TypedExpr], result_type: &Type) -> Lvl {
        let callee = self.resolve(m, func);
        if !matches!(strip_coerce(func), TypedExpr::LocalGet { .. }) {
            if let f @ TypedExpr::Function { .. } = strip_coerce(func) {
                self.walk_fn_body(m, f);
            } else {
                self.walk(m, func);
            }
        }
        let lv: Vec<Lvl> = args.iter().map(|a| self.walk_arg(m, a)).collect();
        let any = lv.iter().any(|l| *l > Lvl::None);
        if let Callee::Fns(set) = &callee {
            if set.fns.len() == 1 && !set.unknown {
                let f = *set.fns.iter().next().unwrap();
                if let Some((name, idx)) = self.forwarding(f) {
                    if idx.iter().all(|j| *j < args.len()) {
                        let margs: Vec<&'a TypedExpr> = idx.iter().map(|j| &args[*j]).collect();
                        let mlv: Vec<Lvl> = idx.iter().map(|j| lv[*j]).collect();
                        return self.intrinsic(m, &name, &margs, &mlv, result_type);
                    }
                }
            }
        }
        match callee {
            Callee::Fns(set) => {
                let p = self.p;
                for f in &set.fns {
                    let Some((fm, TypedExpr::Function { params, .. })) = p.fn_info.get(f) else { continue };
                    for (i, prm) in params.iter().enumerate() {
                        let Some(a) = args.get(i) else { continue };
                        if matches!(prm.ty, Type::Function { .. }) {
                            let add = self.fv(m, a);
                            let e = self.ff.entry((*fm, prm.slot)).or_default();
                            let before = (e.fns.len(), e.unknown);
                            e.fns.extend(add.fns.iter().copied());
                            e.unknown |= add.unknown;
                            if (e.fns.len(), e.unknown) != before {
                                self.changed = true;
                            }
                        } else {
                            self.raise((*fm, prm.slot), lv[i], &prm.ty);
                        }
                    }
                }
                if set.unknown || set.fns.is_empty() {
                    if any {
                        self.violate_soft(m, "it is handed to a function the analysis cannot resolve");
                    }
                    for a in args {
                        if is_fn_typed(a) {
                            let s = self.fv(m, a);
                            self.escape_set(&s);
                        }
                    }
                }
                let r = self.ret_of(&set);
                if immutable_shareable(result_type) {
                    Lvl::None
                } else {
                    r
                }
            }
            Callee::Foreign(path, name) => {
                if path != "lin-runtime" {
                    if any {
                        self.violate(m, "it is handed to a foreign function");
                    }
                    return Lvl::None;
                }
                if any && args.iter().any(is_fn_typed) {
                    self.leak();
                }
                if is_runtime_mutator(&name) {
                    if lv.first() == Some(&Lvl::Whole) {
                        self.violate(m, &format!("it is mutated by `{name}`"));
                    } else if let Some(a0) = args.first() {
                        let rest = lv.iter().skip(1).copied().max().unwrap_or(Lvl::None);
                        self.store(m, a0, rest);
                    }
                    return Lvl::None;
                }
                if immutable_shareable(result_type) {
                    return Lvl::None;
                }
                let top = lv.iter().copied().max().unwrap_or(Lvl::None);
                if FRESH_CONTAINER_RESULT.contains(&name.as_str()) {
                    top.elem().container()
                } else {
                    top
                }
            }
            Callee::Intrinsic(name) => {
                let margs: Vec<&'a TypedExpr> = args.iter().collect();
                self.intrinsic(m, &name, &margs, &lv, result_type)
            }
        }
    }

    fn intrinsic(&mut self, m: usize, name: &str, args: &[&'a TypedExpr], lv: &[Lvl], result_type: &Type) -> Lvl {
        let a0 = lv.first().copied().unwrap_or(Lvl::None);
        let elem = a0.elem();
        match name {
            "lin_for" | "lin_while" | "lin_some" | "lin_every" => {
                if let Some(cb) = args.get(1) {
                    self.apply_cb(m, cb, &[elem, Lvl::None]);
                }
                Lvl::None
            }
            "lin_find" => {
                if let Some(cb) = args.get(1) {
                    self.apply_cb(m, cb, &[elem, Lvl::None]);
                }
                if immutable_shareable(result_type) {
                    Lvl::None
                } else {
                    elem
                }
            }
            "lin_list_copy" | "lin_list_reversed" => elem.container(),
            "lin_filter" => {
                if let Some(cb) = args.get(1) {
                    self.apply_cb(m, cb, &[elem, Lvl::None]);
                }
                elem.container()
            }
            "lin_map" => {
                let ret = match args.get(1) {
                    Some(cb) => self.apply_cb(m, cb, &[elem, Lvl::None]),
                    None => Lvl::None,
                };
                ret.container()
            }
            "lin_reduce" => {
                let init = lv.get(1).copied().unwrap_or(Lvl::None);
                let Some(cb) = args.get(2) else { return Lvl::None };
                let set = self.fv(m, cb);
                let acc = init.max(self.ret_of(&set));
                let ret = self.apply_cb(m, cb, &[acc, elem, Lvl::None]);
                if immutable_shareable(result_type) {
                    Lvl::None
                } else {
                    init.max(ret)
                }
            }
            "lin_iter" | "lin_freeze" => a0,
            "lin_push" => {
                if a0 == Lvl::Whole {
                    self.violate(m, "it is mutated by `push`");
                } else if let (Some(c), Some(v)) = (args.first(), lv.get(1)) {
                    self.store(m, c, *v);
                }
                Lvl::None
            }
            "lin_list_remove_at" | "lin_list_move_last" => {
                if a0 == Lvl::Whole {
                    self.violate(m, "elements are removed from or moved in it");
                }
                Lvl::None
            }
            "lin_list_insert_index" => Lvl::None,
            "lin_array_set" | "lin_object_set" => {
                if a0 == Lvl::Whole {
                    self.violate(m, "an element or field of it is assigned");
                } else if let (Some(c), Some(v)) = (args.first(), lv.get(2)) {
                    self.store(m, c, *v);
                }
                Lvl::None
            }
            "lin_length" | "lin_keys" | "lin_to_string" | "lin_to_json" | "lin_print" | "lin_value_key"
            | "lin_exit" | "lin_array_allocate" | "lin_array_allocate_filled" | "lin_range" | "lin_async"
            | "lin_await" | "lin_parallel" | "lin_race" | "lin_timeout" | "lin_retry" | "lin_thread_pool"
            | "lin_pool_async" | "lin_worker" | "lin_serve" | "lin_request" | "lin_message" | "lin_close"
            | "lin_shared" | "lin_shared_get" | "lin_shared_set" | "lin_shared_with_lock" | "lin_deep_clone"
            | "lin_shallow_clone" => Lvl::None,
            _ => {
                if lv.iter().any(|l| *l > Lvl::None) {
                    self.violate(m, &format!("it is handed to `{name}`, which the analysis has no model for"));
                }
                for a in args {
                    if is_fn_typed(a) {
                        let s = self.fv(m, a);
                        self.escape_set(&s);
                    }
                }
                Lvl::None
            }
        }
    }

    fn run(&mut self, seeds: &[Key]) -> Option<String> {
        for s in seeds {
            self.v.insert(*s, Lvl::Whole);
        }
        let p = self.p;
        for _ in 0..64 {
            self.changed = false;
            self.soft = None;
            self.sync_imports();
            for (m, info) in p.mods.iter().enumerate() {
                for s in &info.module.statements {
                    self.walk_stmt(m, s);
                    if self.violation.is_some() {
                        return self.violation.clone();
                    }
                }
            }
            if self.escaped_return() > Lvl::None {
                self.leak();
            }
            if !self.changed {
                return self.violation.clone().or(self.soft.clone());
            }
        }
        Some("the analysis did not settle".to_string())
    }
}

/// What an initialiser may alias: the aggregate globals it reads, and those the functions it calls
/// or mentions can read. A call through a function value the analysis cannot name may reach any.
#[derive(Default)]
struct Seeds {
    out: Vec<Key>,
    visited_fns: HashSet<usize>,
    any: bool,
}

fn origin_seeds(p: &Prog, m: usize, e: &TypedExpr, sd: &mut Seeds) {
    match e {
        TypedExpr::LocalGet { slot, .. } => {
            seed_slot(p, m, *slot, sd);
            return;
        }
        TypedExpr::Call { func, .. } => {
            let known = match strip_coerce(func) {
                TypedExpr::Function { .. } => true,
                // A callee that is a parameter or local is a function the caller passed in: it is
                // walked where it appears as an argument.
                TypedExpr::LocalGet { .. } => true,
                _ => false,
            };
            if !known {
                sd.any = true;
            }
        }
        _ => {}
    }
    for_each_child(e, &mut |c| origin_seeds(p, m, c, sd));
}

fn seed_slot(p: &Prog, m: usize, slot: usize, sd: &mut Seeds) {
    let info = &p.mods[m];
    let visit = |tm: usize, s: usize, sd: &mut Seeds| {
        let t = &p.mods[tm].tops[&s];
        if matches!(t.ty, Type::Function { .. }) || matches!(strip_coerce(t.init), TypedExpr::Function { .. }) {
            if let f @ TypedExpr::Function { .. } = strip_coerce(t.init) {
                reach_fn(p, f, sd);
            } else {
                origin_seeds(p, tm, t.init, sd);
            }
        } else if !sd.out.contains(&(tm, s)) {
            sd.out.push((tm, s));
            origin_seeds(p, tm, t.init, sd);
        }
    };
    if info.tops.contains_key(&slot) {
        visit(m, slot, sd);
    } else if let Some((Some(tm), _, name)) = info.imports.get(&slot) {
        for s in p.mods[*tm].by_name.get(name).into_iter().flatten() {
            visit(*tm, *s, sd);
        }
    } else if let Some(f) = info.fn_by_slot.get(&slot) {
        reach_fn(p, f, sd);
    }
}

fn reach_fn(p: &Prog, f: &TypedExpr, sd: &mut Seeds) {
    if !sd.visited_fns.insert(ptr_of(f)) {
        return;
    }
    if let Some((fm, TypedExpr::Function { body, .. })) = p.fn_info.get(&ptr_of(f)) {
        origin_seeds(p, *fm, body, sd);
    }
}

/// Why `root` can change after construction, or `None` when nothing in the program can change it.
/// A function value built by a call (`val f = makeLookup(table)`) is judged by the aggregates it may
/// reach: it may read or write them from the thread that calls it.
fn mutation_reason(p: &Prog, root: Key) -> Option<String> {
    let t = p.mods[root.0].tops.get(&root.1)?;
    if is_frozen_init(p, root.0, t.init) {
        return None;
    }
    let is_fn = matches!(t.ty, Type::Function { .. });
    if !is_fn && immutable_shareable(t.ty) {
        return None;
    }
    let mut sd = Seeds::default();
    if !is_fn {
        sd.out.push(root);
    }
    origin_seeds(p, root.0, t.init, &mut sd);
    let mut seeds = sd.out;
    if sd.any {
        for (m, info) in p.mods.iter().enumerate() {
            for s in info.tops.keys() {
                if !seeds.contains(&(m, *s)) {
                    seeds.push((m, *s));
                }
            }
        }
    }
    seeds.retain(|k| {
        p.mods[k.0].tops.get(&k.1).is_some_and(|t| {
            !is_frozen_init(p, k.0, t.init)
                && !immutable_shareable(t.ty)
                && !matches!(t.ty, Type::Function { .. })
        })
    });
    if seeds.is_empty() {
        return None;
    }
    let mut a = Analysis::new(p);
    a.run(&seeds)
}

/// The top-level values another thread reads, as slots per module (`None` = the main module).
pub fn thread_visible_vals(
    main: &TypedModule,
    imports: &std::collections::BTreeMap<String, TypedModule>,
    entry_key: &str,
) -> HashMap<Option<String>, Vec<usize>> {
    let mut out: HashMap<Option<String>, Vec<usize>> = HashMap::new();
    let any = std::iter::once(main).chain(imports.values()).any(|m| !m.thread_reads.is_empty());
    if !any {
        return out;
    }
    let p = Prog::new(main, imports, entry_key);
    for (m, info) in p.mods.iter().enumerate() {
        for tr in &info.module.thread_reads {
            let mut roots = Vec::new();
            p.expand(m, &tr.root, &mut roots, &mut HashSet::new());
            for (module, slot) in roots {
                let slots = out.entry(p.mods[module].key.map(str::to_string)).or_default();
                if !slots.contains(&slot) {
                    slots.push(slot);
                }
            }
        }
    }
    out
}

/// The errors for thread reads of module-level aggregates that something in the program mutates,
/// each tagged with the module (`None` = the main module) whose source the span belongs to.
pub fn check_thread_reads(
    main: &TypedModule,
    imports: &std::collections::BTreeMap<String, TypedModule>,
    entry_key: &str,
) -> Vec<(Option<String>, Diagnostic)> {
    let any = std::iter::once(main).chain(imports.values()).any(|m| !m.thread_reads.is_empty());
    if !any {
        return Vec::new();
    }
    let p = Prog::new(main, imports, entry_key);
    let mut memo: HashMap<Key, Option<String>> = HashMap::new();
    let mut out = Vec::new();
    for (m, info) in p.mods.iter().enumerate() {
        for tr in &info.module.thread_reads {
            let mut roots = Vec::new();
            p.expand(m, &tr.root, &mut roots, &mut HashSet::new());
            for root in roots {
                let reason = memo.entry(root).or_insert_with(|| mutation_reason(&p, root)).clone();
                let Some(reason) = reason else { continue };
                let g = &p.mods[root.0].tops[&root.1];
                let d = Diagnostic::error(
                    tr.span,
                    format!(
                        "this function runs on another thread but uses {}{}, which every thread shares, but the program mutates `{}`: {reason}",
                        tr.what, tr.through, g.name
                    ),
                )
                .with_help(format!(
                    "a value read from several threads must never change: remove the mutation, make it read-only shared state with `frozen(...)` where it is defined, keep mutable state in a `Shared` box (`shared`/`withLock` from std/async), or bind a copy to a local `val` the thunk captures (captures are deep-copied)"
                ));
                out.push((info.key.map(|k| k.to_string()), d));
                break;
            }
        }
    }
    out
}
