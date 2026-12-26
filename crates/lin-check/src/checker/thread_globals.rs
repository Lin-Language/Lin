//! ADR-042: code that runs on another thread must not reach shared mutable module state.
//!
//! A thunk handed to `async` / `parallel` / `retry` / `poolAsync`, a `worker` handler, an `emitter`
//! reducer and the stages of a stream pipeline given to `promise` run on another OS thread. Their
//! CAPTURES are deep-copied at the boundary (§24.7), but a module-level binding is not a capture:
//! every thread that names it touches the one program global. So the thunk, and every function of
//! this module it reaches through calls or function values, may only name module-level bindings
//! whose value cannot change under it.
//!
//! Some of those are rejected here: a `var`, a function closing over a `var`, an iterator or stream,
//! and an import that reaches another module's `var`. A module-level `val` holding an array, record,
//! map or dynamic value, and any imported function or aggregate, is judged by the whole program:
//! it is recorded in `TypedModule::thread_reads` and accepted by `program_check` unless something
//! in the program can mutate it (the writer may be in any module).
//!
//! The walk is per module. Other modules' functions are followed through `agg_reach` (which
//! aggregates each top-level function reaches) and `shared_state_exports` (which reach a `var`).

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
    /// The import path when the binding is another module's export that touches that module's
    /// shared state (`TypedModule::shared_state_exports`).
    imported_from: Option<String>,
    /// For a function-typed `val` built by a call: the mutable variable its closure captures.
    closure_var: Option<String>,
    /// Set for a module-level aggregate (or an import) whose danger depends on the rest of the
    /// program: the whole-program pass (`program_check`) rejects the read only when something can
    /// mutate it. Everything else here is rejected at once.
    deferred: Option<ThreadRoot>,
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
pub(crate) fn immutable_shareable(ty: &Type) -> bool {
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

/// A value whose sharing across threads the whole-program pass can judge: plain data (arrays,
/// records, maps, tuples, dynamic values). Iterators and streams are stateful, so they stay
/// rejected outright.
fn deferrable(ty: &Type) -> bool {
    match ty {
        Type::Stream(_) | Type::Iterator(_) => false,
        Type::Array(e) => deferrable(e),
        Type::FixedArray(ts) => ts.iter().all(deferrable),
        Type::Object { fields, .. } => fields.values().all(deferrable),
        Type::Map { value, .. } => deferrable(value),
        Type::Union(ms) => ms.iter().all(deferrable),
        _ => true,
    }
}

pub(crate) fn strip_coerce(e: &TypedExpr) -> &TypedExpr {
    match e {
        TypedExpr::Coerce { expr, .. } => strip_coerce(expr),
        TypedExpr::Block { .. } if adapted_function(e).is_some() => adapted_function(e).map_or(e, strip_coerce),
        other => other,
    }
}

/// The function a converting adapter calls (`Checker::adapt_function`). The adapter runs on whatever
/// thread it is handed to and calls that function there, so every question about what a thread
/// reaches is asked of the function itself. The spans tell an adapter from a block the program wrote.
fn adapted_function(e: &TypedExpr) -> Option<&TypedExpr> {
    let TypedExpr::Block { stmts, expr, span, .. } = e else { return None };
    let ([TypedStmt::Val { name: Some(name), value, span: bound_at, .. }], TypedExpr::Function { span: at, .. }) =
        (stmts.as_slice(), &**expr)
    else {
        return None;
    };
    (name == "__adapted" && bound_at == span && at == span && value.span() == *span).then_some(value)
}

pub fn for_each_child<'a>(expr: &'a TypedExpr, f: &mut dyn FnMut(&'a TypedExpr)) {
    match expr {
        TypedExpr::BinaryOp { left, right, .. } => {
            f(left);
            f(right);
        }
        TypedExpr::UnaryOp { operand, .. } => f(operand),
        TypedExpr::Coerce { expr, .. } | TypedExpr::Retag { expr, .. } => f(expr),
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
        TypedExpr::Is { expr, .. } => f(expr),
        TypedExpr::Return { value, .. } => f(value),
        TypedExpr::IntLit(..)
        | TypedExpr::FloatLit(..)
        | TypedExpr::StringLit(..)
        | TypedExpr::BoolLit(..)
        | TypedExpr::NullLit(_)
        | TypedExpr::Fault { .. }
        | TypedExpr::LocalGet { .. } => {}
    }
}

/// The first mutable variable captured by a closure that the function value `e` evaluates to: `e`
/// itself, or what a call to one of this module's functions returns. A `val` of function type built
/// by `make()` shares the `var` cell its returned closure captured with every thread that calls it;
/// closures `make` merely uses internally are not part of the value.
fn closure_mutable_capture(
    e: &TypedExpr,
    fns: &HashMap<usize, (String, &TypedExpr)>,
    seen: &mut HashSet<usize>,
) -> Option<String> {
    let mut returned = Vec::new();
    returned_functions(e, &mut returned);
    for f in returned {
        match f {
            TypedExpr::Function { captures, .. } => {
                if let Some(c) = captures.iter().find(|c| c.is_mutable) {
                    return Some(c.name.clone());
                }
            }
            TypedExpr::Call { func, .. } => {
                if let TypedExpr::LocalGet { slot, .. } = strip_coerce(func) {
                    if let Some((_, TypedExpr::Function { body, .. })) = fns.get(slot) {
                        if seen.insert(*slot) {
                            if let Some(n) = closure_mutable_capture(body, fns, seen) {
                                return Some(n);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// The result values of a function body that can yield a function value (a literal, a call or a
/// named function): its tail leaves and every `return`.
fn returned_functions<'e>(e: &'e TypedExpr, out: &mut Vec<&'e TypedExpr>) {
    for_each_result_value(e, &mut |v| match strip_coerce(v) {
        f @ (TypedExpr::Function { .. } | TypedExpr::Call { .. } | TypedExpr::LocalGet { .. }) => out.push(f),
        _ => {}
    });
}

/// The leaves a body's value comes from when it falls off its end: through block tails and
/// `if`/`match` branches.
fn tail_leaves<'a>(e: &'a TypedExpr, f: &mut dyn FnMut(&'a TypedExpr)) {
    match e {
        _ if adapted_function(e).is_some() => tail_leaves(strip_coerce(e), f),
        TypedExpr::Block { expr, .. } => tail_leaves(expr, f),
        TypedExpr::If { then_br, else_br, .. } => {
            tail_leaves(then_br, f);
            tail_leaves(else_br, f);
        }
        TypedExpr::Match { arms, .. } => {
            for a in arms {
                tail_leaves(&a.body, f);
            }
        }
        other => f(other),
    }
}

/// The value of every `return` that leaves the function whose body is `e`, anywhere in it; nested
/// functions are not entered.
pub fn for_each_return<'a>(e: &'a TypedExpr, f: &mut dyn FnMut(&'a TypedExpr)) {
    match e {
        TypedExpr::Function { .. } => {}
        TypedExpr::Return { value, .. } => {
            f(value);
            for_each_return(value, f);
        }
        other => for_each_child(other, &mut |c| for_each_return(c, f)),
    }
}

/// Every value the function whose body is `e` can yield: its tail leaves and the value of each of
/// its `return`s. Passes that look at "the result" of a function must go through this, so an early
/// `return` is treated exactly like a tail value.
pub fn for_each_result_value<'a>(e: &'a TypedExpr, f: &mut dyn FnMut(&'a TypedExpr)) {
    tail_leaves(e, f);
    for_each_return(e, f);
}

/// One step into an aggregate: a record field, a list element, or whichever member a key that is
/// not a literal picks.
#[derive(Clone)]
enum Seg {
    Field(String),
    Element(usize),
    Any,
}

impl std::fmt::Display for Seg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Seg::Field(k) => f.write_str(k),
            Seg::Element(i) => write!(f, "{i}"),
            Seg::Any => f.write_str("*"),
        }
    }
}

/// A `val` that is not a function literal: the part of `init` at `path` is its value.
struct Bound<'a> {
    name: String,
    init: &'a TypedExpr,
    path: Vec<Seg>,
    /// An array destructure's `...rest`: its indices are not `init`'s.
    shifted: bool,
}

impl Bound<'_> {
    /// The path into `init` that `path` into this binding reads.
    fn full_path(&self, path: &[Seg]) -> Vec<Seg> {
        let mut full = self.path.clone();
        full.extend_from_slice(path);
        if self.shifted {
            if let Some(first) = full.first_mut() {
                *first = Seg::Any;
            }
        }
        full
    }
}

fn literal_seg(key: &TypedExpr) -> Seg {
    match strip_coerce(key) {
        TypedExpr::StringLit(k, ..) => Seg::Field(k.clone()),
        TypedExpr::IntLit(i, ..) => usize::try_from(*i).map_or(Seg::Any, Seg::Element),
        _ => Seg::Any,
    }
}

/// `e` as a chain of accesses on a binding: `r["a"][i]` is `(r, [a, *])`.
fn access_path(e: &TypedExpr) -> Option<(usize, Vec<Seg>)> {
    match strip_coerce(e) {
        TypedExpr::LocalGet { slot, .. } => Some((*slot, Vec::new())),
        TypedExpr::Index { object, key, .. } => {
            let (slot, mut path) = access_path(object)?;
            path.push(literal_seg(key));
            Some((slot, path))
        }
        TypedExpr::FieldGet { object, field, .. } => {
            let (slot, mut path) = access_path(object)?;
            path.push(Seg::Field(field.clone()));
            Some((slot, path))
        }
        _ => None,
    }
}

/// The binding read at the bottom of an access chain.
fn access_root(e: &TypedExpr) -> &TypedExpr {
    match strip_coerce(e) {
        TypedExpr::Index { object, .. } | TypedExpr::FieldGet { object, .. } => access_root(object),
        other => other,
    }
}

/// Visit the key expressions of an access chain.
fn for_each_key<'a>(e: &'a TypedExpr, f: &mut dyn FnMut(&'a TypedExpr)) {
    match strip_coerce(e) {
        TypedExpr::Index { object, key, .. } => {
            f(key);
            for_each_key(object, f);
        }
        TypedExpr::FieldGet { object, .. } => for_each_key(object, f),
        _ => {}
    }
}

fn may_hold_function(ty: &Type) -> bool {
    match ty {
        Type::Array(e) => may_hold_function(e),
        Type::FixedArray(ts) | Type::Union(ts) => ts.iter().any(may_hold_function),
        Type::Object { fields, .. } => fields.values().any(may_hold_function),
        Type::Map { value, .. } => may_hold_function(value),
        Type::Function { .. } | Type::Named(_) | Type::TypeVar(_) => true,
        _ => false,
    }
}

/// The expressions that can be the value at `path` inside `e`, followed through aliases, record and
/// list literals, branches, `frozen(...)` and calls of this module's functions. With `members`, a
/// record or list at the end of the path stands for everything in it. Nothing where the value cannot
/// be told apart statically (a parameter).
fn sources<'a>(
    e: &'a TypedExpr,
    path: &[Seg],
    members: bool,
    values: &Values<'a>,
    seen: &mut HashSet<usize>,
    out: &mut Vec<&'a TypedExpr>,
) {
    let e = strip_coerce(e);
    let prepend = |seg: Seg| std::iter::once(seg).chain(path.iter().cloned()).collect::<Vec<_>>();
    match e {
        TypedExpr::Function { .. } => {
            if path.is_empty() {
                out.push(e);
            }
        }
        TypedExpr::LocalGet { slot, ty, .. } => match values.bound.get(slot) {
            Some(b) => {
                if seen.insert(*slot) {
                    sources(b.init, &b.full_path(path), members, values, seen, out);
                    seen.remove(slot);
                }
            }
            None => {
                if path.is_empty() && may_hold_function(ty) {
                    out.push(e);
                }
            }
        },
        TypedExpr::MakeArray { elements, spreads, .. } => {
            let (seg, rest) = match path.split_first() {
                Some((seg, rest)) => (seg, rest),
                None if members => (&Seg::Any, path),
                None => return,
            };
            match seg {
                Seg::Element(i) if spreads.is_empty() => {
                    if let Some(el) = elements.get(*i) {
                        sources(el, rest, members, values, seen, out);
                    }
                }
                Seg::Element(_) | Seg::Any => {
                    for el in elements {
                        sources(el, rest, members, values, seen, out);
                    }
                    let inner = std::iter::once(Seg::Any).chain(rest.iter().cloned()).collect::<Vec<_>>();
                    for (_, spread) in spreads {
                        sources(spread, &inner, members, values, seen, out);
                    }
                }
                Seg::Field(_) => {}
            }
        }
        TypedExpr::MakeObject { fields, spreads, computed_fields, .. } => {
            let (seg, rest) = match path.split_first() {
                Some((seg, rest)) => (seg, rest),
                None if members => (&Seg::Any, path),
                None => return,
            };
            let picked = |name: &str| match seg {
                Seg::Field(k) => k == name,
                Seg::Any => true,
                Seg::Element(_) => false,
            };
            for (_, v) in fields.iter().filter(|(name, _)| picked(name)) {
                sources(v, rest, members, values, seen, out);
            }
            for (_, v) in computed_fields {
                sources(v, rest, members, values, seen, out);
            }
            let inner = std::iter::once(seg.clone()).chain(rest.iter().cloned()).collect::<Vec<_>>();
            for spread in spreads {
                sources(spread, &inner, members, values, seen, out);
            }
        }
        TypedExpr::Index { object, key, .. } => {
            sources(object, &prepend(literal_seg(key)), members, values, seen, out);
        }
        TypedExpr::FieldGet { object, field, .. } => {
            sources(object, &prepend(Seg::Field(field.clone())), members, values, seen, out);
        }
        TypedExpr::Block { .. } | TypedExpr::If { .. } | TypedExpr::Match { .. } => {
            tail_leaves(e, &mut |v| sources(v, path, members, values, seen, out));
        }
        TypedExpr::Call { func, args, .. } => {
            if let TypedExpr::LocalGet { slot, .. } = strip_coerce(func) {
                if values.frozen.contains(slot) {
                    if let Some(a) = args.first() {
                        sources(a, path, members, values, seen, out);
                    }
                } else if let Some((_, TypedExpr::Function { body, .. })) = values.fns.get(slot) {
                    if seen.insert(*slot) {
                        for_each_result_value(body, &mut |v| sources(v, path, members, values, seen, out));
                        seen.remove(slot);
                    }
                }
            }
        }
        _ => {}
    }
}

/// What the module binds, for following a function value to its code.
struct Values<'a> {
    fns: HashMap<usize, (String, &'a TypedExpr)>,
    bound: HashMap<usize, Bound<'a>>,
    frozen: HashSet<usize>,
    /// Import slot -> (path, name).
    imports: HashMap<usize, (String, String)>,
}

fn stmt_values<'a>(s: &'a TypedStmt, f: &mut dyn FnMut(&'a TypedExpr)) {
    match s {
        TypedStmt::Val { value, .. }
        | TypedStmt::Var { value, .. }
        | TypedStmt::Destructure { value, .. }
        | TypedStmt::ArrayDestructure { value, .. } => f(value),
        TypedStmt::Expr(e) => f(e),
        TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => {}
    }
}

fn function_literals<'a>(e: &'a TypedExpr, out: &mut Vec<&'a TypedExpr>) {
    if matches!(e, TypedExpr::Function { .. }) {
        out.push(e);
    }
    for_each_child(e, &mut |c| function_literals(c, out));
}

/// The `val`s of `s` and of every block inside it that are not function literals.
fn bound_values<'a>(s: &'a TypedStmt, out: &mut HashMap<usize, Bound<'a>>) {
    let mut bind = |slot: usize, name: &str, init: &'a TypedExpr, path: Vec<Seg>, shifted: bool| {
        out.insert(slot, Bound { name: name.to_string(), init, path, shifted });
    };
    match s {
        TypedStmt::Val { slot, name, value, .. } => {
            if !matches!(strip_coerce(value), TypedExpr::Function { .. }) {
                bind(*slot, name.as_deref().unwrap_or("_"), value, Vec::new(), false);
            }
        }
        TypedStmt::Destructure { fields, rest, value, .. } => {
            for (name, slot, _) in fields {
                bind(*slot, name, value, vec![Seg::Field(name.clone())], false);
            }
            if let Some(slot) = rest {
                bind(*slot, "...rest", value, Vec::new(), false);
            }
        }
        TypedStmt::ArrayDestructure { elements, rest, value, .. } => {
            for (idx, slot, _) in elements {
                bind(*slot, &format!("element {idx} of a destructured array"), value, vec![Seg::Element(*idx)], false);
            }
            if let Some((slot, _)) = rest {
                bind(*slot, "...rest", value, Vec::new(), true);
            }
        }
        _ => {}
    }
    stmt_values(s, &mut |v| nested_bound_values(v, out));
}

