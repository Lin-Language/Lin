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

use super::expr::type_mentions_generic_tv;
use super::Checker;
use crate::types::Type;
use lin_parse::ast::{ArrayElement, Expr, MatchPattern, ObjectField, Param, Pattern, Stmt, TypeExpr};
use lin_parse::return_check::for_each_child;
use std::collections::{HashMap, HashSet};

/// One call that receives the parameter: the callee, the argument position, and for every argument
/// whether it is the parameter itself or one of its elements.
struct CallUse {
    callee: String,
    pos: usize,
    own: Vec<bool>,
}

#[derive(Default)]
struct Uses {
    aliases: HashSet<String>,
    elems: HashSet<String>,
    declared: bool,
    calls: Vec<CallUse>,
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

/// What a callee does with the argument at one position.
#[derive(Clone, Copy, PartialEq)]
enum Accepts {
    No,
    Yes,
    /// The result is, or holds, the argument's elements.
    YesAndReturnsIt,
    YesAndReturnsAnElement,
}

fn pattern_names(p: &Pattern, out: &mut Vec<String>) {
    match p {
        Pattern::Ident(n, _) => out.push(n.clone()),
        Pattern::Object(fields, rest, _) => {
            fields.iter().for_each(|f| pattern_names(&f.pattern, out));
            out.extend(rest.iter().cloned());
        }
        Pattern::Array(elems, rest, _) => {
            elems.iter().for_each(|e| pattern_names(e, out));
            out.extend(rest.iter().cloned());
        }
        Pattern::TypeName(..) | Pattern::Literal(_) | Pattern::Wildcard(_) => {}
    }
}

fn tail(e: &Expr) -> &Expr {
    match e {
        Expr::Block(_, t, ..) => tail(t),
        _ => e,
    }
}

/// The type parameters a parameter annotation holds as data (not inside a function type).
fn ast_data_names(t: &TypeExpr, type_params: &[String], out: &mut HashSet<String>) {
    match t {
        TypeExpr::Named(n, _) if type_params.contains(n) => {
            out.insert(n.clone());
        }
        TypeExpr::Generic(_, args, _) => args.iter().for_each(|a| ast_data_names(a, type_params, out)),
        TypeExpr::Array(i, _) => ast_data_names(i, type_params, out),
        TypeExpr::FixedArray(v, _) | TypeExpr::Union(v, _) | TypeExpr::Intersection(v, _) | TypeExpr::TaggedUnion(v, _) => {
            v.iter().for_each(|a| ast_data_names(a, type_params, out))
        }
        TypeExpr::Object(f, _) => f.iter().for_each(|(_, a)| ast_data_names(a, type_params, out)),
        TypeExpr::IndexSig(k, v, _) => {
            ast_data_names(k, type_params, out);
            ast_data_names(v, type_params, out);
        }
        _ => {}
    }
}

/// The quantified type parameters a parameter type holds as data (not inside a function type).
fn data_tvs(t: &Type, out: &mut HashSet<u32>) {
    match t {
        Type::TypeVar(id) if *id != u32::MAX => {
            out.insert(*id);
        }
        Type::Array(i) | Type::Iterator(i) | Type::Shared(i) | Type::Stream(i) | Type::Promise(i) => data_tvs(i, out),
        Type::Map { key, value, .. } => {
            data_tvs(key, out);
            data_tvs(value, out);
        }
        Type::FixedArray(v) | Type::Union(v) | Type::Opaque(_, v) => v.iter().for_each(|a| data_tvs(a, out)),
        Type::Object { fields, .. } => fields.values().for_each(|a| data_tvs(a, out)),
        _ => {}
    }
}

fn mentions_any_tv(t: &Type, ids: &HashSet<u32>) -> bool {
    match t {
        Type::TypeVar(id) => ids.contains(id),
        Type::Array(i) | Type::Iterator(i) | Type::Shared(i) | Type::Stream(i) | Type::Promise(i) => mentions_any_tv(i, ids),
        Type::Map { key, value, .. } => mentions_any_tv(key, ids) || mentions_any_tv(value, ids),
        Type::FixedArray(v) | Type::Union(v) | Type::Opaque(_, v) => v.iter().any(|a| mentions_any_tv(a, ids)),
        Type::Object { fields, .. } => fields.values().any(|a| mentions_any_tv(a, ids)),
        Type::Function { params, ret, .. } => params.iter().any(|a| mentions_any_tv(a, ids)) || mentions_any_tv(ret, ids),
        _ => false,
    }
}

/// How a function of type `sig` treats the argument at `pos`, given which arguments are the
/// parameter's own values. `library` marks a standard-library function, whose concrete parameters
/// are judged by `container_safety` from its listed effects.
fn signature_accepts(sig: &Type, pos: usize, own: &[bool], library: bool) -> Accepts {
    let Type::Function { params, ret, .. } = sig else { return Accepts::No };
    let Some(p) = params.get(pos) else { return Accepts::No };
    let mut mine = HashSet::new();
    data_tvs(p, &mut mine);
    if mine.is_empty() {
        return if library { Accepts::Yes } else { Accepts::No };
    }
    let hidden = crate::compat::hidden_leaf_id(p).is_some();
    if !hidden {
        for (k, other) in params.iter().enumerate() {
            if k == pos || own.get(k).copied().unwrap_or(k >= own.len()) {
                continue;
            }
            let mut theirs = HashSet::new();
            data_tvs(other, &mut theirs);
            if !theirs.is_disjoint(&mine) {
                return Accepts::No;
            }
        }
    }
    match &**ret {
        Type::TypeVar(id) if mine.contains(id) && !matches!(p, Type::TypeVar(_)) => Accepts::YesAndReturnsAnElement,
        Type::Union(ms) if !matches!(p, Type::TypeVar(_)) && ms.iter().all(|m| matches!(m, Type::Null) || matches!(m, Type::TypeVar(id) if mine.contains(id))) => {
            Accepts::YesAndReturnsAnElement
        }
        r if mentions_any_tv(r, &mine) => Accepts::YesAndReturnsIt,
        // A callback handed the elements can hand them back (`xs.map(x => x)`).
        r if type_mentions_generic_tv(r) && params.iter().any(|q| matches!(q, Type::Function { .. }) && mentions_any_tv(q, &mine)) => Accepts::YesAndReturnsIt,
        // An unannotated result is an inference variable until the body is checked.
        Type::TypeVar(id) if *id != u32::MAX && !hidden => Accepts::Yes,
        Type::TypeVar(id) if *id != u32::MAX => Accepts::YesAndReturnsIt,
        _ => Accepts::Yes,
    }
}

impl Uses {
    fn is_alias(&self, e: &Expr) -> bool {
        matches!(e, Expr::Ident(n, _) if self.aliases.contains(n))
    }

