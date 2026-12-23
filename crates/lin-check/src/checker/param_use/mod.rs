//! Which inline record array and map parameters keep their declared type.
//!
//! `(xs: { "balance": Int32 }[])` carries the caller's element type as a hidden type parameter, so
//! the body can only put the caller's own records into `xs`. A body that puts a record of its own
//! there (`push(xs, { "balance": 1 })`), or builds a container that mixes `xs` with other records,
//! needs the declared element type instead. The choice is part of the function's signature, so it is
//! made from the syntax of the body before anything is checked: a parameter keeps the hidden type
//! only when every use of it (and of the values made from it) is one that cannot store or mix in
//! another record. Each use is one of: an element read or an element field write, a call that treats
//! it the same way, an alias, or a return. Anything else gives the parameter its declared type, and
//! each call is then judged by `container_safety`.
//!
//! The same pass decides which single record parameter a declared record (or array of records) return
//! type is bound to: the one the body returns and nothing else.

mod scan;
mod signature;

use super::local_mix::mixes_of;
use super::Checker;
use crate::compat::BoundReturn;
use crate::types::Type;
use lin_parse::ast::{ArrayElement, Expr, Param, Pattern, Stmt, TypeExpr};
pub(in crate::checker) use scan::{each_leaf, tail};
use scan::{bound_names, call_parts, each_returned, pattern_names, CallUse, Uses};
use signature::{ast_data_names, signature_accepts, Accepts};
use std::collections::{HashMap, HashSet};

/// The decisions of `plan_record_params`.
pub(crate) struct RecordPlan {
    /// The inline array and map parameters, by function start and index, that keep their declared type.
    pub(crate) declared: HashSet<(u32, usize)>,
    /// The functions, by the start of their span, whose declared record return is the type of the parameter at this index.
    pub(crate) bound_returns: HashMap<u32, BoundReturn>,
}

/// A function literal bound by `val` in the block being forward-declared.
struct Sibling<'a> {
    name: &'a str,
    /// The candidates whose declared type is the function's declared return type.
    returning: Vec<usize>,
    start: u32,
    type_params: &'a [String],
    params: &'a [Param],
    candidates: Vec<usize>,
}

impl Checker {
    /// The signatures a callee name has before the block's own functions are declared: an import of
    /// this module, or a binding of an enclosing scope. The flag marks a standard-library function.
    fn outer_signatures(&self, name: &str) -> Option<(Vec<Type>, bool)> {
        if let Some((path, sigs)) = self.import_sigs.get(name) {
            return Some((sigs.clone(), path.starts_with("std/")));
        }
        let info = self.env.lookup(name)?;
        Some((vec![info.ty.clone()], name.starts_with("lin_")))
    }

    fn outer_accepts(&self, name: &str, pos: usize, own: &[bool]) -> Option<Accepts> {
        let (sigs, library) = self.outer_signatures(name)?;
        let mut all = Accepts::Yes;
        for sig in &sigs {
            match signature_accepts(sig, pos, own, library) {
                Accepts::No => return Some(Accepts::No),
                Accepts::YesAndReturnsIt => all = Accepts::YesAndReturnsIt,
                Accepts::YesAndReturnsAnElement if all == Accepts::Yes => all = Accepts::YesAndReturnsAnElement,
                _ => {}
            }
        }
        Some(all)
    }

    /// The record a type stands for: itself, or the body of the alias it names. The block's own aliases are
    /// not resolved yet when its functions are forward-declared, so they are read from their declarations.
    fn record_body(&mut self, stmts: &[Stmt], env: &crate::env::TypeEnv, ty: &Type) -> Option<Type> {
        match ty {
            Type::Object { .. } => Some(ty.clone()),
            Type::Named(n) => {
                let expanded = self.expand_named_aliases(ty);
                if matches!(expanded, Type::Object { .. }) {
                    return Some(expanded);
                }
                let local = n.split('@').next().unwrap_or(n);
                let body = stmts.iter().find_map(|s| match s {
                    Stmt::TypeDecl { name, params, body: body @ TypeExpr::Object(..), .. } if name == local && params.is_empty() => Some(body),
                    _ => None,
                })?;
                self.resolve_type_with_number_in(body, env).ok().filter(|t| matches!(t, Type::Object { .. }))
            }
            _ => None,
        }
    }