fn nested_bound_values<'a>(e: &'a TypedExpr, out: &mut HashMap<usize, Bound<'a>>) {
    if let TypedExpr::Block { stmts, expr, .. } = e {
        for s in stmts {
            bound_values(s, out);
        }
        nested_bound_values(expr, out);
    } else {
        for_each_child(e, &mut |c| nested_bound_values(c, out));
    }
}

/// Every function value inside `e`, with the literal path that reads it. A part whose members have
/// no literal paths (an alias, a spread, a computed key) is listed under its own path.
fn function_members<'a>(
    e: &'a TypedExpr,
    path: &mut Vec<Seg>,
    values: &Values<'a>,
    out: &mut Vec<(Vec<Seg>, &'a TypedExpr)>,
) {
    let members: Vec<(Seg, &TypedExpr)> = match strip_coerce(e) {
        TypedExpr::MakeObject { fields, spreads, computed_fields, .. } if spreads.is_empty() && computed_fields.is_empty() => {
            fields.iter().map(|(k, v)| (Seg::Field(k.clone()), v)).collect()
        }
        TypedExpr::MakeArray { elements, spreads, .. } if spreads.is_empty() => {
            elements.iter().enumerate().map(|(i, v)| (Seg::Element(i), v)).collect()
        }
        _ => {
            let mut found = Vec::new();
            sources(e, &[], true, values, &mut HashSet::new(), &mut found);
            out.extend(found.into_iter().map(|f| (path.clone(), f)));
            return;
        }
    };
    for (seg, member) in members {
        path.push(seg);
        function_members(member, path, values, out);
        path.pop();
    }
}