    fn is_own(&self, e: &Expr) -> bool {
        match e {
            Expr::Ident(n, _) => self.aliases.contains(n) || self.elems.contains(n),
            Expr::Index { object, .. } => self.is_alias(object),
            _ => false,
        }
    }

    /// An array literal that spreads the parameter beside values that are not its own.
    fn literal_with_others(&self, e: &Expr) -> bool {
        match tail(e) {
            Expr::Array(elems, ..) => elems.iter().any(|el| match el {
                ArrayElement::Spread(x) => !self.is_alias(x),
                ArrayElement::Expr(x) => !self.is_own(x),
            }),
            _ => false,
        }
    }

    /// The branches of a join hold the parameter beside something else.
    fn mixed(&self, branches: &[&Expr]) -> bool {
        let n = branches.iter().filter(|b| self.is_alias(tail(b))).count();
        n > 0 && n < branches.len()
    }

    fn call(&mut self, callee: Option<&str>, args: &[&Expr]) {
        let own: Vec<bool> = args.iter().map(|a| self.is_own(a)).collect();
        for (pos, a) in args.iter().enumerate() {
            if !self.is_alias(a) {
                self.scan(a);
                continue;
            }
            match callee {
                Some(c) => self.calls.push(CallUse { callee: c.to_string(), pos, own: own.clone() }),
                None => self.declared = true,
            }
        }
    }

