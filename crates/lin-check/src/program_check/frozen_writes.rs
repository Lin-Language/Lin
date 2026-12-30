//! Writes to values that are certainly frozen, reported at compile time.
//!
//! A value is certainly frozen when it is the result of `frozen(...)`, an element or field of such a
//! value, a binding of either, or the result of a function whose every result is one. A function
//! writes a parameter when every call of it that returns has done so: a write under `if`, in a
//! `match` arm or in a callback does not count. Anything that is only perhaps frozen is left to the
//! runtime.

use std::collections::{BTreeSet, HashMap, HashSet};

use lin_common::{Diagnostic, Span};
use lin_parse::ast::BinOp;

use crate::checker::thread_globals::{for_each_child, strip_coerce};
use crate::typed_ir::*;
use crate::types::Type;

use super::{ptr_of, Callee, Key, Prog};

/// The errors for writes to frozen values, each tagged with the module (`None` = the main module)
/// whose source the span belongs to.
pub fn check_frozen_writes(
    main: &TypedModule,
    imports: &std::collections::BTreeMap<String, TypedModule>,
    entry_key: &str,
) -> Vec<(Option<String>, Diagnostic)> {
    let calls_frozen = std::iter::once(main).chain(imports.values()).any(|m| {
        m.statements.iter().any(|s| {
            matches!(s, TypedStmt::Import { path, bindings, .. }
                if path == "std/async" && bindings.iter().any(|b| b.name == "frozen"))
        })
    });
    if !calls_frozen {
        return Vec::new();
    }
    let p = Prog::new(main, imports, entry_key);
    let mut c = Check {
        p: &p,
        writes: HashMap::new(),
        frozen: HashSet::new(),
        returns_frozen: HashSet::new(),
        sealed: Vec::new(),
        returns: Vec::new(),
        names: HashMap::new(),
        changed: true,
        report: false,
        errors: Vec::new(),
    };
    c.summarise();
    while c.changed {
        c.changed = false;
        c.walk_modules();
    }
    c.report = true;
    c.walk_modules();
    c.errors
}

