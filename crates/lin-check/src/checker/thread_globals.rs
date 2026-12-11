//! ADR-144: code that runs on another thread must not reach shared mutable module state.
//!
//! A thunk handed to `async` / `parallel` / `retry` / `poolAsync`, a `worker` handler and an
//! `emitter` reducer run on another OS thread. Their CAPTURES are deep-copied at the boundary
//! (§24.7), but a module-level binding is not a capture: every thread that names it touches the one
//! program global. So the thunk, and every function of this module it reaches through calls or
//! function values, may only name module-level bindings whose value cannot change under it:
//! functions, scalars and strings, `Shared<T>` boxes, opaque handles, and `frozen(...)` values.
//! A `var`, or a `val` holding an array, record, map, iterator, stream or dynamic value, is a
//! compile-time error (a data race: `push` from two threads, or a representation conversion done
//! in place on read, #737).
//!
//! The analysis is per module. Functions of OTHER modules are not followed (their bodies are not
//! checked here; their own module-level state is their module's concern), and neither is a function
//! VALUE that arrives through a parameter or a call result.

use std::collections::{HashMap, HashSet};

use lin_common::{Diagnostic, Span};

use crate::typed_ir::*;
use crate::types::Type;

use super::Checker;

/// A module-level binding a thread must not name, and why.
struct Hazard {
    name: String,
    ty: Type,
    is_var: bool,
}

/// `(module, export)` pairs whose arguments run on another thread, and which of their arguments.
fn spawn_thunk_args(module: &str, export: &str) -> Option<&'static [usize]> {
    match (module, export) {
        ("std/async", "async" | "parallel" | "retry") => Some(&[0]),
        ("std/async", "poolAsync") => Some(&[1]),
        ("std/async", "worker") => Some(&[0, 1]),
        ("std/event", "emitter") => Some(&[0]),
        _ => None,
    }
}

fn intrinsic_thunk_args(name: &str) -> Option<&'static [usize]> {
    match name {
        "lin_async" | "lin_parallel" | "lin_retry" => Some(&[0]),
        "lin_pool_async" => Some(&[1]),
        "lin_worker" => Some(&[0, 1]),
        _ => None,
    }
}

/// True when a value of type `ty` cannot be changed through a shared reference: a scalar, a string,
/// a function, a `Shared` box (its own lock) or a handle. Anything else (arrays, records, maps,
/// iterators, streams, dynamic values) may be mutated, or re-represented in place, by a reader.
fn immutable_shareable(ty: &Type) -> bool {
    match ty {
        Type::Null
        | Type::Bool
        | Type::Int8
        | Type::Int16
        | Type::Int32
        | Type::Int64
        | Type::UInt8
        | Type::UInt16
        | Type::UInt32
        | Type::UInt64
        | Type::Float32
        | Type::Float64
        | Type::IntLit(_)
        | Type::Str
        | Type::StrLit(_)
        | Type::Never
        | Type::Function { .. }
        | Type::Shared(_)
        | Type::Promise(_)
        | Type::Opaque(..) => true,
        Type::Union(ms) => ms.iter().all(immutable_shareable),
        _ => false,
    }
}

fn strip_coerce(e: &TypedExpr) -> &TypedExpr {
    match e {
        TypedExpr::Coerce { expr, .. } => strip_coerce(expr),
        other => other,
    }
}