    /// What `value` is in terms of the parameter: the parameter or a container made from it
    /// (`YesAndReturnsIt`), one of its elements, or something else (`Yes`).
    fn makes(&self, value: &Expr, resolve: &dyn Fn(&str, usize, &[bool]) -> Accepts) -> Accepts {
        match tail(value) {
            v if self.is_alias(v) => Accepts::YesAndReturnsIt,
            Expr::Ident(n, _) if self.elems.contains(n) => Accepts::YesAndReturnsAnElement,
            Expr::Index { object, .. } if self.is_alias(object) => Accepts::YesAndReturnsAnElement,
            Expr::If { then_branch, else_branch, .. } if self.is_alias(tail(then_branch)) || self.is_alias(tail(else_branch)) => Accepts::YesAndReturnsIt,
            Expr::Match { arms, .. } if arms.iter().any(|a| self.is_alias(tail(&a.body))) => Accepts::YesAndReturnsIt,
            Expr::Array(elems, ..) if elems.iter().any(|el| matches!(el, ArrayElement::Spread(x) if self.is_alias(x))) => Accepts::YesAndReturnsIt,
            call @ (Expr::Call { .. } | Expr::DotCall { .. }) => {
                let (callee, args) = call_parts(call);
                let own: Vec<bool> = args.iter().map(|a| self.is_own(a)).collect();
                let mut made = Accepts::Yes;
                for (pos, a) in args.iter().enumerate() {
                    if self.is_alias(a) {
                        match callee.map(|c| resolve(c, pos, &own)) {
                            Some(Accepts::YesAndReturnsIt) | None | Some(Accepts::No) => made = Accepts::YesAndReturnsIt,
                            Some(Accepts::YesAndReturnsAnElement) if made == Accepts::Yes => made = Accepts::YesAndReturnsAnElement,
                            _ => {}
                        }
                    }
                }
                made
            }
            _ => Accepts::Yes,
        }
    }

    /// The names a `val` binds when its value is, or is made from, the parameter.
    fn bind(&mut self, pattern: &Pattern, value: &Expr, resolve: &dyn Fn(&str, usize, &[bool]) -> Accepts) {
        let mut names = Vec::new();
        pattern_names(pattern, &mut names);
        match self.makes(value, resolve) {
            Accepts::YesAndReturnsIt => {
                if !matches!(pattern, Pattern::Ident(..)) {
                    self.elems.extend(names.iter().cloned());
                }
                self.aliases.extend(names)
            }
            Accepts::YesAndReturnsAnElement => self.elems.extend(names),
            _ => {}
        }
    }

    fn scan(&mut self, e: &Expr) {
        match e {
            Expr::Call { func, args, .. } => {
                let callee = match &**func {
                    Expr::Ident(n, _) => Some(n.as_str()),
                    other => {
                        self.scan(other);
                        None
                    }
                };
                let args: Vec<&Expr> = args.iter().collect();
                self.call(callee, &args);
            }
            Expr::DotCall { receiver, method, args, .. } => {
                let mut all: Vec<&Expr> = vec![receiver];
                all.extend(args.iter().flatten());
                self.call(Some(method.as_str()), &all);
            }
            Expr::IndexAssign { object, key, value, .. } => {
                if self.is_alias(object) {
                    if !self.is_own(value) {
                        self.declared = true;
                    }
                } else {
                    self.scan(object);
                }
                if self.is_alias(value) && !self.is_alias(object) {
                    self.declared = true;
                }
                self.scan(key);
                self.scan(value);
            }
            Expr::Assign { target, value, .. } => {
                if self.is_alias(value) || self.aliases.contains(target) {
                    self.declared = true;
                }
                self.scan(value);
            }
            Expr::Array(elems, ..) => {
                for el in elems {
                    match el {
                        ArrayElement::Expr(x) => {
                            if self.is_alias(x) {
                                self.declared = true;
                            }
                            self.scan(x);
                        }
                        // `[...xs, r]` is a new array whose element type is the join of the two.
                        ArrayElement::Spread(x) => {
                            if !self.is_alias(x) {
                                self.scan(x);
                            }
                        }
                    }
                }
            }
            Expr::Object(fields, ..) => {
                for f in fields {
                    match f {
                        ObjectField::Pair(k, v) => {
                            if self.is_alias(v) {
                                self.declared = true;
                            }
                            self.scan(k);
                            self.scan(v);
                        }
                        ObjectField::Spread(x) => {
                            if self.is_alias(x) {
                                self.declared = true;
                            }
                            self.scan(x);
                        }
                    }
                }
            }
            Expr::If { condition, then_branch, else_branch, .. } => {
                if self.mixed(&[then_branch, else_branch]) {
                    self.declared = true;
                }
                self.scan(condition);
                self.scan(then_branch);
                self.scan(else_branch);
            }
            Expr::Coalesce { left, right, .. } => {
                if self.mixed(&[left, right]) {
                    self.declared = true;
                }
                self.scan(left);
                self.scan(right);
            }
            Expr::Match { scrutinee, arms, .. } => {
                let bodies: Vec<&Expr> = arms.iter().map(|a| &a.body).collect();
                if self.mixed(&bodies) {
                    self.declared = true;
                }
                if self.is_alias(scrutinee) {
                    for arm in arms {
                        if let MatchPattern::Is(p) | MatchPattern::Has(p) = &arm.pattern {
                            let mut names = Vec::new();
                            pattern_names(p, &mut names);
                            self.aliases.extend(names);
                        }
                    }
                }
                self.scan(scrutinee);
                for arm in arms {
                    if let Some(g) = &arm.guard {
                        self.scan(g);
                    }
                    self.scan(&arm.body);
                }
            }
            _ => for_each_child(e, &mut |c| self.scan(c)),
        }
    }