/// Whether `member` (`r.a.0`), a part of an import that reaches shared state, can be read by the
/// access `path` on the import `name`: they agree as far as both go.
fn member_matches(member: &str, name: &str, path: &[Seg]) -> bool {
    let mut parts = member.split('.');
    parts.next() == Some(name)
        && parts.zip(path).all(|(part, seg)| match seg {
            Seg::Any => true,
            seg => seg.to_string() == part,
        })
}

struct Walk<'a> {
    hazards: &'a HashMap<usize, Hazard>,
    values: &'a Values<'a>,
    /// Every import that reaches shared state, including members (`r.f`) of exported aggregates.
    import_shared_state: &'a HashSet<(String, String)>,
    visited: HashSet<usize>,
    /// Deferred hazards met on the way (slot, chain of functions), in discovery order. They do not
    /// stop the walk: the whole-program pass judges each.
    deferred: Vec<(usize, Vec<String>)>,
}

impl<'a> Walk<'a> {
    /// The hazard behind the function values the access `e` can read: a `val`, an import, or a
    /// part of one. A record or list read without a literal path to one member stands for all of
    /// them.
    fn follow(&mut self, e: &TypedExpr, via: &mut Vec<String>) -> Option<(usize, Vec<String>)> {
        let (slot, path) = access_path(e)?;
        if !may_hold_function(&e.ty_ref()) {
            return None;
        }
        if let Some((module, name)) = self.values.imports.get(&slot) {
            let shared = self.import_shared_state.iter().any(|(m, member)| m == module && member_matches(member, name, &path));
            return shared.then(|| (slot, via.clone()));
        }
        let bound = self.values.bound.get(&slot)?;
        if !self.visited.insert(slot) {
            return None;
        }
        let mut found = Vec::new();
        sources(bound.init, &bound.full_path(&path), true, self.values, &mut HashSet::from([slot]), &mut found);
        via.push(bound.name.clone());
        let hit = found.into_iter().find_map(|s| self.find(s, via));
        via.pop();
        // The same binding read at another path is another value.
        self.visited.remove(&slot);
        hit
    }