    /// The declared record type of the module value or outer binding `name` as the function at statement `at` sees it.
    fn shared_value_type(&mut self, stmts: &[Stmt], at: usize, name: &str, env: &crate::env::TypeEnv) -> Option<Type> {
        let last = stmts[..at].iter().rev().find(|s| match s {
            Stmt::Val { pattern: Pattern::Ident(n, _), .. } => n == name,
            Stmt::Var { name: n, .. } => n == name,
            _ => false,
        });
        let ty = match last {
            Some(Stmt::Val { type_ann: Some(ann), value, .. } | Stmt::Var { type_ann: Some(ann), value, .. }) if !matches!(value, Expr::Function { .. }) => self.resolve_type_with_number_in(ann, env).ok()?,
            Some(_) => return None,
            None => match self.import_sigs.get(name) {
                Some((path, sigs)) if !path.starts_with("std/") => match sigs.as_slice() {
                    [t] => t.clone(),
                    _ => return None,
                },
                _ => self.env.lookup(name)?.ty.clone(),
            },
        };
        self.record_body(stmts, env, &ty).is_some().then_some(ty)
    }

    /// The declared record type a call of `name` gives back, when the function is one of `stmts` with a named return
    /// type that does not always build its result, or an outer or imported function with a record return type.
    fn shared_call_type(&mut self, stmts: &[Stmt], name: &str, env: &crate::env::TypeEnv) -> Option<Type> {
        let defs: Vec<&Stmt> = stmts.iter().filter(|s| matches!(s, Stmt::Val { pattern: Pattern::Ident(n, _), value: Expr::Function { .. }, .. } if n == name)).collect();
        let ret = match defs.as_slice() {
            [Stmt::Val { value: Expr::Function { type_params, return_type: Some(rt), body, .. }, .. }] => {
                if !type_params.is_empty() || matches!(rt, TypeExpr::Object(..)) {
                    return None;
                }
                let mut builds = true;
                each_returned(body, true, &mut |v| builds &= matches!(v, Expr::Object(..)));
                if builds {
                    return None;
                }
                self.resolve_type_with_number_in(rt, env).ok()?
            }
            [] => {
                let (sigs, library) = self.outer_signatures(name)?;
                match sigs.as_slice() {
                    [Type::Function { ret, .. }] if !library && !ret.contains_type_var() => (**ret).clone(),
                    _ => return None,
                }
            }
            _ => return None,
        };
        self.record_body(stmts, env, &ret).is_some().then_some(ret)
    }

    /// What the function literals bound in `stmts` do with their inline record parameters.
    pub(crate) fn plan_record_params(&mut self, stmts: &[Stmt]) -> RecordPlan {
        RecordPlan { declared: self.declared_container_params(stmts), bound_returns: self.bound_record_returns(stmts) }
    }