fn for_each_child<'a>(expr: &'a TypedExpr, f: &mut dyn FnMut(&'a TypedExpr)) {
    match expr {
        TypedExpr::BinaryOp { left, right, .. } => {
            f(left);
            f(right);
        }
        TypedExpr::UnaryOp { operand, .. } => f(operand),
        TypedExpr::Coerce { expr, .. } => f(expr),
        TypedExpr::LocalSet { value, .. } => f(value),
        TypedExpr::Call { func, args, .. } => {
            f(func);
            for a in args {
                f(a);
            }
        }
        TypedExpr::If {
            cond,
            then_br,
            else_br,
            ..
        } => {
            f(cond);
            f(then_br);
            f(else_br);
        }
        TypedExpr::FromJson { value, .. } => f(value),
        TypedExpr::Match {
            scrutinee, arms, ..
        } => {
            f(scrutinee);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    f(g);
                }
                f(&arm.body);
            }
        }
        TypedExpr::Block { stmts, expr, .. } => {
            for s in stmts {
                match s {
                    TypedStmt::Val { value, .. }
                    | TypedStmt::Var { value, .. }
                    | TypedStmt::Destructure { value, .. }
                    | TypedStmt::ArrayDestructure { value, .. } => f(value),
                    TypedStmt::Expr(e) => f(e),
                    TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => {}
                }
            }
            f(expr);
        }
        TypedExpr::Function { body, .. } => f(body),
        TypedExpr::MakeObject {
            fields,
            spreads,
            computed_fields,
            ..
        } => {
            for (_, v) in fields {
                f(v);
            }
            for s in spreads {
                f(s);
            }
            for (k, v) in computed_fields {
                f(k);
                f(v);
            }
        }
        TypedExpr::MakeArray {
            elements, spreads, ..
        } => {
            for e in elements {
                f(e);
            }
            for (_, s) in spreads {
                f(s);
            }
        }
        TypedExpr::Index { object, key, .. } => {
            f(object);
            f(key);
        }
        TypedExpr::FieldGet { object, .. } => f(object),
        TypedExpr::IndexSet {
            object, key, value, ..
        } => {
            f(object);
            f(key);
            f(value);
        }
        TypedExpr::StringInterp { parts, .. } => {
            for p in parts {
                if let TypedStringPart::Expr(e) = p {
                    f(e);
                }
            }
        }
        TypedExpr::Is { expr, .. } | TypedExpr::Has { expr, .. } => f(expr),
        TypedExpr::IntLit(..)
        | TypedExpr::FloatLit(..)
        | TypedExpr::StringLit(..)
        | TypedExpr::BoolLit(..)
        | TypedExpr::NullLit(_)
        | TypedExpr::LocalGet { .. } => {}
    }
}

struct Walk<'a> {
    hazards: &'a HashMap<usize, Hazard>,
    fns: &'a HashMap<usize, (String, &'a TypedExpr)>,
    visited: HashSet<usize>,
}

impl Walk<'_> {
    /// The first hazardous module-level binding `e` names (directly, or through this module's
    /// functions), with the chain of functions it went through.
    fn find(&mut self, e: &TypedExpr, via: &mut Vec<String>) -> Option<(usize, Vec<String>)> {
        if let TypedExpr::LocalGet { slot, .. } | TypedExpr::LocalSet { slot, .. } = e {
            // A `val` read narrowed to a shareable type (`if re is Error then .. else isMatch(re, ..)`
            // over a `Regex | Error` global) touches no shared refcount.
            let narrowed_shareable = matches!(e, TypedExpr::LocalGet { ty, .. } if immutable_shareable(ty))
                && self.hazards.get(slot).is_some_and(|h| !h.is_var);
            if self.hazards.contains_key(slot) && !narrowed_shareable {
                return Some((*slot, via.clone()));
            }
            if let Some((name, f)) = self.fns.get(slot) {
                if self.visited.insert(*slot) {
                    via.push(name.clone());
                    let hit = self.find(f, via);
                    via.pop();
                    if hit.is_some() {
                        return hit;
                    }
                }
            }
        }
        let mut hit = None;
        for_each_child(e, &mut |c| {
            if hit.is_none() {
                hit = self.find(c, via);
            }
        });
        hit
    }
}