    /// The hazard naming `slot` is: the binding itself, or what the module function it names reaches.
    fn name_slot(&mut self, slot: usize, e: &TypedExpr, via: &mut Vec<String>) -> Option<(usize, Vec<String>)> {
        // A `val` read narrowed to a shareable type (`if re is Error then .. else isMatch(re, ..)`
        // over a `Regex | Error` global) touches no shared refcount.
        let narrowed_shareable = matches!(e, TypedExpr::LocalGet { ty, .. } if immutable_shareable(ty))
            && self
                .hazards
                .get(&slot)
                .is_some_and(|h| !h.is_var && h.closure_var.is_none() && h.imported_from.is_none() && !matches!(h.ty, Type::Function { .. }));
        if let Some(h) = self.hazards.get(&slot) {
            if !narrowed_shareable {
                if h.deferred.is_some() {
                    if !self.deferred.iter().any(|(s, v)| *s == slot && v == via) {
                        self.deferred.push((slot, via.clone()));
                    }
                } else {
                    return Some((slot, via.clone()));
                }
            }
        }
        if let Some((name, f)) = self.values.fns.get(&slot) {
            if self.visited.insert(slot) {
                via.push(name.clone());
                let hit = self.find(f, via);
                via.pop();
                return hit;
            }
        }
        None
    }