    fn scan_bindings(&mut self, e: &Expr, resolve: &dyn Fn(&str, usize, &[bool]) -> Accepts) {
        if let Expr::Block(stmts, ..) = e {
            for s in stmts {
                match s {
                    Stmt::Val { pattern, value, .. } => self.bind(pattern, value, resolve),
                    Stmt::Var { name, value, .. } => self.bind(&Pattern::Ident(name.clone(), value.span()), value, resolve),
                    _ => {}
                }
            }
        }
        for_each_child(e, &mut |c| self.scan_bindings(c, resolve));
    }
}

/// Calls `f` with every value a function body can return: its tail values and the operands of its
/// `return`s.
fn each_returned(e: &Expr, in_tail: bool, f: &mut dyn FnMut(&Expr)) {
    match e {
        Expr::Function { .. } => {}
        Expr::Return(v, _) => {
            if let Some(v) = v {
                each_returned(v, true, f);
            }
        }
        Expr::Block(stmts, t, ..) => {
            for s in stmts {
                match s {
                    Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => each_returned(value, false, f),
                    Stmt::Expr(x) => each_returned(x, false, f),
                    _ => {}
                }
            }
            each_returned(t, in_tail, f);
        }
        Expr::If { condition, then_branch, else_branch, .. } => {
            each_returned(condition, false, f);
            each_returned(then_branch, in_tail, f);
            each_returned(else_branch, in_tail, f);
        }
        Expr::Match { scrutinee, arms, .. } => {
            each_returned(scrutinee, false, f);
            for arm in arms {
                each_returned(&arm.body, in_tail, f);
            }
        }
        _ => {
            if in_tail {
                f(e);
            }
            for_each_child(e, &mut |c| each_returned(c, false, f));
        }
    }
}

fn call_parts(e: &Expr) -> (Option<&str>, Vec<&Expr>) {
    match e {
        Expr::Call { func, args, .. } => (
            match &**func {
                Expr::Ident(n, _) => Some(n.as_str()),
                _ => None,
            },
            args.iter().collect(),
        ),
        Expr::DotCall { receiver, method, args, .. } => {
            let mut all: Vec<&Expr> = vec![receiver];
            all.extend(args.iter().flatten());
            (Some(method.as_str()), all)
        }
        _ => (None, Vec::new()),
    }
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

    /// The inline record array and map parameters, by function start and index, of the function
    /// literals bound in `stmts` that keep their declared type.
    pub(crate) fn declared_container_params(&mut self, stmts: &[Stmt]) -> HashSet<(u32, usize)> {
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
                let mut uses = Uses::default();
                uses.aliases.insert(pname.clone());
                let mut known = 0;
                while known != uses.aliases.len() + uses.elems.len() {
                    known = uses.aliases.len() + uses.elems.len();
                    uses.scan_bindings(body, &resolve);
                }
                uses.scan(body);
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

/// The values a local is given after its declaration, in the rest of its block: what is assigned to
/// it, stored at an index of it, or passed beside it to a call that takes it first.
fn mix_values(name: &str, e: &Expr, out: &mut Vec<Expr>) {
    let is_local = |x: &Expr| matches!(x, Expr::Ident(n, _) if n == name);
    let record_like = |x: &&Expr| matches!(tail(x), Expr::Object(..) | Expr::Ident(..) | Expr::If { .. } | Expr::Match { .. } | Expr::Call { .. });
    match e {
        Expr::Assign { target, value, .. } if target == name => out.push((**value).clone()),
        Expr::IndexAssign { object, value, .. } if is_local(object) => out.push((**value).clone()),
        Expr::Call { func, args, .. } if matches!(&**func, Expr::Ident(..)) && args.first().is_some_and(is_local) => {
            out.extend(args[1..].iter().filter(record_like).cloned())
        }
        Expr::DotCall { receiver, args, .. } if is_local(receiver) => out.extend(args.iter().flatten().filter(record_like).cloned()),
        _ => {}
    }
    for_each_child(e, &mut |c| mix_values(name, c, out));
}

/// Whether `e` assigns a field or element reached from the local `name` (`name["f"] = ..`).
fn writes_through(name: &str, e: &Expr) -> bool {
    fn root(e: &Expr) -> Option<&str> {
        match e {
            Expr::Ident(n, _) => Some(n),
            Expr::Index { object, .. } => root(object),
            _ => None,
        }
    }
    if let Expr::IndexAssign { object, .. } = e {
        if root(object) == Some(name) {
            return true;
        }
    }
    let mut found = false;
    for_each_child(e, &mut |c| found |= writes_through(name, c));
    found
}

impl Checker {
    /// Before `val v = name` is checked: does the rest of the block write through `v`?
    pub(crate) fn note_alias_written(&mut self, stmt: &Stmt, rest: &[Stmt], block_tail: &Expr) {
        self.alias_written = false;
        let Stmt::Val { pattern: Pattern::Ident(name, _), type_ann: None, value: Expr::Ident(..), .. } = stmt else { return };
        self.alias_written = rest.iter().any(|s| match s {
            Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => writes_through(name, value),
            Stmt::Expr(e) => writes_through(name, e),
            _ => false,
        }) || writes_through(name, block_tail);
    }

    /// Before a `var`, or a `val` bound to an array literal, is checked inside a function with a
    /// hidden record parameter: collect what the rest of the block gives that local.
    pub(crate) fn note_local_mix(&mut self, stmt: &Stmt, rest: &[Stmt], block_tail: &Expr) {
        self.local_mix.clear();
        if !crate::compat::in_hidden_record_fn() {
            return;
        }
        let name = match stmt {
            Stmt::Var { name, type_ann: None, .. } => name,
            Stmt::Val { pattern: Pattern::Ident(name, _), type_ann: None, value: Expr::Array(..), .. } => name,
            _ => return,
        };
        let mut out = Vec::new();
        for s in rest {
            match s {
                Stmt::Val { value, .. } | Stmt::Var { value, .. } | Stmt::Replace { value, .. } => mix_values(name, value, &mut out),
                Stmt::Expr(e) => mix_values(name, e, &mut out),
                _ => {}
            }
        }
        mix_values(name, block_tail, &mut out);
        self.local_mix = out;
    }

    /// The type of a local that holds a hidden parameter's record (or an array of them) and is later
    /// given the records `mix`: the join of the two, so the caller's record stays shared. `None` when
    /// the local only ever holds the parameter's own records.
    pub(crate) fn mixed_local_type(&self, ty: &Type, mix: &[Expr]) -> Option<Type> {
        let (id, array) = match ty {
            Type::TypeVar(id) => (*id, false),
            Type::Array(e) => match &**e {
                Type::TypeVar(id) => (*id, true),
                _ => return None,
            },
            _ => return None,
        };
        if !crate::compat::is_rigid_type_param(id) {
            return None;
        }
        let Some(Type::Object { fields, .. }) = crate::compat::record_bound(id) else { return None };
        let declared = Type::object_sealing(fields);
        let mut members: Vec<Type> = Vec::new();
        for e in mix {
            self.mix_members(e, id, &declared, &mut members);
        }
        if members.is_empty() {
            return None;
        }
        let mut all = vec![Type::TypeVar(id)];
        for m in members {
            if !all.contains(&m) {
                all.push(m);
            }
        }
        let joined = Type::flatten_union(all);
        Some(if array { Type::Array(Box::new(joined)) } else { joined })
    }

    fn mix_members(&self, e: &Expr, id: u32, declared: &Type, out: &mut Vec<Type>) {
        match tail(e) {
            Expr::Object(..) => out.push(declared.clone()),
            Expr::Ident(n, _) => match self.env.lookup(n).map(|i| &i.ty) {
                Some(Type::TypeVar(other)) if *other == id => {}
                Some(t @ Type::TypeVar(other)) if crate::compat::record_bound(*other).is_some() => out.push(t.clone()),
                Some(t @ (Type::Object { .. } | Type::Named(_))) => out.push(t.clone()),
                Some(_) => {}
                None => out.push(declared.clone()),
            },
            Expr::Call { func, .. } => {
                if let Expr::Ident(f, _) = &**func {
                    if let Some(Type::Function { ret, .. }) = self.env.lookup(f).map(|i| &i.ty) {
                        if matches!(&**ret, Type::Object { .. } | Type::Named(_)) {
                            out.push((**ret).clone());
                        }
                    }
                }
            }
            Expr::If { then_branch, else_branch, .. } => {
                self.mix_members(then_branch, id, declared, out);
                self.mix_members(else_branch, id, declared, out);
            }
            Expr::Match { arms, .. } => arms.iter().for_each(|a| self.mix_members(&a.body, id, declared, out)),
            _ => {}
        }
    }
}