struct Check<'p, 'a> {
    p: &'p Prog<'a>,
    /// The parameters each function writes, by position.
    writes: HashMap<usize, BTreeSet<usize>>,
    /// Bindings that are frozen wherever they are in scope.
    frozen: HashSet<Key>,
    returns_frozen: HashSet<usize>,
    /// Bindings frozen from here on, by a `frozen(...)` call earlier in an enclosing block.
    sealed: Vec<Key>,
    /// Per enclosing function, whether every `return` so far gave a frozen value.
    returns: Vec<(bool, &'a Type)>,
    names: HashMap<Key, &'a str>,
    changed: bool,
    report: bool,
    errors: Vec<(Option<String>, Diagnostic)>,
}

/// Whether a value of type `from` is used as one of type `to` as it is, whichever member of a union it
/// is. A record used as a narrower one, or a list of numbers as one of wider numbers, is a copy,
/// which can be written.
fn as_is(from: &Type, to: &Type) -> bool {
    if from == to {
        return true;
    }
    match (from, to) {
        (Type::TypeVar(_), _) | (_, Type::TypeVar(_)) => true,
        (Type::Array(a), Type::Array(b)) => as_is(a, b),
        (Type::Map { value: a, .. }, Type::Map { value: b, .. }) => as_is(a, b),
        (Type::FixedArray(a), Type::FixedArray(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| as_is(a, b)),
        (Type::Object { fields: a, .. }, Type::Object { fields: b, .. }) => {
            a.len() == b.len() && a.iter().all(|(k, a)| b.get(k).is_some_and(|b| as_is(a, b)))
        }
        (Type::Union(members), _) => members.iter().filter(|m| **m != Type::Null).all(|m| as_is(m, to)),
        (_, Type::Union(members)) => members.iter().any(|m| as_is(from, m)),
        _ => false,
    }
}

/// Which parameter each local of a function stands for, or is a part of.
type Aliases = HashMap<usize, usize>;

fn root_param(aliases: &Aliases, e: &TypedExpr) -> Option<usize> {
    super::base_slot(e).and_then(|s| aliases.get(&s).copied())
}

fn may_return(e: &TypedExpr) -> bool {
    match e {
        TypedExpr::Return { .. } => true,
        TypedExpr::Function { .. } => false,
        other => {
            let mut found = false;
            for_each_child(other, &mut |c| found |= may_return(c));
            found
        }
    }
}

impl<'p, 'a> Check<'p, 'a> {
    fn summarise(&mut self) {
        let p = self.p;
        loop {
            let mut changed = false;
            for (ptr, (m, f)) in &p.fn_info {
                let TypedExpr::Function { params, body, .. } = f else { continue };
                let mut aliases: Aliases = params.iter().enumerate().map(|(i, prm)| (prm.slot, i)).collect();
                let mut out = BTreeSet::new();
                self.written(*m, body, &mut aliases, &mut out);
                if self.writes.get(ptr).map_or(!out.is_empty(), |old| *old != out) {
                    self.writes.insert(*ptr, out);
                    changed = true;
                }
            }
            if !changed {
                return;
            }
        }
    }

    /// Collect into `out` the parameters `e` writes each time it is evaluated. False when control
    /// may have left the function, so that nothing after `e` is certain to run.
    fn written(&self, m: usize, e: &'a TypedExpr, aliases: &mut Aliases, out: &mut BTreeSet<usize>) -> bool {
        match e {
            TypedExpr::Function { .. } => true,
            TypedExpr::If { cond, .. } => self.written(m, cond, aliases, out) && !may_return(e),
            TypedExpr::Match { scrutinee, .. } => self.written(m, scrutinee, aliases, out) && !may_return(e),
            TypedExpr::BinaryOp { left, op: BinOp::And | BinOp::Or, .. } => {
                self.written(m, left, aliases, out) && !may_return(e)
            }
            TypedExpr::Block { stmts, expr, .. } => {
                for s in stmts {
                    let value = match s {
                        TypedStmt::Val { value, .. }
                        | TypedStmt::Var { value, .. }
                        | TypedStmt::Destructure { value, .. }
                        | TypedStmt::ArrayDestructure { value, .. }
                        | TypedStmt::Expr(value) => value,
                        TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => continue,
                    };
                    if !self.written(m, value, aliases, out) {
                        return false;
                    }
                    if let TypedStmt::Val { slot, value, ty, .. } = s {
                        if let Some(i) = root_param(aliases, value).filter(|_| as_is(&value.ty(), ty)) {
                            aliases.insert(*slot, i);
                        }
                    }
                }
                self.written(m, expr, aliases, out)
            }
            TypedExpr::Return { value, .. } => {
                self.written(m, value, aliases, out);
                false
            }
            other => {
                let mut on = true;
                for_each_child(other, &mut |c| on = on && self.written(m, c, aliases, out));
                if on {
                    for target in self.targets(m, other) {
                        out.extend(root_param(aliases, target));
                    }
                }
                on
            }
        }
    }

    /// The values `e` writes to, itself rather than in evaluating its parts.
    fn targets(&self, m: usize, e: &'a TypedExpr) -> Vec<&'a TypedExpr> {
        match e {
            TypedExpr::IndexSet { object, .. } => vec![object],
            TypedExpr::Call { func, args, partial: false, .. } => match self.resolve(m, func) {
                Callee::Intrinsic(name) => match name.as_str() {
                    "lin_push" | "lin_array_set" | "lin_object_set" | "lin_list_remove_at" | "lin_list_move_last" => {
                        args.first().into_iter().collect()
                    }
                    _ => Vec::new(),
                },
                Callee::Foreign(..) => Vec::new(),
                Callee::Fns(set) => match set.fns.iter().next() {
                    Some(f) if set.fns.len() == 1 && !set.unknown => {
                        let Some((_, TypedExpr::Function { params, .. })) = self.p.fn_info.get(f) else { return Vec::new() };
                        self.writes
                            .get(f)
                            .into_iter()
                            .flatten()
                            .filter_map(|i| Some((args.get(*i)?, params.get(*i)?)))
                            .filter(|(arg, prm)| as_is(&arg.ty(), &prm.ty))
                            .map(|(arg, _)| arg)
                            .collect()
                    }
                    _ => Vec::new(),
                },
            },
            _ => Vec::new(),
        }
    }

    /// [`super::Analysis::resolve`], with a function that only forwards to an intrinsic read as it.
    fn resolve(&self, m: usize, func: &TypedExpr) -> Callee {
        let analysis = super::Analysis::new(self.p);
        let callee = analysis.resolve(m, func);
        if let Callee::Fns(set) = &callee {
            if set.fns.len() == 1 && !set.unknown {
                if let Some((name, idx)) = set.fns.iter().next().and_then(|f| analysis.forwarding(*f)) {
                    if name == "lin_freeze" || idx.iter().enumerate().all(|(i, j)| i == *j) {
                        return Callee::Intrinsic(name);
                    }
                }
            }
        }
        callee
    }

    /// The function a call certainly calls.
    fn callee_fn(&self, m: usize, func: &TypedExpr) -> Option<usize> {
        match super::Analysis::new(self.p).resolve(m, func) {
            Callee::Fns(set) if set.fns.len() == 1 && !set.unknown => set.fns.iter().next().copied(),
            _ => None,
        }
    }

    fn is_bound_frozen(&self, m: usize, slot: usize) -> bool {
        let key = (m, slot);
        if self.frozen.contains(&key) || self.sealed.contains(&key) {
            return true;
        }
        let Some((Some(tm), _, name)) = self.p.mods[m].imports.get(&slot) else { return false };
        let slots = self.p.mods[*tm].by_name.get(name);
        slots.is_some_and(|s| !s.is_empty() && s.iter().all(|s| self.frozen.contains(&(*tm, *s))))
    }

    /// Whether `e` is certainly a frozen value.
    fn is_frozen(&self, m: usize, e: &TypedExpr) -> bool {
        match e {
            TypedExpr::LocalGet { slot, .. } => self.is_bound_frozen(m, *slot),
            TypedExpr::Index { object, .. } | TypedExpr::FieldGet { object, .. } => self.is_frozen(m, object),
            TypedExpr::Coerce { expr, from, to, .. } => as_is(from, to) && self.is_frozen(m, expr),
            TypedExpr::If { then_br, else_br, .. } => self.is_frozen(m, then_br) && self.is_frozen(m, else_br),
            TypedExpr::Match { arms, .. } => !arms.is_empty() && arms.iter().all(|a| self.is_frozen(m, &a.body)),
            TypedExpr::Block { expr, .. } => self.is_frozen(m, expr),
            TypedExpr::Call { func, partial: false, .. } => match self.resolve(m, func) {
                Callee::Intrinsic(name) => name == "lin_freeze",
                _ => self.callee_fn(m, func).is_some_and(|f| self.returns_frozen.contains(&f)),
            },
            _ => false,
        }
    }

    fn bind(&mut self, m: usize, slot: usize) {
        self.changed |= self.frozen.insert((m, slot));
    }

    fn walk_modules(&mut self) {
        let p = self.p;
        for (m, info) in p.mods.iter().enumerate() {
            self.sealed.clear();
            for s in &info.module.statements {
                self.walk_stmt(m, s);
            }
        }
    }

    fn walk_stmt(&mut self, m: usize, s: &'a TypedStmt) {
        match s {
            TypedStmt::Val { slot, name, value, ty, .. } => {
                if let Some(n) = name {
                    self.names.insert((m, *slot), n);
                }
                self.walk(m, value);
                if self.is_frozen(m, value) && as_is(&value.ty(), ty) {
                    self.bind(m, *slot);
                }
            }
            TypedStmt::Var { value, .. } => self.walk(m, value),
            TypedStmt::Destructure { obj_slot, value, fields, .. } => {
                self.walk(m, value);
                if self.is_frozen(m, value) {
                    self.bind(m, *obj_slot);
                    for (name, slot, _) in fields {
                        self.names.insert((m, *slot), name);
                        self.bind(m, *slot);
                    }
                }
            }
            TypedStmt::ArrayDestructure { arr_slot, value, elements, .. } => {
                self.walk(m, value);
                if self.is_frozen(m, value) {
                    self.bind(m, *arr_slot);
                    for (_, slot, _) in elements {
                        self.bind(m, *slot);
                    }
                }
            }
            TypedStmt::Expr(e) => self.walk(m, e),
            TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => {}
        }
        self.seal_argument(m, s);
    }

    /// `frozen(x)` seals `x` itself, so later statements of the block find it frozen.
    fn seal_argument(&mut self, m: usize, s: &'a TypedStmt) {
        let (TypedStmt::Val { value, .. } | TypedStmt::Var { value, .. } | TypedStmt::Expr(value)) = s else { return };
        let TypedExpr::Call { func, args, partial: false, .. } = strip_coerce(value) else { return };
        if !matches!(self.resolve(m, func), Callee::Intrinsic(name) if name == "lin_freeze") {
            return;
        }
        if let Some(TypedExpr::LocalGet { slot, .. }) = args.first() {
            let is_var = self.p.mods[m].tops.get(slot).is_some_and(|t| t.is_var);
            if !is_var && self.names.contains_key(&(m, *slot)) {
                self.sealed.push((m, *slot));
            }
        }
    }

    fn bind_pattern(&mut self, m: usize, pat: &'a TypedPattern) {
        match pat {
            TypedPattern::Binding(slot, ..) => self.bind(m, *slot),
            TypedPattern::Object { fields, .. } => {
                for slot in fields.iter().filter_map(|f| f.binding_slot) {
                    self.bind(m, slot);
                }
            }
            TypedPattern::Array { elements, .. } => {
                for e in elements {
                    self.bind_pattern(m, e);
                }
            }
            TypedPattern::Literal(_) | TypedPattern::TypeCheck(..) | TypedPattern::TypeCheckDeep(..) | TypedPattern::Wildcard(_) => {}
        }
    }

    fn walk(&mut self, m: usize, e: &'a TypedExpr) {
        match e {
            TypedExpr::Block { stmts, expr, .. } => {
                let mark = self.sealed.len();
                for s in stmts {
                    self.walk_stmt(m, s);
                }
                self.walk(m, expr);
                self.sealed.truncate(mark);
            }
            TypedExpr::Function { body, params, ret_type, .. } => {
                for prm in params {
                    self.names.insert((m, prm.slot), &prm.name);
                    if let Some(d) = &prm.default {
                        self.walk(m, d);
                    }
                }
                self.returns.push((true, ret_type));
                self.walk(m, body);
                let every = self.returns.pop().is_some_and(|(every, _)| every);
                // A body that ends in `return` has no value of its own.
                let tail = match strip_coerce(body) {
                    TypedExpr::Block { expr, .. } => matches!(strip_coerce(expr), TypedExpr::Return { .. }),
                    other => matches!(other, TypedExpr::Return { .. }),
                };
                if every && (tail || (self.is_frozen(m, body) && as_is(&body.ty(), ret_type))) {
                    self.changed |= self.returns_frozen.insert(ptr_of(e));
                }
            }
            TypedExpr::Return { value, .. } => {
                self.walk(m, value);
                let frozen = self.is_frozen(m, value);
                if let Some((every, ret_type)) = self.returns.last_mut() {
                    *every &= frozen && as_is(&value.ty(), ret_type);
                }
            }
            TypedExpr::Match { scrutinee, arms, .. } => {
                self.walk(m, scrutinee);
                let frozen = self.is_frozen(m, scrutinee);
                for arm in arms {
                    if let TypedMatchPattern::Is(p) | TypedMatchPattern::Has(p) = &arm.pattern {
                        if frozen {
                            self.bind_pattern(m, p);
                        }
                    }
                    if let Some(g) = &arm.guard {
                        self.walk(m, g);
                    }
                    self.walk(m, &arm.body);
                }
            }
            other => {
                for_each_child(other, &mut |c| self.walk(m, c));
                if self.report {
                    self.check_write(m, other);
                }
            }
        }
    }

    fn check_write(&mut self, m: usize, e: &'a TypedExpr) {
        let span: Span = match e {
            TypedExpr::IndexSet { span, .. } | TypedExpr::Call { span, .. } => *span,
            _ => return,
        };
        let Some(target) = self.targets(m, e).into_iter().find(|t| self.is_frozen(m, t)) else { return };
        if self.p.mods[m].key.is_some_and(|k| k.starts_with("std/")) {
            return;
        }
        let what = match super::base_slot(target).and_then(|s| self.names.get(&(m, s))) {
            Some(name) => format!("`{name}`"),
            None => "this value".to_string(),
        };
        let d = Diagnostic::error(span, format!("cannot write to {what}: it is frozen, and this write would fail"))
            .with_help("`frozen(...)` makes a value and everything in it read-only. Write to a copy instead (`deepClone(value)` from std/object; `[...list]` and `{ ...value }` copy only the list or record itself), or make the change before freezing".to_string());
        self.errors.push((self.p.mods[m].key.map(str::to_string), d));
    }
}