    /// The first immediate hazard `e` names (directly, or through this module's functions), with
    /// the chain of functions it went through. Deferred hazards are collected in `self.deferred`.
    fn find(&mut self, e: &TypedExpr, via: &mut Vec<String>) -> Option<(usize, Vec<String>)> {
        if let TypedExpr::LocalSet { slot, .. } = e {
            if let Some(hit) = self.name_slot(*slot, e, via) {
                return Some(hit);
            }
        }
        // An access chain on a module binding is judged as one read of the part it picks.
        if let Some((slot, _)) = access_path(e) {
            if !matches!(e, TypedExpr::Coerce { .. }) {
                let root = access_root(e);
                // The part picked first: naming the root would record it as merely deferred.
                if let Some(hit) = self.follow(e, via) {
                    return Some(hit);
                }
                if let Some(hit) = self.name_slot(slot, root, via) {
                    return Some(hit);
                }
                let mut hit = None;
                for_each_key(e, &mut |k| {
                    if hit.is_none() {
                        hit = self.find(k, via);
                    }
                });
                return hit;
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
    /// ADR-042 (see the module docs): reject a thread-spawned function that reaches a shared mutable
    /// module-level binding.
    pub(super) fn check_thread_global_access(&mut self, stmts: &[TypedStmt]) -> HashSet<u32> {
        // slot -> (thunk argument indices, whether ADR-042's call-site check already reports a
        // module-level `var` named directly in the thunk: `async` only).
        let mut spawn_slots: HashMap<usize, (&'static [usize], bool, bool)> = HashMap::new();
        let mut frozen_slots: HashSet<usize> = HashSet::new();
        for (slot, name) in &self.intrinsic_slots {
            if let Some(a) = intrinsic_thunk_args(name) {
                spawn_slots.insert(*slot, (a, name == "lin_async", false));
            }
            if name == "lin_freeze" {
                frozen_slots.insert(*slot);
            }
        }
        for s in stmts {
            if let TypedStmt::Import { path, bindings, .. } = s {
                for b in bindings {
                    if let Some(a) = spawn_thunk_args(path, &b.name) {
                        spawn_slots
                            .insert(b.slot, (a, path == "std/async" && b.name == "async", false));
                    }
                    if path == "std/stream" && b.name == "promise" {
                        spawn_slots.insert(b.slot, (&[0], false, true));
                    }
                    if path == "std/async" && b.name == "frozen" {
                        frozen_slots.insert(b.slot);
                    }
                }
            }
        }
        let is_frozen = |v: &TypedExpr| {
            matches!(strip_coerce(v), TypedExpr::Call { func, .. }
                if matches!(func.as_ref(), TypedExpr::LocalGet { slot, .. } if frozen_slots.contains(slot)))
        };
        let mut hazards: HashMap<usize, Hazard> = HashMap::new();
        let mut fns: HashMap<usize, (String, &TypedExpr)> = HashMap::new();
        // Module `val`s initialised by an array or record literal: the function values stored in
        // them are the code that runs when `parallel(tasks)` / `async(cfg["job"])` spawns them.
        let mut literals: HashMap<usize, &TypedExpr> = HashMap::new();
        for s in stmts {
            if let TypedStmt::Val { slot, value, .. } = s {
                match strip_coerce(value) {
                    f @ TypedExpr::Function { .. } => {
                        fns.insert(*slot, (String::new(), f));
                    }
                    l @ (TypedExpr::MakeArray { .. } | TypedExpr::MakeObject { .. }) => {
                        literals.insert(*slot, l);
                    }
                    _ => {}
                }
            }
        }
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
                    let captured = if matches!(ty, Type::Function { .. }) {
                        closure_mutable_capture(strip_coerce(value), &fns, &mut HashSet::new())
                    } else {
                        None
                    };
                    match strip_coerce(value) {
                        f @ TypedExpr::Function { .. } => {
                            fns.insert(*slot, (name, f));
                        }
                        _ if captured.is_some() => {
                            hazards.insert(
                                *slot,
                                Hazard {
                                    name,
                                    ty: ty.clone(),
                                    is_var: false,
                                    closure_var: captured,
                                    imported_from: None,
                                    deferred: None,
                                },
                            );
                        }
                        // A function value built by a call may close over aggregates; the
                        // whole-program pass decides whether any of them is mutated.
                        _ if matches!(ty, Type::Function { .. }) && !is_frozen(value) => {
                            hazards.insert(
                                *slot,
                                Hazard {
                                    name: name.clone(),
                                    ty: ty.clone(),
                                    is_var: false,
                                    imported_from: None,
                                    closure_var: None,
                                    deferred: Some(ThreadRoot::Own { slot: *slot, name }),
                                },
                            );
                        }
                        _ if is_frozen(value) || immutable_shareable(ty) => {}
                        _ => {
                            let deferred = deferrable(ty).then(|| ThreadRoot::Own {
                                slot: *slot,
                                name: name.clone(),
                            });
                            hazards.insert(
                                *slot,
                                Hazard {
                                    name,
                                    ty: ty.clone(),
                                    is_var: false,
                                    imported_from: None,
                                    closure_var: None,
                                    deferred,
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
                            imported_from: None,
                            closure_var: None,
 deferred: None,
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
                                        imported_from: None,
                                        closure_var: None,
                                        deferred: deferrable(ty).then(|| ThreadRoot::Own {
                                            slot: *slot,
                                            name: name.clone(),
                                        }),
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
                                    imported_from: None,
                                    closure_var: None,
                                    deferred: deferrable(obj_ty).then(|| ThreadRoot::Own {
                                        slot: *r,
                                        name: "...rest".to_string(),
                                    }),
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
                        for (idx, slot, ty) in elements {
                            if !immutable_shareable(ty) {
                                hazards.insert(
                                    *slot,
                                    Hazard {
                                        name: format!("element {idx} of a destructured array"),
                                        ty: ty.clone(),
                                        is_var: false,
                                        imported_from: None,
                                        closure_var: None,
                                        deferred: deferrable(ty).then(|| ThreadRoot::Own {
                                            slot: *slot,
                                            name: format!("element {idx} of a destructured array"),
                                        }),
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
                                    imported_from: None,
                                    closure_var: None,
                                    deferred: deferrable(elem_ty).then(|| ThreadRoot::Own {
                                        slot: *r,
                                        name: "...rest".to_string(),
                                    }),
                                },
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        for s in stmts {
            if let TypedStmt::Import { path, bindings, .. } = s {
                for b in bindings {
                    let is_fn = matches!(b.ty, Type::Function { .. });
                    if is_fn
                        && self
                            .import_shared_state
                            .contains(&(path.clone(), b.name.clone()))
                    {
                        hazards.insert(
                            b.slot,
                            Hazard {
                                name: b.name.clone(),
                                ty: b.ty.clone(),
                                is_var: false,
                                imported_from: Some(path.clone()),
                                closure_var: None,
                                deferred: None,
                            },
                        );
                    } else if (is_fn || (!immutable_shareable(&b.ty) && deferrable(&b.ty)))
                        && !matches!(b.ty, Type::Never)
                    {
                        // An imported function may reach its module's aggregates, an imported
                        // aggregate is one: either is judged by the whole-program pass.
                        hazards.insert(
                            b.slot,
                            Hazard {
                                name: b.name.clone(),
                                ty: b.ty.clone(),
                                is_var: false,
                                imported_from: Some(path.clone()),
                                closure_var: None,
                                deferred: Some(ThreadRoot::Imported {
                                    path: path.clone(),
                                    name: b.name.clone(),
                                }),
                            },
                        );
                    }
                }
            }
        }
        // `val` initialisers of stream type, so a pipeline built in steps is followed to its stages.
        fn stream_vals<'e>(e: &'e TypedExpr, out: &mut HashMap<usize, &'e TypedExpr>) {
            if let TypedExpr::Block { stmts, .. } = e {
                for s in stmts {
                    if let TypedStmt::Val {
                        slot,
                        value,
                        ty: Type::Stream(_),
                        ..
                    } = s
                    {
                        out.insert(*slot, value);
                    }
                }
            }
            for_each_child(e, &mut |c| stream_vals(c, out));
        }
        let mut stream_vals_map: HashMap<usize, &TypedExpr> = HashMap::new();
        for s in stmts {
            match s {
                TypedStmt::Val {
                    slot,
                    value,
                    ty: Type::Stream(_),
                    ..
                } => {
                    stream_vals_map.insert(*slot, value);
                }
                _ => {}
            }
            match s {
                TypedStmt::Val { value, .. }
                | TypedStmt::Var { value, .. }
                | TypedStmt::Destructure { value, .. }
                | TypedStmt::ArrayDestructure { value, .. } => {
                    stream_vals(value, &mut stream_vals_map)
                }
                TypedStmt::Expr(e) => stream_vals(e, &mut stream_vals_map),
                _ => {}
            }
        }
        let stream_vals = stream_vals_map;
        // Function literals bound by a `val` anywhere inside the module's functions, so a thunk
        // bound to a local `val` and then handed to a spawn is followed to its body.
        fn local_fns<'e>(e: &'e TypedExpr, out: &mut HashMap<usize, (String, &'e TypedExpr)>) {
            if let TypedExpr::Block { stmts, .. } = e {
                for s in stmts {
                    if let TypedStmt::Val {
                        slot, name, value, ..
                    } = s
                    {
                        if let f @ TypedExpr::Function { .. } = strip_coerce(value) {
                            out.insert(*slot, (name.clone().unwrap_or_else(|| "_".to_string()), f));
                        }
                    }
                }
            }
            for_each_child(e, &mut |c| local_fns(c, out));
        }
        for s in stmts {
            match s {
                TypedStmt::Val { value, .. }
                | TypedStmt::Var { value, .. }
                | TypedStmt::Destructure { value, .. }
                | TypedStmt::ArrayDestructure { value, .. } => local_fns(value, &mut fns),
                TypedStmt::Expr(e) => local_fns(e, &mut fns),
                _ => {}
            }
        }
        let mut bound: HashMap<usize, Bound> = HashMap::new();
        for s in stmts {
            bound_values(s, &mut bound);
        }
        let mut imports: HashMap<usize, (String, String)> = HashMap::new();
        for s in stmts {
            if let TypedStmt::Import { path, bindings, .. } = s {
                for b in bindings {
                    imports.insert(b.slot, (path.clone(), b.name.clone()));
                }
            }
        }
        let import_shared_state = self.import_shared_state.clone();
        let values = Values { fns, bound, frozen: frozen_slots, imports };
        // Only a module-level `var` (and what reaches one, through other modules too) is exported as
        // shared state: another module reading this module's aggregate `val` from threads is allowed.
        let var_hazards: HashMap<usize, Hazard> = hazards
            .iter()
            .filter(|(_, h)| {
                h.is_var || (h.imported_from.is_some() && h.deferred.is_none()) || h.closure_var.is_some()
            })
            .map(|(k, h)| {
                (
                    *k,
                    Hazard {
                        name: h.name.clone(),
                        ty: h.ty.clone(),
                        is_var: h.is_var,
                        imported_from: h.imported_from.clone(),
                        closure_var: h.closure_var.clone(),
                        deferred: None,
                    },
                )
            })
            .collect();
        let deferred_hazards: HashMap<usize, Hazard> = hazards
            .iter()
            .filter(|(_, h)| h.deferred.is_some())
            .map(|(k, h)| {
                (
                    *k,
                    Hazard {
                        name: h.name.clone(),
                        ty: h.ty.clone(),
                        is_var: false,
                        imported_from: h.imported_from.clone(),
                        closure_var: None,
                        deferred: h.deferred.clone(),
                    },
                )
            })
            .collect();
        // What other modules may not touch from a thread: this module's hazardous bindings, and the
        // functions that reach one.
        for s in stmts {
            let (slot, name) = match s {
                TypedStmt::Val {
                    slot,
                    name: Some(n),
                    ..
                }
                | TypedStmt::Var {
                    slot,
                    name: Some(n),
                    ..
                } => (*slot, n),
                _ => continue,
            };
            let reaches = |e: &TypedExpr| {
                Walk {
                    hazards: &var_hazards,
                    values: &values,
                    import_shared_state: &import_shared_state,
                    visited: HashSet::new(),
                    deferred: Vec::new(),
                }
                .find(e, &mut Vec::new())
                .is_some()
            };
            let hit = if hazards.get(&slot).is_some_and(|h| h.is_var || h.closure_var.is_some()) {
                true
            } else if let Some((_, f)) = values.fns.get(&slot) {
                reaches(f)
            } else if let Some(b) = values.bound.get(&slot) {
                // The export itself when it is a function value, else the functions it holds.
                let mut members = Vec::new();
                if b.path.is_empty() {
                    function_members(b.init, &mut Vec::new(), &values, &mut members);
                } else {
                    let mut found = Vec::new();
                    sources(b.init, &b.full_path(&[]), true, &values, &mut HashSet::new(), &mut found);
                    members.extend(found.into_iter().map(|f| (Vec::new(), f)));
                }
                let mut hit = false;
                for (path, f) in members {
                    if reaches(f) {
                        if path.is_empty() {
                            hit = true;
                        } else {
                            let member = std::iter::once(name.clone()).chain(path.iter().map(Seg::to_string)).collect::<Vec<_>>().join(".");
                            self.shared_state_exports.insert(member);
                        }
                    }
                }
                hit
            } else {
                false
            };
            if let Some((_, f)) = values.fns.get(&slot) {
                let mut walk = Walk {
                    hazards: &deferred_hazards,
                    values: &values,
                    import_shared_state: &import_shared_state,
                    visited: HashSet::new(),
                    deferred: Vec::new(),
                };
                walk.find(f, &mut Vec::new());
                let mut roots: Vec<ThreadRoot> = Vec::new();
                for (hs, _) in &walk.deferred {
                    if let Some(r) = &hazards[hs].deferred {
                        if !roots.contains(r) {
                            roots.push(r.clone());
                        }
                    }
                }
                if !roots.is_empty() {
                    self.agg_reach.insert(name.clone(), roots);
                }
            }
            if hit {
                self.shared_state_exports.insert(name.clone());
            }
        }
        // A function that reaches a `var` but is only reached through a value the checks below cannot
        // follow (a parameter, a computed index) is marked: the runtime will not hand it to a thread.
        let mut thread_bound: HashSet<u32> = HashSet::new();
        if !var_hazards.is_empty() || !import_shared_state.is_empty() {
            let mut literals_in_module = Vec::new();
            for s in stmts {
                stmt_values(s, &mut |v| function_literals(v, &mut literals_in_module));
            }
            for f in literals_in_module {
                let TypedExpr::Function { body, lambda_id, .. } = f else { continue };
                let mut walk = Walk {
                    hazards: &var_hazards,
                    values: &values,
                    import_shared_state: &import_shared_state,
                    visited: HashSet::new(),
                    deferred: Vec::new(),
                };
                if walk.find(body, &mut Vec::new()).is_some() {
                    thread_bound.insert(*lambda_id);
                }
            }
        }
        self.thread_bound_imports = values
            .imports
            .iter()
            .filter(|(_, export)| import_shared_state.contains(export))
            .map(|(slot, _)| *slot)
            .collect();
        if spawn_slots.is_empty() || hazards.is_empty() {
            return thread_bound;
        }
        // Every spawn call in the module, with the thunk arguments that run on the other thread.
        type Sites<'e> = Vec<(Span, &'e TypedExpr, bool, bool)>;
        let mut sites: Sites<'_> = Vec::new();
        fn collect<'e>(
            e: &'e TypedExpr,
            spawn: &HashMap<usize, (&'static [usize], bool, bool)>,
            out: &mut Sites<'e>,
        ) {
            if let TypedExpr::Call { func, args, .. } = e {
                if let TypedExpr::LocalGet { slot, .. } = func.as_ref() {
                    if let Some((idx, adr022, pipeline)) = spawn.get(slot) {
                        for &i in *idx {
                            if let Some(a) = args.get(i) {
                                out.push((a.span(), a, *adr022, *pipeline));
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
        let mut reported_deferred: HashSet<(u32, u32, usize)> = HashSet::new();
        for (span, arg, adr022, pipeline) in sites {
            // The code that runs on the other thread: a function literal's body, a module function
            // named as the thunk, or each of those in an array literal (`parallel([...])`). Any other
            // argument expression runs on the CALLING thread to produce the function value.
            fn push_thunk<'e>(
                t: &'e TypedExpr,
                thunks: &mut Vec<&'e TypedExpr>,
                fns: &HashMap<usize, (String, &'e TypedExpr)>,
                literals: &HashMap<usize, &'e TypedExpr>,
                depth: usize,
            ) {
                let t = strip_coerce(t);
                match t {
                    TypedExpr::Function { .. } => thunks.push(t),
                    TypedExpr::LocalGet { slot, .. } => match literals.get(slot) {
                        Some(TypedExpr::MakeArray { elements, .. }) if depth < 2 => {
                            for el in elements {
                                push_thunk(el, thunks, fns, literals, depth + 1);
                            }
                        }
                        _ => thunks.push(t),
                    },
                    // `async(cfg["job"])` / `async(cfg.job)`: the function stored in a module record.
                    TypedExpr::Index { object, key, .. } => {
                        if let (TypedExpr::LocalGet { slot, .. }, TypedExpr::StringLit(name, ..)) =
                            (strip_coerce(object), strip_coerce(key))
                        {
                            push_field_thunk(*slot, name, thunks, fns, literals, depth);
                        }
                    }
                    TypedExpr::FieldGet { object, field, .. } => {
                        if let TypedExpr::LocalGet { slot, .. } = strip_coerce(object) {
                            push_field_thunk(*slot, field, thunks, fns, literals, depth);
                        }
                    }
                    // `async(mkThunk())`: the function the factory returns runs on the other thread.
                    TypedExpr::Call { func, .. } => {
                        if let TypedExpr::LocalGet { slot, .. } = strip_coerce(func) {
                            if let Some((_, f)) = fns.get(slot) {
                                if let TypedExpr::Function { body, .. } = f {
                                    let mut ret = Vec::new();
                                    returned_functions(body, &mut ret);
                                    thunks.extend(ret.into_iter().filter(|r| {
                                        matches!(
                                            r,
                                            TypedExpr::Function { .. } | TypedExpr::LocalGet { .. }
                                        )
                                    }));
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            fn push_field_thunk<'e>(
                slot: usize,
                field: &str,
                thunks: &mut Vec<&'e TypedExpr>,
                fns: &HashMap<usize, (String, &'e TypedExpr)>,
                literals: &HashMap<usize, &'e TypedExpr>,
                depth: usize,
            ) {
                if let Some(TypedExpr::MakeObject { fields, .. }) = literals.get(&slot) {
                    for (k, v) in fields {
                        if k == field && depth < 2 {
                            push_thunk(v, thunks, fns, literals, depth + 1);
                        }
                    }
                }
            }
            let mut thunks: Vec<&TypedExpr> = Vec::new();
            if pipeline {
                // `promise` drives the whole stream pipeline on a worker: every stage function
                // runs there, including those of a pipeline bound to a `val` first.
                fn stage_fns<'e>(
                    e: &'e TypedExpr,
                    vals: &HashMap<usize, &'e TypedExpr>,
                    seen: &mut HashSet<usize>,
                    out: &mut Vec<&'e TypedExpr>,
                ) {
                    match strip_coerce(e) {
                        f @ TypedExpr::Function { .. } => out.push(f),
                        l @ TypedExpr::LocalGet { slot, ty, .. } => {
                            if seen.insert(*slot) {
                                match vals.get(slot) {
                                    Some(init) => stage_fns(init, vals, seen, out),
                                    None if matches!(ty, Type::Function { .. }) => out.push(l),
                                    None => {}
                                }
                            }
                        }
                        // A stage: its upstream stream and its function arguments run on the worker;
                        // the other arguments (a path, a count) and the callee are evaluated on the
                        // calling thread while the pipeline is built.
                        TypedExpr::Call { args, .. } => {
                            for a in args {
                                if matches!(*a.ty_ref(), Type::Stream(_) | Type::Function { .. }) {
                                    stage_fns(a, vals, seen, out);
                                }
                            }
                        }
                        other => for_each_child(other, &mut |c| stage_fns(c, vals, seen, out)),
                    }
                }
                stage_fns(arg, &stream_vals, &mut HashSet::new(), &mut thunks);
            } else {
                match strip_coerce(arg) {
                    TypedExpr::MakeArray { elements, .. } => {
                        for el in elements {
                            push_thunk(el, &mut thunks, &values.fns, &literals, 0);
                        }
                    }
                    other => push_thunk(other, &mut thunks, &values.fns, &literals, 0),
                }
            }
            for t in thunks {
                // A module-level value passed as the argument (`parallel(tasks)`) is read on the
                // calling thread and handed over by the runtime; only a named module function's body
                // runs on the other thread.
                if matches!(t, TypedExpr::LocalGet { slot, .. } if hazards.get(slot).is_some_and(|h| h.closure_var.is_none() && !matches!(h.ty, Type::Function { .. })
                    && (h.imported_from.is_none() || (h.deferred.is_some() && !matches!(h.ty, Type::Function { .. })))))
                {
                    continue;
                }
                let mut walk = Walk {
                    hazards: &hazards,
                    values: &values,
                    import_shared_state: &import_shared_state,
                    visited: HashSet::new(),
                    deferred: Vec::new(),
                };
                let mut via = Vec::new();
                let found = walk.find(t, &mut via);
                for (dslot, dvia) in std::mem::take(&mut walk.deferred) {
                    let h = &hazards[&dslot];
                    let Some(root) = h.deferred.clone() else { continue };
                    if !reported_deferred.insert((span.file_id, span.start, dslot)) {
                        continue;
                    }
                    let through = if dvia.is_empty() {
                        String::new()
                    } else {
                        format!(" (through `{}`)", dvia.join("` -> `"))
                    };
                    let what = match &root {
                        ThreadRoot::Imported { path, .. } => format!("`{}` imported from \"{}\"", h.name, path),
                        ThreadRoot::Own { .. } => format!("module-level `val {}` (`{}`)", h.name, h.ty),
                    };
                    self.thread_reads.push(ThreadRead { span, root, what, through });
                }
                let Some((slot, via)) = found else {
                    continue;
                };
                if !reported.insert((span.file_id, span.start, slot)) {
                    continue;
                }
                let h = &hazards[&slot];
                // ADR-042's own check (`first_mutable_capture`, which also looks inside lambdas nested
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
                let (what, help) = if let Some(from) = &h.imported_from {
                    (
                        format!("`{}` imported from \"{}\"", h.name, from),
                        "that module reaches state it shares between threads (a module-level `var`); call it before spawning and pass the result in, or keep the state in a `Shared` box (`shared`/`withLock` from std/async) or `frozen(...)` in the module that owns it".to_string(),
                    )
                } else if let Some(v) = &h.closure_var {
                    (
                        format!("module-level `val {}`, a closure over the mutable variable `{v}`", h.name),
                        "the closure's `var` is one cell every thread shares; keep the state in a `Shared` box (`shared`/`withLock` from std/async), or build the closure inside the thunk".to_string(),
                    )
                } else if h.is_var {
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
        thread_bound
    }
}
