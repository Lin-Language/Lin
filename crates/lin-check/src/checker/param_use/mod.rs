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

mod scan;
mod signature;

use super::local_mix::mixes_of;
use super::Checker;
use crate::types::Type;
use lin_parse::ast::{ArrayElement, Expr, Param, Pattern, Stmt, TypeExpr};
pub(in crate::checker) use scan::tail;
use scan::{bound_names, each_returned, CallUse, Uses};
use signature::{ast_data_names, signature_accepts, Accepts};
use std::collections::{HashMap, HashSet};

/// The decisions of `plan_record_params`.
pub(crate) struct RecordPlan {
    /// The inline array and map parameters, by function start and index, that keep their declared type.
    pub(crate) declared: HashSet<(u32, usize)>,
    /// The functions, by the start of their span, whose declared record return is their parameter's type.
    pub(crate) bound_returns: HashSet<u32>,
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

    /// What the function literals bound in `stmts` do with their inline record parameters.
    pub(crate) fn plan_record_params(&mut self, stmts: &[Stmt]) -> RecordPlan {
        RecordPlan { declared: self.declared_container_params(stmts), bound_returns: self.bound_record_returns(stmts) }
    }

    /// The functions bound in `stmts` whose declared return type is the record of their first inline
    /// record parameter, or an array of it, and whose body returns nothing but that parameter (or an
    /// array literal, or a local one, holding only it).
    fn bound_record_returns(&mut self, stmts: &[Stmt]) -> HashSet<u32> {
        let mut out = HashSet::new();
        for stmt in stmts {
            let Stmt::Val { value: Expr::Function { params, return_type: Some(rt), body, span, .. }, .. } = stmt else { continue };
            let (leaf, array) = match rt {
                TypeExpr::Object(..) => (rt, false),
                TypeExpr::Array(inner, _) if matches!(**inner, TypeExpr::Object(..)) => (&**inner, true),
                _ => continue,
            };
            let env = self.env.clone();
            let Ok(ret) = self.resolve_type_with_number_in(leaf, &env) else { continue };
            let hidden = self.record_param_names(params, &HashSet::new(), span.start);
            let first = hidden.iter().map(|(i, _)| *i).find(|i| {
                matches!(params[*i].type_ann, Some(TypeExpr::Object(..))) && params[*i].type_ann.as_ref().and_then(|t| self.resolve_type_with_number_in(t, &env).ok()).as_ref() == Some(&ret)
            });
            let Some(Pattern::Ident(name, _)) = first.map(|i| &params[i].pattern) else { continue };
            let mut shadowed = HashSet::new();
            bound_names(body, &mut shadowed);
            let only_param = |e: &Expr| matches!(e, Expr::Ident(n, _) if n == name);
            let holds_only_param = |e: &Expr| matches!(e, Expr::Array(elems, ..) if elems.iter().all(|el| matches!(el, ArrayElement::Expr(x) if only_param(x))));
            let mut ok = !shadowed.contains(name);
            let mut any = false;
            each_returned(body, true, &mut |v| {
                any = true;
                ok &= match v {
                    _ if !array => only_param(v),
                    _ if holds_only_param(v) => true,
                    Expr::Ident(local, _) => local_holds_only(body, local, &holds_only_param),
                    _ => false,
                };
            });
            if ok && any {
                out.insert(span.start);
            }
        }
        out
    }

    /// The inline record array and map parameters, by function start and index, of the function
    /// literals bound in `stmts` that keep their declared type.
    fn declared_container_params(&mut self, stmts: &[Stmt]) -> HashSet<(u32, usize)> {
        let mut siblings: Vec<Sibling> = Vec::new();
        let mut bodies: Vec<&Expr> = Vec::new();
        for stmt in stmts {
            let Stmt::Val { pattern: Pattern::Ident(name, _), value: Expr::Function { type_params, params, return_type, body, span, .. }, .. } = stmt else { continue };
            let candidates: Vec<usize> = self
                .record_param_names(params, &HashSet::new(), span.start)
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
                // A declared array or map return type is read as the type of the first parameter declared
                // with that type (`compat::hidden_return`), which only holds when everything returned is
                // that parameter or made from it. Otherwise every such parameter keeps the declared type.
                if s.returning.first() == Some(&i) {
                    let mut other = false;
                    each_returned(body, true, &mut |v| {
                        other |= !matches!(v, Expr::NullLit(_)) && (uses.makes(v, &resolve) != Accepts::YesAndReturnsIt || uses.literal_with_others(v))
                    });
                    if other {
                        declared.extend(s.returning.iter().map(|j| (s.start, *j)));
                    }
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

/// True when `local` is a `val` of the body's own block whose array literal holds only the parameter
/// and which is never given anything else.
fn local_holds_only(body: &Expr, local: &str, holds_only_param: &dyn Fn(&Expr) -> bool) -> bool {
    let Expr::Block(stmts, tail_expr, ..) = body else { return false };
    let Some(i) = stmts.iter().position(|s| matches!(s, Stmt::Val { pattern: Pattern::Ident(n, _), .. } if n == local)) else { return false };
    let Stmt::Val { value, .. } = &stmts[i] else { return false };
    holds_only_param(value) && mixes_of(local, &stmts[i + 1..], tail_expr).is_empty()
}