    /// The functions bound in `stmts` whose declared return type is the record of one of their inline
    /// record parameters, or an array of it, and whose body returns nothing but that parameter (an array
    /// literal, or a local one, holding only it; or the result of a function of the block that returns
    /// the argument it is given), with the index of that parameter.
    fn bound_record_returns(&mut self, stmts: &[Stmt]) -> HashMap<u32, BoundReturn> {
        struct Candidate<'a> {
            name: &'a str,
            start: u32,
            body: &'a Expr,
            array: bool,
            ret: Type,
            shadowed: HashSet<String>,
            params: Vec<(usize, &'a str)>,
            elem_params: Vec<(usize, &'a str)>,
            /// The declared record types of the module values the body names, and of the functions it calls, that are wider than `ret`.
            shared_values: HashMap<String, Type>,
            shared_calls: HashMap<String, Type>,
        }
        let mut env: Option<crate::env::TypeEnv> = None;
        let mut cands: Vec<Candidate> = Vec::new();
        for (at, stmt) in stmts.iter().enumerate() {
            let Stmt::Val { pattern: Pattern::Ident(name, _), value: Expr::Function { type_params, params, return_type: Some(rt), body, span, .. }, .. } = stmt else { continue };
            let (leaf, array) = match rt {
                TypeExpr::Object(..) => (rt, false),
                TypeExpr::Array(inner, _) if matches!(**inner, TypeExpr::Object(..)) => (&**inner, true),
                _ => continue,
            };
            let env = env.get_or_insert_with(|| self.env.clone());
            let Ok(ret) = self.resolve_type_with_number_in(leaf, env) else { continue };
            let mut shadowed = HashSet::new();
            bound_names(body, &mut shadowed);
            let ast_params = params;
            let params: Vec<(usize, &str)> = self
                .record_param_names(type_params, params, &HashSet::new(), span.start)
                .into_iter()
                .filter_map(|(i, _)| {
                    let Pattern::Ident(n, _) = &params[i].pattern else { return None };
                    let same = matches!(params[i].type_ann, Some(TypeExpr::Object(..)))
                        && params[i].type_ann.as_ref().and_then(|t| self.resolve_type_with_number_in(t, &*env).ok()).as_ref() == Some(&ret);
                    (same && !shadowed.contains(n)).then_some((i, n.as_str()))
                })
                .collect();
            let elem_params: Vec<(usize, &str)> = if array {
                Vec::new()
            } else {
                self.record_param_names(type_params, ast_params, &HashSet::new(), span.start)
                    .into_iter()
                    .filter_map(|(i, _)| {
                        let Pattern::Ident(n, _) = &ast_params[i].pattern else { return None };
                        let ann = ast_params[i].type_ann.as_ref()?;
                        let (TypeExpr::Array(inner, _) | TypeExpr::IndexSig(_, inner, _)) = ann else { return None };
                        let same = matches!(**inner, TypeExpr::Object(..)) && self.resolve_type_with_number_in(inner, &*env).ok().as_ref() == Some(&ret);
                        (same && !shadowed.contains(n)).then_some((i, n.as_str()))
                    })
                    .collect()
            };
            let (mut shared_values, mut shared_calls) = (HashMap::new(), HashMap::new());
            if !array {
                let mut own: HashSet<String> = shadowed.clone();
                for p in ast_params {
                    let mut names = Vec::new();
                    pattern_names(&p.pattern, &mut names);
                    own.extend(names);
                }
                let mut seen: Vec<(String, bool)> = Vec::new();
                collect_names(body, &mut seen);
                for (n, called) in seen {
                    if own.contains(&n) {
                        continue;
                    }
                    let found = if called { self.shared_call_type(stmts, &n, env) } else { self.shared_value_type(stmts, at, &n, env) };
                    if let Some(t) = found.filter(|t| self.record_body(stmts, env, t).is_some_and(|body| crate::compat::is_wider_record(&body, &ret))) {
                        if called { shared_calls.insert(n, t); } else { shared_values.insert(n, t); }
                    }
                }
            }
            cands.push(Candidate { name, start: span.start, body, array, ret, shadowed, params, elem_params, shared_values, shared_calls });
        }
        let mut out: HashMap<u32, BoundReturn> = HashMap::new();
        loop {
            let before = out.len();
            for c in &cands {
                if out.contains_key(&c.start) {
                    continue;
                }
                if !c.array {
                    let sibling_fresh = std::cell::Cell::new(false);
                    let handed = |e: &Expr| -> Option<Option<usize>> {
                        let (Some(callee), args) = call_parts(e) else { return None };
                        if c.shadowed.contains(callee) {
                            return None;
                        }
                        if callee == c.name {
                            return Some(None);
                        }
                        let sibling = cands.iter().find(|d| d.name == callee && !d.array && d.ret == c.ret).and_then(|d| out.get(&d.start))?;
                        let handed = c.params.iter().find(|(_, pn)| sibling.params.iter().any(|k| matches!(args.get(*k), Some(Expr::Ident(n, _)) if n == pn)))?;
                        sibling_fresh.set(sibling_fresh.get() || sibling.fresh);
                        Some(Some(handed.0))
                    };
                    let shared = |e: &Expr| -> Option<Type> {
                        match e {
                            Expr::Ident(n, _) => c.shared_values.get(n).cloned(),
                            _ => call_parts(e).0.and_then(|callee| c.shared_calls.get(callee).cloned()),
                        }
                    };
                    if let Some(mut bound) = record_leaf_params(c.body, &c.params, &c.elem_params, &handed, &shared) {
                        bound.fresh |= sibling_fresh.get();
                        out.insert(c.start, bound);
                    }
                    continue;
                }
                for &(i, pname) in &c.params {
                    let only_param = |e: &Expr| matches!(e, Expr::Ident(n, _) if n == pname);
                    let holds_only_param = |e: &Expr| matches!(e, Expr::Array(elems, ..) if elems.iter().all(|el| matches!(el, ArrayElement::Expr(x) if only_param(x))));
                    let hands_back = |e: &Expr| {
                        let Expr::Call { func, args, .. } = e else { return false };
                        let Expr::Ident(callee, _) = &**func else { return false };
                        !c.shadowed.contains(callee)
                            && cands.iter().any(|d| {
                                d.name == callee
                                    && d.array
                                    && d.ret == c.ret
                                    && out.get(&d.start).is_some_and(|ks| ks.params.iter().any(|k| args.get(*k).is_some_and(|a| only_param(a))))
                            })
                    };
                    let mut ok = true;
                    let mut any = false;
                    each_returned(c.body, true, &mut |v| {
                        any = true;
                        ok &= hands_back(v) || holds_only_param(v) || matches!(v, Expr::Ident(local, _) if local_holds_only(c.body, local, &holds_only_param));
                    });
                    if ok && any {
                        out.insert(c.start, BoundReturn { params: vec![i], ..BoundReturn::default() });
                        break;
                    }
                }
            }
            if out.len() == before {
                return out;
            }
        }
    }

    /// The inline record array and map parameters, by function start and index, of the function
    /// literals bound in `stmts` that keep their declared type.
    fn declared_container_params(&mut self, stmts: &[Stmt]) -> HashSet<(u32, usize)> {
        let mut siblings: Vec<Sibling> = Vec::new();
        let mut bodies: Vec<&Expr> = Vec::new();
        for stmt in stmts {
            let Stmt::Val { pattern: Pattern::Ident(name, _), value: Expr::Function { type_params, params, return_type, body, span, .. }, .. } = stmt else { continue };
            let candidates: Vec<usize> = self
                .record_param_names(type_params, params, &HashSet::new(), span.start)
                .into_iter()
                .map(|(i, _)| i)
                .filter(|i| matches!(params[*i].type_ann, Some(TypeExpr::Array(..) | TypeExpr::IndexSig(..))))
                .collect();
            let returning: Vec<usize> = match return_type {
                Some(rt @ (TypeExpr::Array(..) | TypeExpr::IndexSig(..))) => {
                    let env = self.env.clone();
                    let ret = self.resolve_type_with_number_in(rt, &env).ok();
                    candidates
                        .iter()
                        .copied()
                        .filter(|i| {
                            let param = params[*i].type_ann.as_ref().and_then(|t| self.resolve_type_with_number_in(t, &env).ok());
                            ret.is_none() || param.is_none() || ret == param
                        })
                        .collect()
                }
                _ => Vec::new(),
            };
            siblings.push(Sibling { name, returning, start: span.start, type_params, params, candidates });
            bodies.push(body);
        }
        let mut declared: HashSet<(u32, usize)> = HashSet::new();
        if siblings.iter().all(|s| s.candidates.is_empty()) {
            return declared;
        }
        let sibling_names: HashSet<&str> = siblings.iter().map(|s| s.name).collect();
        let mut pending: Vec<(u32, usize, Vec<CallUse>)> = Vec::new();
        // Whether everything a function returns is, or is made from, one of its returning candidates.
        let mut clean_returns: HashMap<(u32, usize), bool> = HashMap::new();
        for (s, body) in siblings.iter().zip(&bodies) {
            for &i in &s.candidates {
                let Pattern::Ident(pname, _) = &s.params[i].pattern else {
                    declared.insert((s.start, i));
                    continue;
                };
                let resolve = |callee: &str, pos: usize, own: &[bool]| -> Accepts {
                    if sibling_names.contains(callee) {
                        return Accepts::YesAndReturnsIt;
                    }
                    self.outer_accepts(callee, pos, own).unwrap_or(Accepts::No)
                };
                let mut uses = Uses::scan_param(pname, s.params, body, &resolve);
                if s.returning.contains(&i) {
                    let mut clean = true;
                    each_returned(body, true, &mut |v| {
                        clean &= matches!(v, Expr::NullLit(_)) || (uses.makes(v, &resolve) == Accepts::YesAndReturnsIt && !uses.literal_with_others(v))
                    });
                    clean_returns.insert((s.start, i), clean);
                }
                let mut deferred = Vec::new();
                for c in std::mem::take(&mut uses.calls) {
                    if sibling_names.contains(c.callee.as_str()) {
                        deferred.push(c);
                    } else if self.outer_accepts(&c.callee, c.pos, &c.own).unwrap_or(Accepts::No) == Accepts::No {
                        uses.declared = true;
                    }
                }
                if uses.declared {
                    declared.insert((s.start, i));
                } else if !deferred.is_empty() {
                    pending.push((s.start, i, deferred));
                }
            }
        }
        let by_name: HashMap<&str, Vec<&Sibling>> = siblings.iter().fold(HashMap::new(), |mut m, s| {
            m.entry(s.name).or_default().push(s);
            m
        });
        let sibling_accepts = |s: &Sibling, c: &CallUse, declared: &HashSet<(u32, usize)>| -> bool {
            if s.candidates.contains(&c.pos) {
                return !declared.contains(&(s.start, c.pos));
            }
            let Some(ann) = s.params.get(c.pos).and_then(|p| p.type_ann.as_ref()) else { return false };
            let mut mine = HashSet::new();
            ast_data_names(ann, s.type_params, &mut mine);
            if mine.is_empty() {
                return false;
            }
            s.params.iter().enumerate().all(|(k, other)| {
                if k == c.pos || c.own.get(k).copied().unwrap_or(k >= c.own.len()) {
                    return true;
                }
                let mut theirs = HashSet::new();
                if let Some(a) = &other.type_ann {
                    ast_data_names(a, s.type_params, &mut theirs);
                }
                theirs.is_disjoint(&mine)
            })
        };
        loop {
            let before = declared.len();
            // A declared array or map return type is read as the type of the first parameter declared
            // with that type that keeps the hidden type (`compat::hidden_return`), which only holds when
            // everything returned is that parameter or made from it. Otherwise every such parameter
            // keeps the declared type.
            for s in &siblings {
                let bound = s.returning.iter().find(|j| !declared.contains(&(s.start, **j)));
                if bound.is_some_and(|j| !clean_returns.get(&(s.start, *j)).copied().unwrap_or(false)) {
                    declared.extend(s.returning.iter().map(|j| (s.start, *j)));
                }
            }
            for (start, i, calls) in &pending {
                if declared.contains(&(*start, *i)) {
                    continue;
                }
                let ok = calls.iter().all(|c| by_name[c.callee.as_str()].iter().all(|s| sibling_accepts(s, c, &declared)));
                if !ok {
                    declared.insert((*start, *i));
                }
            }
            if declared.len() == before {
                return declared;
            }
        }
    }
}

/// The inline record parameters (by index) that a record-returning function body may hand back: the
/// parameter itself, a local, `if`, `match`, `??` or block that yields it, or the result of a sibling
/// function that hands its argument back (`handed`), beside records the body builds itself. `None` when
/// the body returns anything else, or never returns a parameter.
fn record_leaf_params(body: &Expr, params: &[(usize, &str)], elem_params: &[(usize, &str)], handed: &dyn Fn(&Expr) -> Option<Option<usize>>, shared: &dyn Fn(&Expr) -> Option<Type>) -> Option<BoundReturn> {
    fn leaves(e: &Expr) -> Vec<Expr> {
        let mut out = Vec::new();
        each_returned(e, true, &mut |v| out.push(v.clone()));
        out
    }
    fn visit(body: &Expr, params: &[(usize, &str)], elem_params: &[(usize, &str)], handed: &dyn Fn(&Expr) -> Option<Option<usize>>, shared: &dyn Fn(&Expr) -> Option<Type>, v: &Expr, depth: u32, found: &mut BoundReturn) -> bool {
        if depth > 6 {
            return false;
        }
        match v {
            Expr::NullLit(..) => true,
            Expr::Object(..) => {
                found.fresh = true;
                true
            }
            Expr::Coalesce { left, right, .. } => {
                leaves(left).iter().chain(leaves(right).iter()).all(|x| visit(body, params, elem_params, handed, shared, x, depth + 1, found))
            }
            Expr::Ident(n, _) => {
                if let Some((i, _)) = params.iter().find(|(_, pn)| pn == n) {
                    if !found.params.contains(i) {
                        found.params.push(*i);
                    }
                    return true;
                }
                if let Some(t) = shared(v) {
                    if !found.shared.contains(&t) {
                        found.shared.push(t);
                    }
                    return true;
                }
                let Expr::Block(stmts, tail_expr, ..) = body else { return false };
                let Some(at) = stmts.iter().position(|s| matches!(s, Stmt::Val { pattern: Pattern::Ident(x, _), .. } | Stmt::Var { name: x, .. } if x == n)) else { return false };
                let (Stmt::Val { value, .. } | Stmt::Var { value, .. }) = &stmts[at] else { return false };
                let mut sources = vec![value.clone()];
                sources.extend(mixes_of(n, &stmts[at + 1..], tail_expr));
                sources.iter().flat_map(leaves).all(|x| visit(body, params, elem_params, handed, shared, &x, depth + 1, found))
            }
            _ if element_of(v, elem_params).is_some() => {
                let i = element_of(v, elem_params).unwrap_or_default();
                if !found.elems.contains(&i) {
                    found.elems.push(i);
                }
                true
            }
            _ => match handed(v) {
                Some(Some(i)) => {
                    if !found.params.contains(&i) {
                        found.params.push(i);
                    }
                    true
                }
                Some(None) => true,
                None => match shared(v) {
                    Some(t) => {
                        if !found.shared.contains(&t) {
                            found.shared.push(t);
                        }
                        true
                    }
                    None => false,
                },
            },
        }
    }
    let mut found = BoundReturn::default();
    let ok = leaves(body).iter().all(|v| visit(body, params, elem_params, handed, shared, v, 0, &mut found));
    (ok && !(found.params.is_empty() && found.elems.is_empty() && found.shared.is_empty())).then_some(found)
}

/// The index of the array or map parameter whose element `e` is: `xs[k]`, `xs.at(k)`, `xs.first()`, `xs.last()`, `xs.find(f)`.
fn element_of(e: &Expr, elem_params: &[(usize, &str)]) -> Option<usize> {
    let is_param = |x: &Expr| match x {
        Expr::Ident(n, _) => elem_params.iter().find(|(_, pn)| pn == n).map(|(i, _)| *i),
        _ => None,
    };
    match e {
        Expr::Index { object, .. } => is_param(object),
        Expr::DotCall { receiver, method, .. } if matches!(method.as_str(), "at" | "first" | "last" | "find") => is_param(receiver),
        Expr::Call { func, args, .. } if matches!(&**func, Expr::Ident(m, _) if matches!(m.as_str(), "at" | "first" | "last" | "find")) => args.first().and_then(is_param),
        _ => None,
    }
}

/// True when `local` is a `val` of the body's own block whose array literal holds only the parameter
/// and which is never given anything else.
fn local_holds_only(body: &Expr, local: &str, holds_only_param: &dyn Fn(&Expr) -> bool) -> bool {
    let Expr::Block(stmts, tail_expr, ..) = body else { return false };
    let Some(i) = stmts.iter().position(|s| matches!(s, Stmt::Val { pattern: Pattern::Ident(n, _), .. } if n == local)) else { return false };
    let Stmt::Val { value, .. } = &stmts[i] else { return false };
    holds_only_param(value) && mixes_of(local, &stmts[i + 1..], tail_expr).is_empty()
}

/// Every name `e` mentions, and whether it is called (`f(..)`, `x.f(..)`), for the module values and functions a
/// returned value may be made of.
fn collect_names(e: &Expr, out: &mut Vec<(String, bool)>) {
    match e {
        Expr::Ident(n, _) => out.push((n.clone(), false)),
        Expr::Call { func, .. } => {
            if let Expr::Ident(n, _) = &**func {
                out.push((n.clone(), true));
            }
        }
        Expr::DotCall { method, .. } => out.push((method.clone(), true)),
        _ => {}
    }
    lin_parse::return_check::for_each_child(e, &mut |c| collect_names(c, out));
}