impl Checker {
    /// ADR-144 (see the module docs): reject a thread-spawned function that reaches a shared mutable
    /// module-level binding.
    pub(super) fn check_thread_global_access(&mut self, stmts: &[TypedStmt]) {
        // slot -> (thunk argument indices, whether ADR-022's call-site check already reports a
        // module-level `var` named directly in the thunk: `async` only).
        let mut spawn_slots: HashMap<usize, (&'static [usize], bool)> = HashMap::new();
        let mut frozen_slots: HashSet<usize> = HashSet::new();
        for (slot, name) in &self.intrinsic_slots {
            if let Some(a) = intrinsic_thunk_args(name) {
                spawn_slots.insert(*slot, (a, name == "lin_async"));
            }
            if name == "lin_freeze" {
                frozen_slots.insert(*slot);
            }
        }
        for s in stmts {
            if let TypedStmt::Import { path, bindings, .. } = s {
                for b in bindings {
                    if let Some(a) = spawn_thunk_args(path, &b.name) {
                        spawn_slots.insert(b.slot, (a, path == "std/async" && b.name == "async"));
                    }
                    if path == "std/async" && b.name == "frozen" {
                        frozen_slots.insert(b.slot);
                    }
                }
            }
        }
        if spawn_slots.is_empty() {
            return;
        }
        let is_frozen = |v: &TypedExpr| {
            matches!(strip_coerce(v), TypedExpr::Call { func, .. }
                if matches!(func.as_ref(), TypedExpr::LocalGet { slot, .. } if frozen_slots.contains(slot)))
        };
        let mut hazards: HashMap<usize, Hazard> = HashMap::new();
        let mut fns: HashMap<usize, (String, &TypedExpr)> = HashMap::new();
        for s in stmts {
            match s {
                TypedStmt::Val {
                    slot,
                    name,
                    value,
                    ty,
                    ..
                } => {
                    let name = name.clone().unwrap_or_else(|| "_".to_string());
                    match strip_coerce(value) {
                        f @ TypedExpr::Function { .. } => {
                            fns.insert(*slot, (name, f));
                        }
                        _ if is_frozen(value) || immutable_shareable(ty) => {}
                        _ => {
                            hazards.insert(
                                *slot,
                                Hazard {
                                    name,
                                    ty: ty.clone(),
                                    is_var: false,
                                },
                            );
                        }
                    }
                }
                TypedStmt::Var { slot, name, ty, .. } => {
                    let name = name.clone().unwrap_or_else(|| "_".to_string());
                    hazards.insert(
                        *slot,
                        Hazard {
                            name,
                            ty: ty.clone(),
                            is_var: true,
                        },
                    );
                }
                TypedStmt::Destructure {
                    fields,
                    rest,
                    obj_ty,
                    value,
                    ..
                } => {
                    if !is_frozen(value) {
                        for (name, slot, ty) in fields {
                            if !immutable_shareable(ty) {
                                hazards.insert(
                                    *slot,
                                    Hazard {
                                        name: name.clone(),
                                        ty: ty.clone(),
                                        is_var: false,
                                    },
                                );
                            }
                        }
                        if let Some(r) = rest {
                            hazards.insert(
                                *r,
                                Hazard {
                                    name: "...rest".to_string(),
                                    ty: obj_ty.clone(),
                                    is_var: false,
                                },
                            );
                        }
                    }
                }
                TypedStmt::ArrayDestructure {
                    elements,
                    rest,
                    elem_ty,
                    value,
                    ..
                } => {
                    if !is_frozen(value) {
                        for (_, slot, ty) in elements {
                            if !immutable_shareable(ty) {
                                hazards.insert(
                                    *slot,
                                    Hazard {
                                        name: format!("element of slot {slot}"),
                                        ty: ty.clone(),
                                        is_var: false,
                                    },
                                );
                            }
                        }
                        if let Some((r, _)) = rest {
                            hazards.insert(
                                *r,
                                Hazard {
                                    name: "...rest".to_string(),
                                    ty: Type::Array(Box::new(elem_ty.clone())),
                                    is_var: false,
                                },
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        if hazards.is_empty() {
            return;
        }
        // Every spawn call in the module, with the thunk arguments that run on the other thread.
        type Sites<'e> = Vec<(Span, &'e TypedExpr, bool)>;
        let mut sites: Sites<'_> = Vec::new();
        fn collect<'e>(
            e: &'e TypedExpr,
            spawn: &HashMap<usize, (&'static [usize], bool)>,
            out: &mut Sites<'e>,
        ) {
            if let TypedExpr::Call { func, args, .. } = e {
                if let TypedExpr::LocalGet { slot, .. } = func.as_ref() {
                    if let Some((idx, adr022)) = spawn.get(slot) {
                        for &i in *idx {
                            if let Some(a) = args.get(i) {
                                out.push((a.span(), a, *adr022));
                            }
                        }
                    }
                }
            }
            for_each_child(e, &mut |c| collect(c, spawn, out));
        }
        for s in stmts {
            match s {
                TypedStmt::Val { value, .. }
                | TypedStmt::Var { value, .. }
                | TypedStmt::Destructure { value, .. }
                | TypedStmt::ArrayDestructure { value, .. } => {
                    collect(value, &spawn_slots, &mut sites)
                }
                TypedStmt::Expr(e) => collect(e, &spawn_slots, &mut sites),
                _ => {}
            }
        }
        let mut reported: HashSet<(u32, u32, usize)> = HashSet::new();
        for (span, arg, adr022) in sites {
            // The code that runs on the other thread: a function literal's body, a module function
            // named as the thunk, or each of those in an array literal (`parallel([...])`). Any other
            // argument expression runs on the CALLING thread to produce the function value.
            fn push_thunk<'e>(t: &'e TypedExpr, thunks: &mut Vec<&'e TypedExpr>) {
                let t = strip_coerce(t);
                if matches!(t, TypedExpr::Function { .. } | TypedExpr::LocalGet { .. }) {
                    thunks.push(t);
                }
            }
            let mut thunks: Vec<&TypedExpr> = Vec::new();
            match strip_coerce(arg) {
                TypedExpr::MakeArray { elements, .. } => {
                    for el in elements {
                        push_thunk(el, &mut thunks);
                    }
                }
                other => push_thunk(other, &mut thunks),
            }
            for t in thunks {
                // A module-level value passed as the argument (`parallel(tasks)`) is read on the
                // calling thread and handed over by the runtime; only a named module function's body
                // runs on the other thread.
                if matches!(t, TypedExpr::LocalGet { slot, .. } if hazards.contains_key(slot)) {
                    continue;
                }
                let mut walk = Walk {
                    hazards: &hazards,
                    fns: &fns,
                    visited: HashSet::new(),
                };
                let mut via = Vec::new();
                let Some((slot, via)) = walk.find(t, &mut via) else {
                    continue;
                };
                if !reported.insert((span.file_id, span.start, slot)) {
                    continue;
                }
                let h = &hazards[&slot];
                // ADR-022's own check (`first_mutable_capture`, which also looks inside lambdas nested
                // in the thunk since #819) reports a module `var` the `async` thunk names itself; this
                // pass reports the rest (reached through module functions, other spawns, aggregates).
                if adr022 && h.is_var && via.is_empty() {
                    continue;
                }
                let through = if via.is_empty() {
                    String::new()
                } else {
                    format!(" (through `{}`)", via.join("` -> `"))
                };
                let (what, help) = if h.is_var {
                    (
                        format!("module-level `var {}`", h.name),
                        "a module-level `var` is one global every thread shares; keep the state in a `Shared` box (`shared`/`withLock` from std/async), or return the result from the thunk and update the `var` on this thread".to_string(),
                    )
                } else {
                    (
                        format!("module-level `val {}` (`{}`)", h.name, h.ty),
                        format!(
                            "a module-level value is shared, not copied, by every thread that names it; make it read-only shared state with `val {} = frozen(...)`, box it in `Shared` for mutable state, or bind it to a local `val` the thunk captures (captures are deep-copied)",
                            h.name
                        ),
                    )
                };
                self.diagnostics.push(
                    Diagnostic::error(
                        span,
                        format!("this function runs on another thread but uses {what}{through}, which every thread shares"),
                    )
                    .with_help(help),
                );
            }
        }
    }
}
