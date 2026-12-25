//! Safety of passing an array or map as a looser view of itself.
//!
//! An array shares its storage with every alias, so a `String[]` passed where a
//! `(Int32 | String)[]` is expected can be written through the looser type: the write puts an
//! `Int32` into the caller's `String[]`. The checker therefore accepts such a view only as a call
//! argument (`compat::ViewAllowance`); this pass then looks at what the callee does with it:
//!
//! - a library function is looked up in `stdlib_effects` (by module and name): one that only reads the
//!   argument is fine, one that writes or keeps it is not, and one that is not listed is treated as
//!   one that may write;
//! - a function whose body is known is judged by `anon_safety` at the caller's type: it must not
//!   write an element, pass the array to something that writes, or keep or return it;
//! - a function that cannot be looked into (a function-typed parameter, a record field) is refused,
//!   because it might write.
//!
//! A fresh array literal is never aliased and is always accepted.

use crate::anon_safety::{is_flowed, written, unfolded, may_hold_wider, container_pair, conversion_copies, judge, judge_copy, judge_layout, module_copy_writes, record_is_exact, set_decls, is_narrowing, judge_nested_copies, NestedLoss, view_is_exact, stored_as_sum, Callee, CopyUse, Reject, RejectReason, Verdict};
use lin_check::typed_ir::{TypedExpr, TypedModule, TypedParam, TypedStmt, TypedStringPart};
use lin_check::types::Type;
use lin_common::Diagnostic;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

const MAIN: &str = "";

#[derive(Default)]
struct ModIndex<'a> {
    fns: HashMap<usize, &'a TypedExpr>,
    /// What each other `val` was bound to, which may name a function (`trace`).
    vals: HashMap<usize, &'a TypedExpr>,
    aliases: HashMap<usize, usize>,
    imports: HashMap<usize, (String, String)>,
    names: HashMap<usize, String>,
    /// The type each slot was declared with, which a narrowed read of it is converted from.
    decl: HashMap<usize, Type>,
    /// Whether some read of a slot has a type other than the one the slot was declared with.
    narrowed: bool,
    /// Whether some call hands an argument of one record type to a parameter of another.
    converting_call: bool,
    /// The slots of the module's own top-level values and imports.
    toplevel: HashSet<usize>,
}

fn index_pattern(p: &lin_check::typed_ir::TypedPattern, ix: &mut ModIndex<'_>) {
    use lin_check::typed_ir::TypedPattern as P;
    match p {
        P::Binding(slot, ty, _) => {
            ix.decl.insert(*slot, ty.clone());
        }
        P::Object { fields, .. } => {
            for f in fields {
                if let Some(s) = f.binding_slot {
                    ix.decl.insert(s, f.ty.clone());
                }
                if let Some(t) = &f.type_test {
                    index_pattern(t, ix);
                }
            }
        }
        P::Array { elements, .. } => elements.iter().for_each(|e| index_pattern(e, ix)),
        _ => {}
    }
}

fn index_expr<'a>(e: &'a TypedExpr, ix: &mut ModIndex<'a>) {
    if let TypedExpr::LocalGet { slot, ty, .. } = e {
        if ix.decl.get(slot).is_some_and(|d| d != ty) {
            ix.narrowed = true;
        }
    }
    if let TypedExpr::IndexSet { obj_ty, .. } = e {
        ix.converting_call |= crate::anon_safety::is_choice(obj_ty);
    }
    if let TypedExpr::Call { func, args, .. } = e {
        if !ix.converting_call {
            if let Type::Function { params, .. } = &*func.ty_ref() {
                let aggregate = |t: &Type| matches!(t, Type::Object { .. } | Type::Named(_) | Type::Union(_));
                ix.converting_call = args.iter().zip(params).any(|(a, p)| aggregate(p) && !p.contains_type_var() && *a.ty_ref() != *p);
            }
        }
    }
    if let TypedExpr::Function { params, .. } = e {
        for p in params {
            ix.names.insert(p.slot, p.name.clone());
            ix.decl.insert(p.slot, p.ty.clone());
        }
    }
    if let TypedExpr::Match { arms, .. } = e {
        for arm in arms {
            if let lin_check::typed_ir::TypedMatchPattern::Is(p) | lin_check::typed_ir::TypedMatchPattern::Has(p) = &arm.pattern {
                index_pattern(p, ix);
            }
        }
    }
    if let TypedExpr::Block { stmts, expr, .. } = e {
        for s in stmts {
            index_stmt(s, ix);
        }
        index_expr(expr, ix);
        return;
    }
    for_each_child(e, &mut |c| index_expr(c, ix));
}

fn index_stmt<'a>(s: &'a TypedStmt, ix: &mut ModIndex<'a>) {
    match s {
        TypedStmt::Val { slot, name, value, ty, .. } | TypedStmt::Var { slot, name, value, ty, .. } => {
            ix.decl.insert(*slot, ty.clone());
            if let Some(n) = name {
                ix.names.insert(*slot, n.clone());
            }
            match value {
                TypedExpr::Function { .. } => {
                    ix.fns.insert(*slot, value);
                }
                TypedExpr::LocalGet { slot: other, .. } if matches!(s, TypedStmt::Val { .. }) => {
                    ix.aliases.insert(*slot, *other);
                }
                _ if matches!(s, TypedStmt::Val { .. }) => {
                    ix.vals.insert(*slot, value);
                }
                _ => {}
            }
            index_expr(value, ix);
        }
        TypedStmt::Import { path, bindings, .. } => {
            for b in bindings {
                ix.imports.insert(b.slot, (path.clone(), b.name.clone()));
                ix.names.insert(b.slot, b.name.clone());
            }
        }
        TypedStmt::Destructure { value, fields, .. } => {
            for (n, slot, t) in fields {
                ix.names.insert(*slot, n.clone());
                ix.decl.insert(*slot, t.clone());
            }
            index_expr(value, ix);
        }
        TypedStmt::ArrayDestructure { value, .. } => index_expr(value, ix),
        TypedStmt::Expr(e) => index_expr(e, ix),
        TypedStmt::ForeignImport { .. } => {}
    }
}

/// Every direct child expression of `expr`, including statement values and branch bodies.
pub(crate) fn for_each_child<'a>(expr: &'a TypedExpr, f: &mut dyn FnMut(&'a TypedExpr)) {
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
        TypedExpr::If { cond, then_br, else_br, .. } => {
            f(cond);
            f(then_br);
            f(else_br);
        }
        TypedExpr::FromJson { value, .. } => f(value),
        TypedExpr::Match { scrutinee, arms, .. } => {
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
                    TypedStmt::Val { value, .. } | TypedStmt::Var { value, .. } => f(value),
                    TypedStmt::Destructure { value, .. } | TypedStmt::ArrayDestructure { value, .. } => f(value),
                    TypedStmt::Expr(e) => f(e),
                    _ => {}
                }
            }
            f(expr);
        }
        TypedExpr::Function { params, body, .. } => {
            for p in params {
                if let Some(d) = &p.default {
                    f(d);
                }
            }
            f(body);
        }
        TypedExpr::MakeObject { fields, spreads, computed_fields, .. } => {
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
        TypedExpr::MakeArray { elements, spreads, .. } => {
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
        TypedExpr::IndexSet { object, key, value, .. } => {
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
        _ => {}
    }
}

enum Res<'a> {
    /// A library function: module path and name.
    Std(String, String),
    /// A function whose body is known, in the module with this key. A partial application has its
    /// first `bound` parameters already given.
    Def { name: String, func: &'a TypedExpr, module: String, bound: usize },
    Unknown,
}

mod tuple_args;

struct Pass<'a> {
    main: &'a TypedModule,
    imports: &'a std::collections::BTreeMap<String, TypedModule>,
    index: RefCell<HashMap<String, Rc<ModIndex<'a>>>>,
    depth: Cell<usize>,
    copy_visiting: RefCell<HashSet<(usize, usize)>>,
    current_call: RefCell<Option<&'a TypedExpr>>,
    fn_cache: RefCell<HashMap<usize, Rc<TypedExpr>>>,
    /// The dynamic arguments that must be checked against the element type they are stored as.
    checks: RefCell<Vec<RuntimeCheck>>,
    call_copies: RefCell<Vec<Type>>,
    /// Functions built to analyse a converted parameter, kept alive because visits are keyed by address.
    rewritten: RefCell<Vec<Rc<TypedExpr>>>,
}

impl<'a> Pass<'a> {
    fn module(&self, key: &str) -> Option<&'a TypedModule> {
        if key == MAIN { Some(self.main) } else { self.imports.get(key) }
    }

    /// The body of a `type` without parameters, from this module or one it imports.
    fn decl_body(&self, name: &str) -> Option<Type> {
        std::iter::once(self.main)
            .chain(self.imports.values())
            .flat_map(|m| &m.decls)
            .find(|(n, params, _)| n == name && params.is_empty())
            .map(|(_, _, body)| body.clone())
    }

    /// The named types `t` reaches, with their bodies.
    fn collect_decls(&self, t: &Type, out: &mut Vec<(String, Type)>) {
        match t {
            Type::Named(n) if !out.iter().any(|(seen, _)| seen == n) => {
                if let Some(body) = self.decl_body(n) {
                    out.push((n.clone(), body.clone()));
                    self.collect_decls(&body, out);
                }
            }
            Type::Array(e) => self.collect_decls(e, out),
            Type::Map { value, .. } => self.collect_decls(value, out),
            Type::FixedArray(es) | Type::Union(es) => es.iter().for_each(|e| self.collect_decls(e, out)),
            Type::Object { fields, .. } => fields.values().for_each(|f| self.collect_decls(f, out)),
            _ => {}
        }
    }

    fn shared_fn(&self, f: &TypedExpr) -> Rc<TypedExpr> {
        self.fn_cache.borrow_mut().entry(f as *const TypedExpr as usize).or_insert_with(|| Rc::new(f.clone())).clone()
    }

    fn index_of(&self, key: &str) -> Rc<ModIndex<'a>> {
        if let Some(ix) = self.index.borrow().get(key) {
            return ix.clone();
        }
        let mut ix = ModIndex::default();
        if let Some(m) = self.module(key) {
            for s in &m.statements {
                index_stmt(s, &mut ix);
                match s {
                    TypedStmt::Val { slot, .. } | TypedStmt::Var { slot, .. } => {
                        ix.toplevel.insert(*slot);
                    }
                    TypedStmt::Import { bindings, .. } => ix.toplevel.extend(bindings.iter().map(|b| b.slot)),
                    _ => {}
                }
            }
        }
        let ix = Rc::new(ix);
        self.index.borrow_mut().insert(key.to_string(), ix.clone());
        ix
    }

    /// The function `func` is certain to be, from this module or one it imports.
    fn resolve(&self, key: &str, func: &TypedExpr) -> Res<'a> {
        let TypedExpr::LocalGet { slot, ty, .. } = func else { return self.trace(key, func, 0) };
        let ix = self.index_of(key);
        let mut slot = *slot;
        let mut hops = 0;
        while let Some(next) = ix.aliases.get(&slot) {
            slot = *next;
            hops += 1;
            if hops > 8 {
                return Res::Unknown;
            }
        }
        if let Some(f) = ix.fns.get(&slot) {
            let name = ix.names.get(&slot).cloned().unwrap_or_default();
            return Res::Def { name, func: f, module: key.to_string(), bound: 0 };
        }
        if let Some(value) = ix.vals.get(&slot) {
            return self.named(self.trace(key, value, hops), ix.names.get(&slot));
        }
        let Some((path, name)) = ix.imports.get(&slot) else { return Res::Unknown };
        if path.starts_with("std/") {
            return Res::Std(path.clone(), name.clone());
        }
        if let Some(f) = self.export_def(path, name, ty) {
            return Res::Def { name: name.clone(), func: f, module: path.clone(), bound: 0 };
        }
        let exported = self.imports.get(path).and_then(|m| {
            m.statements.iter().find_map(|s| match s {
                TypedStmt::Val { name: Some(n), value, .. } if n == name => Some(value),
                _ => None,
            })
        });
        match exported {
            Some(value) => self.named(self.trace(path, value, hops), Some(name)),
            None => Res::Unknown,
        }
    }

    fn named(&self, mut res: Res<'a>, name: Option<&String>) -> Res<'a> {
        if let (Res::Def { name: n, .. }, Some(name)) = (&mut res, name) {
            n.clone_from(name);
        }
        res
    }

    /// The function the value `e` is, where only one can be: a partial application of a known
    /// function, or what a known function always returns. A value read out of a record or list, a
    /// `var`, or a choice of functions is not traced.
    fn trace(&self, key: &str, e: &TypedExpr, depth: usize) -> Res<'a> {
        if depth > 8 {
            return Res::Unknown;
        }
        match e {
            TypedExpr::LocalGet { .. } => self.resolve_at(key, e, depth + 1),
            TypedExpr::Coerce { expr, .. } => self.trace(key, expr, depth + 1),
            TypedExpr::Block { stmts, expr, .. } if stmts.is_empty() => self.trace(key, expr, depth + 1),
            TypedExpr::Call { func, args, partial: true, .. } => match self.trace(key, func, depth + 1) {
                Res::Def { name, func, module, bound } => Res::Def { name, func, module, bound: bound + args.len() },
                _ => Res::Unknown,
            },
            TypedExpr::Call { func, partial: false, .. } => match self.trace(key, func, depth + 1) {
                Res::Def { func: TypedExpr::Function { body, .. }, module, bound: 0, .. } => {
                    let mut results = Vec::new();
                    returns_of(body, &mut |r| results.push(r));
                    if !matches!(tail_of(body), TypedExpr::Return { .. }) {
                        results.push(tail_of(body));
                    }
                    let [result] = results.as_slice() else { return Res::Unknown };
                    // Only a name of the callee's own module: its locals are not indexed by value here.
                    match result {
                        TypedExpr::LocalGet { slot, .. } if self.index_of(&module).fns.contains_key(slot) => self.trace(&module, result, depth + 1),
                        TypedExpr::Coerce { expr, .. } if matches!(&**expr, TypedExpr::LocalGet { slot, .. } if self.index_of(&module).fns.contains_key(slot)) => {
                            self.trace(&module, expr, depth + 1)
                        }
                        _ => Res::Unknown,
                    }
                }
                _ => Res::Unknown,
            },
            _ => Res::Unknown,
        }
    }

    fn resolve_at(&self, key: &str, e: &TypedExpr, depth: usize) -> Res<'a> {
        if depth > 8 {
            return Res::Unknown;
        }
        self.resolve(key, e)
    }

    fn export_def(&self, path: &str, name: &str, ty: &Type) -> Option<&'a TypedExpr> {
        let m = self.imports.get(path)?;
        let mut found: Vec<&'a TypedExpr> = m
            .statements
            .iter()
            .filter_map(|s| match s {
                TypedStmt::Val { name: Some(n), value: v @ TypedExpr::Function { .. }, .. } if n == name => Some(v),
                _ => None,
            })
            .collect();
        if found.len() > 1 {
            found.retain(|f| same_without_lambda_sets(&f.ty_ref(), ty));
        }
        match found.as_slice() {
            [f] => Some(f),
            _ => None,
        }
    }

    /// What `func` does with a copy (typed `declared`, of a caller's `caller`) passed as its `idx`th argument.
    fn copy_use(&self, key: &str, func: &TypedExpr, idx: usize, declared: &Type, caller: &Type) -> Option<CopyUse> {
        if let literal @ TypedExpr::Function { .. } = strip_coerce(func) {
            return self.copy_use_def(key, literal, idx, declared, caller);
        }
        match self.resolve(key, func) {
            Res::Std(path, name) => match crate::stdlib_effects::lookup(&path, &name) {
                Some((writes, keeps)) => Some(CopyUse {
                    write: writes.contains(&idx).then(|| Reject {
                        param: String::new(),
                        reason: RejectReason::WriteToCopy { path: String::new(), declared: declared.clone(), caller: caller.clone() },
                        span: func.span(),
                    }),
                    kept: keeps.contains(&idx),
                    ..CopyUse::default()
                }),
                None => {
                    let def = self.export_def(&path, &name, &func.ty_ref())?;
                    self.copy_use_def(&path, def, idx, declared, caller)
                }
            },
            Res::Def { func: def, module, bound, .. } => self.copy_use_def(&module, def, idx + bound, declared, caller),
            Res::Unknown => None,
        }
    }

    fn copy_use_def(&self, module: &str, def: &TypedExpr, idx: usize, declared: &Type, caller: &Type) -> Option<CopyUse> {
        let TypedExpr::Function { params, body, .. } = def else { return None };
        let id = (def as *const TypedExpr as usize, idx);
        if self.copy_visiting.borrow().len() >= 12 {
            return None;
        }
        if !self.copy_visiting.borrow_mut().insert(id) {
            return Some(CopyUse::default());
        }
        let classify = |f: &TypedExpr| self.classify(module, f);
        let anon_fn = |f: &TypedExpr| match self.resolve(module, f) {
            Res::Def { func, bound: 0, .. } => Some(self.shared_fn(func)),
            _ => None,
        };
        let sub = |f: &TypedExpr, i: usize, r: &Type| self.judge_call(module, f, i, r);
        let copy_sub = |f: &TypedExpr, i: usize, d: &Type, c: &Type| self.copy_use(module, f, i, d, c);
        let u = judge_copy(params, body, idx, declared, caller, &classify, &anon_fn, &sub, &copy_sub);
        self.copy_visiting.borrow_mut().remove(&id);
        Some(u)
    }

    /// The lost write of `func` when its inline record parameter at `idx` holds a record typed `caller`.
    fn layout_use(&self, key: &str, func: &TypedExpr, idx: usize, caller: &Type) -> Option<Reject> {
        let Res::Def { func: def, module, bound, .. } = self.resolve(key, func) else { return None };
        let TypedExpr::Function { params, body, .. } = def else { return None };
        let idx = idx + bound;
        let id = (def as *const TypedExpr as usize, idx + 1000);
        if self.copy_visiting.borrow().len() >= 12 || !self.copy_visiting.borrow_mut().insert(id) {
            return None;
        }
        let module = module.as_str();
        let classify = |f: &TypedExpr| self.classify(module, f);
        let anon_fn = |f: &TypedExpr| match self.resolve(module, f) {
            Res::Def { func, bound: 0, .. } => Some(self.shared_fn(func)),
            _ => None,
        };
        let sub = |f: &TypedExpr, i: usize, r: &Type| self.judge_call(module, f, i, r);
        let copy_sub = |f: &TypedExpr, i: usize, d: &Type, c: &Type| self.copy_use(module, f, i, d, c);
        let layout_sub = |f: &TypedExpr, i: usize, c: &Type| self.layout_use(module, f, i, c);
        let r = judge_layout(params, body, idx, caller, &classify, &anon_fn, &sub, &copy_sub, &layout_sub);
        self.copy_visiting.borrow_mut().remove(&id);
        r
    }

    /// The name a diagnostic gives the function a call resolves to.
    fn callee_name(&self, key: &str, func: &TypedExpr) -> String {
        match self.resolve(key, func) {
            Res::Def { name, .. } | Res::Std(_, name) => format!("'{}'", name),
            Res::Unknown => "this function".to_string(),
        }
    }

    /// Whether the function a call resolves to declares an inline record at `idx`, which shares the
    /// caller's record whatever the type of the function value it was reached through.
    fn takes_caller_record(&self, key: &str, func: &TypedExpr, idx: usize) -> bool {
        match self.resolve(key, func) {
            Res::Def { func: TypedExpr::Function { params, .. }, bound, .. } => {
                params.get(idx + bound).is_some_and(|p| lin_check::compat::record_bound_of(&p.ty).is_some())
            }
            _ => false,
        }
    }

    /// A record handed to an inline record parameter is shared, but the function may hand it on to
    /// one that takes a copy and writes it.
    fn check_layout_arg(&self, key: &str, ix: &ModIndex<'a>, func: &TypedExpr, idx: usize, arg: &TypedExpr, param: &Type, out: &mut Vec<Diagnostic>) {
        if lin_check::compat::record_bound_of(param).is_none() && !self.takes_caller_record(key, func, idx) {
            return;
        }
        let caller = arg.ty_ref();
        if caller.contains_type_var() || !matches!(*caller, Type::Object { .. }) {
            return;
        }
        self.copy_visiting.borrow_mut().clear();
        let Some(r) = self.layout_use(key, func, idx, &caller) else { return };
        let RejectReason::WriteToCopy { declared, .. } = &r.reason else { return };
        let inner = strip_coerce(arg);
        let who = value_name(ix, inner);
        let callee = self.callee_name(key, func);
        self.push_layout_error(&r, who, callee, &caller, inner.span(), out);
    }

    fn push_layout_error(&self, r: &Reject, who: String, callee: String, caller: &Type, span: lin_common::Span, out: &mut Vec<Diagnostic>) {
        let RejectReason::WriteToCopy { declared, path, .. } = &r.reason else { return };
        let may = is_flowed(path);
        let (writes, reaches) = if may { ("may write", "may not reach") } else { ("writes", "would not reach") };
        out.push(
            lost_write(
                span,
                may,
                format!(
                    "{who} is a {caller}, but {callee} hands its parameter `{p}` on to a function that takes a `{declared}`, which holds exactly its own fields, so that function gets a copy; it {writes} through the copy, and that write {reaches} {who}",
                    p = r.param
                ),
            )
            .with_help(format!("declare that function's parameter with an inline record type (`{}`), which shares the caller's record", inline_type(declared))),
        );
    }

    /// Writes through a converted copy of a narrowed value (`match a is Named => val v = a; v["name"] = ..`
    /// where `a` is an `AnyVal` or a union with several records that can match).
    fn check_narrowed_copies(&self, key: &str, out: &mut Vec<Diagnostic>) {
        let Some(m) = self.module(key) else { return };
        let ix = self.index_of(key);
        let returning_copy = ix.fns.values().any(|f| self.returned_copy(key, f).is_some())
            || !ix.imports.is_empty()
            || ix.fns.values().any(|f| takes_record(f));
        if !ix.narrowed && !ix.converting_call && !returning_copy {
            return;
        }
        let returned_copy = |f: &TypedExpr, args: &[TypedExpr]| match self.resolve(key, f) {
            Res::Def { func, module, bound: 0, .. } => self.returned_copy(&module, func).or_else(|| {
                let args: Vec<Type> = args.iter().map(|a| strip_coerce(a).ty()).collect();
                self.returned_part(&module, func, &args, 0).filter(|(d, n)| is_narrowing(n, d))
            }),
            _ => None,
        };
        let classify = |f: &TypedExpr| self.classify(key, f);
        let anon_fn = |f: &TypedExpr| match self.resolve(key, f) {
            Res::Def { func, bound: 0, .. } => Some(self.shared_fn(func)),
            _ => None,
        };
        let sub = |f: &TypedExpr, i: usize, r: &Type| self.judge_call(key, f, i, r);
        let copy_sub = |f: &TypedExpr, i: usize, d: &Type, c: &Type| {
            self.copy_visiting.borrow_mut().clear();
            self.copy_use(key, f, i, d, c)
        };
        let shares = |f: &TypedExpr, i: usize| self.takes_caller_record(key, f, i);
        let seen: HashSet<u32> = out.iter().map(|d| d.span.start).collect();
        for r in module_copy_writes(&m.statements, &ix.decl, &classify, &anon_fn, &sub, &copy_sub, &shares, &returned_copy) {
            let RejectReason::WriteToCopy { declared, caller, path } = &r.reason else { continue };
            if seen.contains(&r.span.start) {
                continue;
            }
            let flowed = is_flowed(path);
            let may = flowed || may_hold_wider(caller, declared);
            let returned = path.starts_with(crate::anon_safety::RETURNED_COPY);
            let choice = crate::anon_safety::is_choice(declared);
            let message = match (may, returned) {
                _ if flowed => format!("this write may go to a copy: the value came through a call that was given a {caller} narrowed to `{declared}`, which holds exactly its own fields, so it may be a copy of it"),
                (false, false) if choice => format!("this writes to a copy: putting a {caller} into a `{declared}` copies it, so the write would not reach the original value"),
                (true, true) => format!("this write may go to a copy: the function returns a {caller} as its declared `{declared}`, which holds exactly its own fields, so the result is a copy unless the function built it as exactly that type"),
                (false, true) => format!("this writes to a copy: the function returns a {caller} that it converts to its declared `{declared}` (which holds exactly its own fields), so the write would not reach the {caller}"),
                (true, false) => format!("this write may go to a copy: the value is a {caller} narrowed to `{declared}`, which holds exactly its own fields, so it is a copy unless the value was built as exactly that type"),
                (false, false) => format!("this writes to a copy: the value is a {caller} that was converted to a `{declared}` (which holds exactly its own fields), so the write would not reach the original value"),
            };
            let help = if choice {
                "put a copy of your own into the union (`{ ...value }`), or give the union a member that types the value's fields as they are, which shares it".to_string()
            } else if returned {
                format!("declare the function's return type as `{caller}` so it returns the record itself, or have the function build its own copy of it (`{{ ...value }}`)")
            } else {
                format!("write through the name that was tested (`name[\"field\"] = ..` changes the original), or work on a copy of your own (`val copy = {{ ...value }}`)")
            };
            out.push(lost_write(r.span, may, message).with_help(help));
        }
    }

    /// The record type `def` returns and the type of the nested record of a record parameter it
    /// converts to it, when its arguments are typed `args`: the caller then gets a copy.
    fn returned_part(&self, key: &str, def: &TypedExpr, args: &[Type], depth: usize) -> Option<(Type, Type)> {
        let TypedExpr::Function { params, body, ret_type, .. } = def else { return None };
        let mut env: HashMap<usize, Type> = HashMap::new();
        let mut whole: HashSet<usize> = HashSet::new();
        for (p, a) in params.iter().zip(args) {
            if lin_check::compat::record_bound_of(&p.ty).is_some() && matches!(unfolded(a), Type::Object { .. }) {
                env.insert(p.slot, a.clone());
                whole.insert(p.slot);
            }
        }
        if whole.is_empty() || depth > 3 {
            return None;
        }
        self.bind_parts(key, body, &mut env, &mut whole, depth);
        let mut found: Option<(Type, Type)> = None;
        let mut judge = |leaf: &TypedExpr| {
            let inner = strip_coerce(leaf);
            if found.is_some() || matches!(inner, TypedExpr::LocalGet { slot, .. } if whole.contains(slot)) {
                return;
            }
            let Some(natural) = self.part_type(key, inner, &env, depth) else { return };
            let declared = if matches!(unfolded(ret_type), Type::Object { .. }) { ret_type.clone() } else { leaf.ty() };
            if is_narrowing(&natural, &declared) {
                found = Some((declared, natural));
            }
        };
        leaves_of(body, &mut judge);
        returns_of(body, &mut |r| leaves_of(r, &mut judge));
        found
    }

    fn bind_parts(&self, key: &str, e: &TypedExpr, env: &mut HashMap<usize, Type>, whole: &mut HashSet<usize>, depth: usize) {
        if let TypedExpr::Block { stmts, .. } = e {
            for s in stmts {
                if let TypedStmt::Val { slot, value, annotated: false, .. } | TypedStmt::Var { slot, value, .. } = s {
                    if matches!(strip_coerce(value), TypedExpr::LocalGet { slot: s, .. } if whole.contains(s)) {
                        whole.insert(*slot);
                    }
                    if let Some(t) = self.part_type(key, value, env, depth) {
                        env.insert(*slot, t);
                    }
                }
            }
        }
        if !matches!(e, TypedExpr::Function { .. }) {
            for_each_child(e, &mut |c| self.bind_parts(key, c, env, whole, depth));
        }
    }

    /// The type of the caller's record that `e` evaluates to, when it is a parameter or a part of one.
    fn part_type(&self, key: &str, e: &TypedExpr, env: &HashMap<usize, Type>, depth: usize) -> Option<Type> {
        let field = |object: &TypedExpr, name: &str| match unfolded(&self.part_type(key, object, env, depth)?) {
            Type::Object { fields, .. } => fields.get(name).cloned(),
            _ => None,
        };
        match e {
            TypedExpr::LocalGet { slot, .. } => env.get(slot).cloned(),
            TypedExpr::Coerce { expr, .. } => self.part_type(key, expr, env, depth),
            TypedExpr::FieldGet { object, field: f, .. } => field(object, f),
            TypedExpr::Index { object, key: k, .. } => match strip_coerce(k) {
                TypedExpr::StringLit(k, ..) => field(object, k),
                _ => None,
            },
            TypedExpr::Block { expr, .. } => self.part_type(key, expr, env, depth),
            TypedExpr::If { then_br, else_br, .. } => {
                self.part_type(key, then_br, env, depth).or_else(|| self.part_type(key, else_br, env, depth))
            }
            TypedExpr::Match { arms, .. } => arms.iter().find_map(|a| self.part_type(key, &a.body, env, depth)),
            TypedExpr::Call { func, args, .. } => {
                let Res::Def { func: def, module, bound: 0, .. } = self.resolve(key, func) else { return None };
                let TypedExpr::Function { params, .. } = def else { return None };
                let types: Vec<Type> = args.iter().map(|a| self.part_type(key, a, env, depth).unwrap_or_else(|| strip_coerce(a).ty())).collect();
                // A record parameter handed back is the argument itself; a part of it is a copy.
                self.returned_part(&module, def, &types, depth + 1).map(|(_, n)| n).or_else(|| {
                    let TypedExpr::Function { body, .. } = def else { return None };
                    let TypedExpr::LocalGet { slot, .. } = strip_coerce(body) else { return None };
                    params.iter().position(|p| p.slot == *slot).and_then(|i| types.get(i).cloned())
                })
            }
            _ => None,
        }
    }

    /// The declared record return type of `def` and the type of the record it hands back converted to it,
    /// when the function returns a record it did not build (a module value, a field or element, a call
    /// result) as a record with fewer fields: each caller then gets a copy. A returned parameter is the
    /// caller's own argument and is judged at the call. When only some returns are such records the
    /// origin includes the inline return type, so a write through the result is a warning.
    fn returned_copy(&self, key: &str, def: &TypedExpr) -> Option<(Type, Type)> {
        let TypedExpr::Function { params, body, ret_type, .. } = def else { return None };
        let choice = crate::anon_safety::is_choice(ret_type);
        if !matches!(unfolded(ret_type), Type::Object { .. }) && !choice {
            return None;
        }
        let ix = self.index_of(key);
        let outer = &ix.toplevel;
        let mut origins: Vec<Type> = Vec::new();
        let mut exact = false;
        let mut judge = |leaf: &TypedExpr| {
            let inner = strip_coerce(leaf);
            let is_param = |slot: usize| params.iter().any(|p| p.slot == slot);
            let shared = match inner {
                TypedExpr::LocalGet { slot, .. } if choice => is_param(*slot) || outer.contains(slot),
                TypedExpr::LocalGet { slot, .. } => !is_param(*slot) && outer.contains(slot),
                TypedExpr::FieldGet { .. } | TypedExpr::Index { .. } => root_slot(inner).is_some_and(|r| outer.contains(&r) || is_param(r)),
                TypedExpr::Call { func, .. } => matches!(self.resolve(key, func), Res::Def { .. }) && !self.is_fresh_result(key, inner, 0),
                _ => false,
            };
            let origin = inner.ty_ref();
            if !shared || origin.contains_type_var() || !matches!(unfolded(&origin), Type::Object { .. }) || !conversion_copies(&origin, ret_type) {
                exact = true;
            } else if !origins.contains(&origin) {
                origins.push(origin.into_owned());
            }
        };
        leaves_of(body, &mut judge);
        returns_of(body, &mut |r| leaves_of(r, &mut judge));
        if origins.is_empty() {
            return None;
        }
        if exact && !choice {
            let Type::Object { fields, .. } = unfolded(ret_type) else { return None };
            origins.push(Type::object_sealing(fields.into()));
        }
        let origin = if origins.len() == 1 { origins.remove(0) } else { Type::Union(origins) };
        Some((ret_type.clone(), origin))
    }

    /// An argument that the call converts to a copy of the caller's record, handed to a function that
    /// writes through the parameter: the write would land on the copy.
    fn check_copy_arg(&self, key: &str, ix: &ModIndex<'a>, func: &TypedExpr, idx: usize, args: &[TypedExpr], param: &Type, out: &mut Vec<Diagnostic>) {
        let arg = &args[idx];
        let aggregate = |t: &Type| matches!(t, Type::Object { .. } | Type::Named(_) | Type::Union(_) | Type::Array(_) | Type::FixedArray(_) | Type::Map { .. } | Type::TypeVar(_) | Type::Function { .. });
        if !aggregate(&arg.ty_ref()) {
            return;
        }
        let callee = self.callee_name(key, func);
        let use_of = |declared: &Type, origin: &Type| {
            let mut u = self.copy_use(key, func, idx, declared, origin)?;
            u.follow_handed(args, &|f, j| self.copy_use(key, f, j, declared, origin));
            Some(u)
        };
        let same_file = matches!(self.resolve(key, func), Res::Def { module, .. } if module == key);
        self.check_copy(key, ix, &callee, &use_of, same_file, self.takes_caller_record(key, func, idx), arg, param, out);
        self.check_function_value_arg(key, ix, func, arg, param, false, out);
    }

    /// A function handed over as a value is called with what the receiver passes it: a record of
    /// another layout is converted to a copy on each call.
    #[allow(clippy::too_many_arguments)]
    fn check_function_value_arg(&self, key: &str, ix: &ModIndex<'a>, func: &TypedExpr, arg: &TypedExpr, param: &Type, binding: bool, out: &mut Vec<Diagnostic>) {
        let (Type::Function { params: want, .. }, Type::Function { params: have, .. }) = (param, arg.ty()) else { return };
        let inner = strip_coerce(arg);
        if !matches!(inner, TypedExpr::LocalGet { .. } | TypedExpr::Call { partial: true, .. } | TypedExpr::Function { .. }) {
            return;
        }
        self.check_converted_params(key, inner, out);
        let mut binds: HashMap<u32, Type> = HashMap::new();
        if let (Type::Function { params: all, .. }, TypedExpr::Call { args, .. }) = (func.ty(), self.current_call.borrow().unwrap_or(arg)) {
            for (p, a) in all.iter().zip(args) {
                if !matches!(p, Type::Function { .. }) {
                    bind_tvars(p, &a.ty_ref(), &mut binds);
                }
            }
        }
        // The values of an array literal of narrowed names were converted when the literal was built.
        let mut origin_binds: HashMap<u32, Type> = HashMap::new();
        if let (Type::Function { params: all, .. }, TypedExpr::Call { args, .. }) = (func.ty(), self.current_call.borrow().unwrap_or(arg)) {
            for (p, a) in all.iter().zip(args) {
                if !matches!(p, Type::Function { .. }) {
                    bind_tvars(p, &literal_origin_ty(ix, a), &mut origin_binds);
                }
            }
        }
        for (j, (w, h)) in want.iter().zip(&have).enumerate() {
            let (origin, w) = (subst_tvars(w, &origin_binds), subst_tvars(w, &binds));
            let hidden = lin_check::compat::record_bound_of(h).is_some();
            if w.contains_type_var() || (h.contains_type_var() && !hidden) || matches!(h, Type::Array(_) | Type::Map { .. }) {
                continue;
            }
            if hidden && !w.contains_type_var() && matches!(w, Type::Object { .. }) {
                self.copy_visiting.borrow_mut().clear();
                self.depth.set(0);
                let jv = self.judge_hidden(key, inner, j, &w);
                if let Some(Verdict::Reject(r)) = jv {
                    let callee = self.callee_name(key, inner);
                    let what = match &r.reason {
                        RejectReason::Write { path, declared, caller } => format!("writes {}{path} as {declared}, but this call passes a record whose field is {caller}", r.param),
                        RejectReason::Passed { callee: c, path, declared, caller } => format!("passes {}{path} to '{c}', which writes through it as {declared}, but this call passes a record whose field is {caller}", r.param),
                        _ => String::new(),
                    };
                    if !what.is_empty() {
                        out.push(
                            Diagnostic::error(inner.span(), format!("{callee} {what}"))
                                .with_help(format!("declare the field with the caller's type, or pass a value typed exactly as `{callee}` expects")),
                        );
                        continue;
                    }
                }
                self.copy_visiting.borrow_mut().clear();
                if let Some(r) = self.layout_use(key, inner, j, &w) {
                    let callee = self.callee_name(key, inner);
                    self.push_layout_error(&r, format!("the value passed to {callee}"), callee, &w, inner.span(), out);
                    continue;
                }
            }
            let narrowed_copy = (!origin.contains_type_var() || origin.is_any_val()) && conversion_copies(&origin, &w);
            // A record narrowed by `is` to a type it is not assignable to keeps its own layout, so an inline
            // record parameter gets a converted copy of it.
            let bound = lin_check::compat::record_bound_of(h).filter(|b| matches!(b, Type::Object { .. }) && matches!(w, Type::Object { .. }) && !lin_check::compat::is_compatible(&w, b));
            let (declared, from) = if let Some(b) = bound.filter(|b| conversion_copies(&w, b)) {
                (b, w.clone())
            } else if narrowed_copy {
                (w.clone(), origin)
            } else if !hidden && conversion_copies(&w, h) && !self.takes_caller_record(key, inner, j) {
                (h.clone(), w.clone())
            } else {
                continue;
            };
            self.copy_visiting.borrow_mut().clear();
            if !matches!(inner, TypedExpr::Function { .. }) && matches!(self.resolve(key, inner), Res::Unknown) && crate::anon_safety::param_copy_target(&declared).is_some() {
                self.call_copies.borrow_mut().push(declared);
                continue;
            }
            let Some(wr) = self.copy_use(key, inner, j, &declared, &from).and_then(|u| u.write) else { continue };
            let (w, h) = (from, &declared);
            let name = self.callee_name(key, inner);
            let RejectReason::WriteToCopy { path, .. } = &wr.reason else { continue };
            let flowed = is_flowed(path);
            let may = flowed || may_hold_wider(&w, &h) || (matches!(inner, TypedExpr::Function { .. }) && !(plain_record(&w) && plain_record(h)));
            let may_pass = if may { "may pass" } else { "passes" };
            let (how, help) = if binding {
                let holds = if stored_as_sum(&unfolded(h)) {
                    "a sum, which stores its own copy of a variant's fields"
                } else {
                    "which holds exactly its own fields"
                };
                (
                    format!("{name} is used here as a function that takes a {w}, but it takes a `{h}`, {holds}, so each call through that type {may_pass} it a copy"),
                    format!("give the function type the parameter the function has (`{h}`), and pass it values of that type"),
                )
            } else {
                (
                    format!("{name} is called here with a {w}, but it takes a `{h}`, which holds exactly its own fields, so each call {may_pass} it a copy"),
                    if matches!(h, Type::FixedArray(_)) {
                        format!("declare the parameter with the caller's type (`{p}: {w}`), which shares the caller's tuple", p = wr.param)
                    } else {
                        format!("declare the parameter with an inline record type (`{p}: {inline}`), which shares the caller's record", p = wr.param, inline = inline_type(h))
                    },
                )
            };
            out.push(
                lost_write(inner.span(), may, {
                    let (writes, reaches) = if flowed { ("may write", "may not reach") } else { ("writes", "would not reach") };
                    format!("{how}; {name} {writes} {}, and that write {reaches} the {w}", written(&wr.param, path))
                })
                    .with_help(help),
            );
        }
    }

    /// A lambda whose annotated parameter is narrower than the type it is used at converts it on
    /// entry. A write through the converted record would not reach the caller's.
    fn check_converted_params(&self, key: &str, literal: &TypedExpr, out: &mut Vec<Diagnostic>) {
        let TypedExpr::Function { params, body, .. } = literal else { return };
        let TypedExpr::Block { stmts, .. } = body.as_ref() else { return };
        for (n, stmt) in stmts.iter().enumerate() {
            let TypedStmt::Val { slot, name: None, value: TypedExpr::LocalGet { slot: from, .. }, ty, annotated: false, .. } = stmt else { continue };
            let Some(idx) = params.iter().position(|p| p.slot == *from) else { continue };
            let given = &params[idx].ty;
            if !conversion_copies(given, ty) {
                continue;
            }
            let mut rewritten = literal.clone();
            if let TypedExpr::Function { params, body, .. } = &mut rewritten {
                params[idx].slot = *slot;
                params[idx].ty = ty.clone();
                if let TypedExpr::Block { stmts, .. } = body.as_mut() {
                    stmts.remove(n);
                }
            }
            let rewritten = Rc::new(rewritten);
            self.rewritten.borrow_mut().push(rewritten.clone());
            self.copy_visiting.borrow_mut().clear();
            let Some(wr) = self.copy_use_def(key, &rewritten, idx, ty, given).and_then(|u| u.write) else { continue };
            let RejectReason::WriteToCopy { path, .. } = &wr.reason else { continue };
            out.push(
                lost_write(
                    literal.span(),
                    is_flowed(path) || may_hold_wider(given, ty) || !(plain_record(given) && plain_record(ty)),
                    {
                        let (writes, reaches) = if is_flowed(path) { ("may write", "may not reach") } else { ("writes", "would not reach") };
                        let field = path.trim_start_matches(crate::anon_safety::FLOWED_COPY);
                        let what = if field.is_empty() { "a record in its parameter".to_string() } else { format!("`{field}` of its parameter") };
                        format!("this function is used as one that takes a {given}, but it declares a `{ty}`, so each call passes it a copy; it {writes} {what}, and that write {reaches} the {given}")
                    },
                )
                .with_help(format!("declare the parameter as `{given}`, or give the function type the parameter it declares and pass it values of that type")),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_copy(&self, key: &str, ix: &ModIndex<'a>, callee: &str, use_of: &dyn Fn(&Type, &Type) -> Option<CopyUse>, same_file: bool, callee_shares: bool, arg: &TypedExpr, param: &Type, out: &mut Vec<Diagnostic>) {
        let mut tos: Vec<Type> = Vec::new();
        let mut inner = arg;
        while let TypedExpr::Coerce { expr, to, .. } = inner {
            tos.push(to.clone());
            inner = expr;
        }
        let inner = strip_coerce(inner);
        if self.is_fresh_result(key, inner, 0) {
            return;
        }
        if let TypedExpr::LocalGet { slot, ty, .. } = inner {
            if ix.decl.get(slot).is_some_and(|d| d != ty) {
                tos.push(ty.clone());
            }
        }
        let origin = match inner {
            TypedExpr::LocalGet { slot, .. } => ix.decl.get(slot).cloned().unwrap_or_else(|| inner.ty()),
            _ => inner.ty(),
        };
        let mut from = origin.clone();
        let mut copied: Option<Type> = None;
        let steps = tos.len() + 1;
        for (n, to) in tos.iter().rev().chain(std::iter::once(param)).enumerate() {
            if to.contains_type_var() && !to.is_any_val() {
                continue;
            }
            // A callee that takes the caller's own record is not handed a converted copy by its parameter.
            let is_param_step = n + 1 == steps;
            if conversion_copies(&from, to) && !(is_param_step && callee_shares) {
                copied = Some(to.clone());
            }
            from = to.clone();
        }
        let Some(declared) = copied else { return };
        if matches!(declared, Type::Array(_) | Type::Map { .. }) {
            return;
        }
        self.copy_visiting.borrow_mut().clear();
        let Some(w) = use_of(&declared, &origin).and_then(|u| u.write) else { return };
        let RejectReason::WriteToCopy { path, .. } = &w.reason else { return };
        let who = value_name(ix, inner);
        let span = inner.span();
        let pname = if w.param.is_empty() { "the argument".to_string() } else { w.param.clone() };
        let copy_of = match inner {
            TypedExpr::LocalGet { slot, .. } => ix.names.get(slot).cloned().unwrap_or_else(|| "value".to_string()),
            _ => "value".to_string(),
        };
        let flowed = is_flowed(path);
        let may = flowed || may_hold_wider(&origin, &declared);
        let sum = stored_as_sum(&unfolded(&declared));
        let holds = if sum {
            "a sum, which stores its own copy of a variant's fields"
        } else if crate::anon_safety::is_choice(&declared) {
            "a union that has to copy it"
        } else {
            "which holds exactly its own fields"
        };
        let what = written(&pname, path);
        let message = if flowed && !may_hold_wider(&origin, &declared) {
            format!("{who} is a {origin}, but {callee} takes a `{declared}`, {holds}, so the call passes a copy of {who}; {callee} may write {what}, and that write may not reach {who}")
        } else if may {
            format!("{who} is a {origin}, and {callee} takes a `{declared}`, {holds}, so the call may pass a copy of {who}; {callee} writes {what}, and that write may not reach {who}")
        } else {
            format!("{who} is a {origin}, but {callee} takes a `{declared}`, {holds}, so the call passes a copy of {who}; {callee} writes {what}, and that write would not reach {who}")
        };
        let d = lost_write(span, may, message);
        let d = if same_file { d.with_note(w.span, format!("the write through `{}`", pname)) } else { d };
        let help = if !sum && matches!(declared, Type::Object { .. }) && stored_as_sum(&unfolded(&origin)) {
            format!("a variant of a sum is stored in the sum's own node, which no record parameter can share: to change {who}, write to it where `is` has narrowed it (`{copy_of}[key] = value`), or pass the whole sum and test it inside the function; to change a copy, make it first (`val copy: {declared} = {copy_of}`) and pass that")
        } else if !sum && crate::anon_safety::is_choice(&declared) {
            format!("put a copy of your own into the union (`{{ ...{copy_of} }}`), or give the union a member that types {who}'s fields as they are, which shares it")
        } else if sum {
            format!("a sum value is its own node, not the `{origin}` record it was built from, so no parameter of the sum type can share {who}: take the variant where the function writes (`{pname}: {origin}`), or build the sum first (`val sum: {declared} = {copy_of}`), pass that and read the result from `sum`")
        } else if matches!(declared, Type::FixedArray(_)) {
            format!("To change {who}, declare the parameter with its type (`{pname}: {origin}`), which shares it; to change a copy, make it first (`val copy: {declared} = {copy_of}`) and pass that")
        } else {
            let (differs, inline, left_out) = record_difference(&origin, &declared);
            let differs = if differs.is_empty() { String::new() } else { format!("`{declared}` differs from `{origin}` in {}. ", differs.join(", ")) };
            let left_out = if left_out { " naming the fields it uses (a field holding a record of another type cannot be shared)" } else { "" };
            format!("{differs}To change {who}, declare the parameter with an inline record type{left_out} (`{pname}: {inline}`), which shares the caller's record; to change a copy, make it first (`val copy: {declared} = {copy_of}`) and pass that")
        };
        out.push(d.with_help(help));
    }

    fn classify(&self, key: &str, func: &TypedExpr) -> Callee {
        match self.resolve(key, func) {
            Res::Std(path, name) => crate::stdlib_effects::callee(&path, &name),
            Res::Def { .. } => Callee::Anon,
            Res::Unknown => Callee::Unknown,
        }
    }

    /// The verdict on `func` receiving the array or map `real` as its `idx`th argument.
    fn judge_call(&self, key: &str, func: &TypedExpr, idx: usize, real: &Type) -> Option<Verdict> {
        let Res::Def { func: def, module, bound, .. } = self.resolve(key, func) else { return None };
        if self.depth.get() >= 4 {
            return None;
        }
        self.depth.set(self.depth.get() + 1);
        let v = self.judge_def(&module, def, idx + bound, real);
        self.depth.set(self.depth.get() - 1);
        v
    }

    /// The verdict for giving the record `real` to the inline record parameter at `idx` of the function `func`.
    fn judge_hidden(&self, key: &str, func: &TypedExpr, idx: usize, real: &Type) -> Option<Verdict> {
        let Res::Def { func: TypedExpr::Function { params, body, .. }, module, bound, .. } = self.resolve(key, func) else { return None };
        let idx = idx + bound;
        let closed = close_hidden_params(params);
        let module = module.as_str();
        let classify = |f: &TypedExpr| self.classify(module, f);
        let anon_fn = |f: &TypedExpr| match self.resolve(module, f) {
            Res::Def { func, bound: 0, .. } => Some(self.shared_fn(func)),
            _ => None,
        };
        let sub = |f: &TypedExpr, i: usize, r: &Type| self.judge_call(module, f, i, r);
        Some(judge(&closed, body, &[(idx, real.clone())], &classify, &anon_fn, &sub))
    }

    fn judge_def(&self, module: &str, def: &TypedExpr, idx: usize, real: &Type) -> Option<Verdict> {
        let TypedExpr::Function { params, body, .. } = def else { return None };
        let classify = |f: &TypedExpr| self.classify(module, f);
        let anon_fn = |f: &TypedExpr| match self.resolve(module, f) {
            Res::Def { func, bound: 0, .. } => Some(self.shared_fn(func)),
            _ => None,
        };
        let sub = |f: &TypedExpr, i: usize, r: &Type| self.judge_call(module, f, i, r);
        let closed = close_hidden_params(params);
        Some(judge(&closed, body, &[(idx, real.clone())], &classify, &anon_fn, &sub))
    }

    /// The verdict on a generic that is handed a widened container. Its signature alone cannot say what it
    /// writes, so it is judged as specialised, and so is each generic it passes the container on to.
    fn judge_widened(
        &self,
        module: &str,
        def: &'a TypedExpr,
        idx: usize,
        value: &Type,
        real: &Type,
        seen: &mut HashSet<(*const TypedExpr, usize)>,
    ) -> Option<Verdict> {
        let Some(spec) = specialised_at(def, idx, value) else { return self.judge_def(module, def, idx, real) };
        let verdict = self.judge_def(module, &spec, idx, real);
        if matches!(verdict, Some(Verdict::Reject(_))) || !seen.insert((def as *const _, idx)) {
            return verdict;
        }
        let TypedExpr::Function { params, body, .. } = def else { return verdict };
        let Some(slot) = params.get(idx).map(|p| p.slot) else { return verdict };
        let mut passed: Vec<(&'a TypedExpr, usize)> = Vec::new();
        calls_passing(body, slot, &mut passed);
        for (func, j) in passed {
            if let Res::Def { func: inner, module, bound: 0, .. } = self.resolve(module, func) {
                self.depth.set(0);
                let next = self.judge_widened(&module, inner, j, value, real, seen);
                if matches!(next, Some(Verdict::Reject(_))) {
                    return next;
                }
            }
        }
        verdict
    }

    fn check_module(&self, key: &str, out: &mut Vec<Diagnostic>) {
        let Some(m) = self.module(key) else { return };
        let ix = self.index_of(key);
        for s in &m.statements {
            match s {
                TypedStmt::Val { value, ty, .. } | TypedStmt::Var { value, ty, .. } => {
                    self.check_binding(key, &ix, value, ty, 0, out);
                    self.walk(key, &ix, value, out)
                }
                TypedStmt::Destructure { value, .. } | TypedStmt::ArrayDestructure { value, .. } => self.walk(key, &ix, value, out),
                TypedStmt::Expr(e) => self.walk(key, &ix, e, out),
                _ => {}
            }
        }
    }

    /// The operation of `body` that stores the parameter `param` into a container whose elements are not
    /// of the parameter's own type and which is itself another parameter of `owner`, so the copy of a
    /// wider record lands in the caller's container: a library function that keeps it, or an element store.
    fn stores_param(&self, module: &str, body: &TypedExpr, owner: &[TypedParam], param: &TypedParam) -> Option<String> {
        fn is_param(e: &TypedExpr, slot: usize) -> bool {
            let mut inner = e;
            while let TypedExpr::Coerce { expr, .. } = inner {
                inner = expr;
            }
            matches!(inner, TypedExpr::LocalGet { slot: s, .. } if *s == slot)
        }
        fn holds(container: &Type, own: &Type) -> bool {
            matches!(container, Type::Array(e) | Type::Map { value: e, .. } if **e == *own)
        }
        fn visit(this: &Pass, module: &str, e: &TypedExpr, owner: &[TypedParam], param: &TypedParam, found: &mut Option<String>) {
            if found.is_some() {
                return;
            }
            match e {
                TypedExpr::Call { func, args, .. } => match this.resolve(module, func) {
                    Res::Std(path, name) => {
                        if let Some((_, keeps)) = crate::stdlib_effects::lookup(&path, &name) {
                            let kept = keeps.iter().any(|i| args.get(*i).is_some_and(|a| is_param(a, param.slot)));
                            let into_param = args.iter().any(|a| owner.iter().any(|o| o.slot != param.slot && is_param(a, o.slot)));
                            if kept && into_param && !args.iter().any(|a| holds(&a.ty_ref(), &param.ty)) {
                                *found = Some(format!("'{}'", name));
                            }
                        }
                    }
                    Res::Def { func: TypedExpr::Function { params, body, .. }, module: callee_module, bound: 0, .. } if this.depth.get() < 4 => {
                        this.depth.set(this.depth.get() + 1);
                        for (i, a) in args.iter().enumerate() {
                            if let (true, Some(callee_param)) = (is_param(a, param.slot), params.get(i)) {
                                if lin_check::compat::record_bound_of(&callee_param.ty).is_some() {
                                    if let Some(op) = this.stores_param(&callee_module, body, params, callee_param) {
                                        *found = Some(op);
                                        break;
                                    }
                                }
                            }
                        }
                        this.depth.set(this.depth.get() - 1);
                    }
                    _ => {}
                },
                TypedExpr::IndexSet { object, value, obj_ty, .. }
                    if is_param(value, param.slot) && !holds(obj_ty, &param.ty) && owner.iter().any(|o| o.slot != param.slot && is_param(object, o.slot)) =>
                {
                    *found = Some("an element store".to_string())
                }
                _ => {}
            }
            for_each_child(e, &mut |c| visit(this, module, c, owner, param, found));
        }
        let mut found = None;
        visit(self, module, body, owner, param, &mut found);
        found
    }

    /// A function that stores one of its inline record parameters where the declared record is expected
    /// keeps a copy cut down to the declared fields when the caller's record is wider, so a later write
    /// to the caller's record would not reach it.
    fn check_stored_params(&self, key: &str, ix: &ModIndex<'a>, func: &TypedExpr, args: &[TypedExpr], out: &mut Vec<Diagnostic>) {
        let Res::Def { name, func: def, module, bound } = self.resolve(key, func) else { return };
        let TypedExpr::Function { params, body, .. } = def else { return };
        for (j, p) in params.iter().skip(bound).enumerate() {
            let Some(declared @ Type::Object { .. }) = lin_check::compat::hidden_view(&p.ty) else { continue };
            let Some(arg) = args.get(j) else { continue };
            let mut inner = arg;
            while let TypedExpr::Coerce { expr, .. } = inner {
                inner = expr;
            }
            let real = inner.ty_ref();
            if real.contains_type_var() || !matches!(*real, Type::Object { .. } | Type::Named(_)) || record_is_exact(&declared, &real) {
                continue;
            }
            let Some(op) = self.stores_param(&module, body, params, p) else { continue };
            let who = match inner {
                TypedExpr::LocalGet { slot, .. } => ix.names.get(slot).map_or_else(|| "this value".to_string(), |n| format!("`{}`", n)),
                _ => "this value".to_string(),
            };
            out.push(
                Diagnostic::error(
                    inner.span(),
                    format!(
                        "{} is a {}, but '{}' stores its `{}` parameter with {}, which keeps a copy typed `{}` of it, so a later write to {} would not reach what was stored",
                        who, real, name, p.name, op, declared, who
                    ),
                )
                .with_help(format!("pass a value typed exactly `{}`, or store a copy on purpose inside the function", declared)),
            );
        }
    }

    fn walk(&self, key: &str, ix: &ModIndex<'a>, e: &'a TypedExpr, out: &mut Vec<Diagnostic>) {
        if let TypedExpr::Call { func, args, .. } = e {
            self.check_stored_params(key, ix, func, args, out);
            if let Type::Function { params, .. } = func.ty() {
                if args.iter().any(|a| matches!(*a.ty_ref(), Type::Function { .. })) {
                    *self.current_call.borrow_mut() = Some(e);
                } else {
                    *self.current_call.borrow_mut() = None;
                }
                for (i, a) in args.iter().enumerate() {
                    if let Some(p) = params.get(i) {
                        if !matches!(*a.ty_ref(), Type::Function { .. }) {
                            self.check_binding(key, ix, a, p, 0, out);
                        }
                        let wide = widened_by_sibling(&params, args, i);
                        let own_list = self.check_tuple_arg(key, ix, func, i, a, p, out);
                        self.check_arg(key, ix, func, i, a, p, wide.as_ref(), own_list, out);
                        self.check_copy_arg(key, ix, func, i, args, p, out);
                        self.check_layout_arg(key, ix, func, i, a, p, out);
                    }
                }
            }
        }
        match e {
            TypedExpr::Function { params, body, ret_type, .. } => {
                for (i, p) in params.iter().enumerate() {
                    let Some(d) = &p.default else { continue };
                    let use_of = |declared: &Type, origin: &Type| self.copy_use_def(key, e, i, declared, origin);
                    self.check_copy(key, ix, "this function", &use_of, true, false, d, &p.ty, out);
                    self.check_binding(key, ix, d, &p.ty, 0, out);
                }
                self.check_binding(key, ix, body, ret_type, 0, out);
                returns_of(body, &mut |r| self.check_binding(key, ix, r, ret_type, 0, out));
            }
            TypedExpr::Block { stmts, .. } => {
                for s in stmts {
                    if let TypedStmt::Val { value, ty, .. } | TypedStmt::Var { value, ty, .. } = s {
                        self.check_binding(key, ix, value, ty, 0, out);
                    }
                }
            }
            TypedExpr::LocalSet { slot, value, ty, .. } => {
                self.check_binding(key, ix, value, ix.decl.get(slot).unwrap_or(ty), 0, out);
            }
            TypedExpr::IndexSet { value, obj_ty, .. } => match self.expanded(obj_ty) {
                Type::Array(elem) | Type::Map { value: elem, .. } => self.check_binding(key, ix, value, &elem, 0, out),
                _ => {}
            },
            _ => {}
        }
        for_each_child(e, &mut |c| self.walk(key, ix, c, out));
    }

    fn expanded(&self, t: &Type) -> Type {
        match t {
            Type::Named(n) => self.decl_body(n).unwrap_or_else(|| t.clone()),
            _ => t.clone(),
        }
    }

    /// `value` is stored, returned or bound where an `expected` is held. A function that becomes one
    /// taking a narrower parameter is called with a copy of each argument from then on.
    fn check_binding(&self, key: &str, ix: &ModIndex<'a>, value: &'a TypedExpr, expected: &Type, depth: usize, out: &mut Vec<Diagnostic>) {
        if depth > 8 {
            return;
        }
        let expected = self.expanded(expected);
        let choices = match &expected {
            Type::Union(members) => members.iter().map(|m| self.expanded(m)).filter(|m| !matches!(m, Type::Null)).collect(),
            t => vec![t.clone()],
        };
        let mut again = |v: &'a TypedExpr, t: &Type, out: &mut Vec<Diagnostic>| self.check_binding(key, ix, v, t, depth + 1, out);
        match value {
            TypedExpr::Coerce { expr, .. } => again(expr, &expected, out),
            TypedExpr::If { then_br, else_br, .. } => {
                again(then_br, &expected, out);
                again(else_br, &expected, out);
            }
            TypedExpr::Match { arms, .. } => arms.iter().for_each(|arm| again(&arm.body, &expected, out)),
            TypedExpr::Block { expr, .. } => again(expr, &expected, out),
            TypedExpr::MakeArray { elements, .. } => {
                for (i, element) in elements.iter().enumerate() {
                    for c in &choices {
                        match c {
                            Type::Array(t) => again(element, t, out),
                            Type::FixedArray(ts) => ts.get(i).into_iter().for_each(|t| again(element, t, out)),
                            _ => {}
                        }
                    }
                }
            }
            TypedExpr::MakeObject { fields, computed_fields, .. } => {
                for c in &choices {
                    match c {
                        Type::Object { fields: want, .. } => {
                            for (name, v) in fields {
                                want.get(name).into_iter().for_each(|t| again(v, t, out));
                            }
                        }
                        Type::Map { value: t, .. } => {
                            fields.iter().map(|(_, v)| v).chain(computed_fields.iter().map(|(_, v)| v)).for_each(|v| again(v, t, out));
                        }
                        _ => {}
                    }
                }
            }
            _ => {
                let functions: Vec<&Type> = choices.iter().filter(|c| matches!(c, Type::Function { .. })).collect();
                if let [want] = functions.as_slice() {
                    *self.current_call.borrow_mut() = None;
                    self.check_function_value_arg(key, ix, value, value, want, true, out);
                }
            }
        }
    }

    /// A value the expression builds itself, or the result of a function that always builds its result.
    fn is_fresh_result(&self, key: &str, e: &TypedExpr, depth: usize) -> bool {
        match e {
            TypedExpr::MakeObject { .. } | TypedExpr::MakeArray { .. } | TypedExpr::FromJson { check: false, .. } => true,
            TypedExpr::Coerce { expr, .. } => self.is_fresh_result(key, expr, depth),
            TypedExpr::If { then_br, else_br, .. } => self.is_fresh_result(key, then_br, depth) && self.is_fresh_result(key, else_br, depth),
            TypedExpr::Block { expr, .. } => self.is_fresh_result(key, expr, depth),
            TypedExpr::Match { arms, .. } => arms.iter().all(|a| self.is_fresh_result(key, &a.body, depth)),
            TypedExpr::Return { value, .. } => self.is_fresh_result(key, value, depth),
            TypedExpr::Call { func, .. } if depth < 4 => match self.resolve(key, func) {
                Res::Def { func: TypedExpr::Function { body, .. }, module, bound: 0, .. } => {
                    let mut all = self.is_fresh_result(&module, body, depth + 1) || matches!(tail_of(body), TypedExpr::Return { .. });
                    returns_of(body, &mut |r| all &= self.is_fresh_result(&module, r, depth + 1));
                    all
                }
                _ => false,
            },
            _ => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_arg(&self, key: &str, ix: &ModIndex<'a>, func: &TypedExpr, idx: usize, arg: &TypedExpr, param: &Type, wide: Option<&Widened>, own_list: bool, out: &mut Vec<Diagnostic>) {
        let param = wide.map_or(param, |w| &w.container);
        let lost_null = wide.filter(|w| w.lost_null);
        let mut inner = arg;
        while let TypedExpr::Coerce { expr, .. } = inner {
            inner = expr;
        }
        let dynamic = wide.filter(|w| w.dynamic);
        // A bad value stored in a list nobody else holds still faults or is dropped.
        if lost_null.is_none() && dynamic.is_none() && is_fresh(inner) {
            return;
        }
        let arg_ty = inner.ty_ref();
        let cell = || (wide.is_some() && matches!(param, Type::Shared(_))).then(|| (param.clone(), arg_ty.clone().into_owned()));
        let Some((declared, real)) = container_pair(param, &arg_ty).or_else(cell) else { return };
        if dynamic.is_none() && view_is_exact(&declared, &real) {
            return;
        }
        let raw = match inner {
            TypedExpr::LocalGet { slot, .. } => ix.names.get(slot).cloned(),
            _ => None,
        };
        let who = raw.as_ref().map_or_else(|| "this value".to_string(), |n| format!("`{}`", n));
        let copy_of = raw.unwrap_or_else(|| "value".to_string());
        let callee = match self.resolve(key, func) {
            Res::Def { name, .. } | Res::Std(_, name) => format!("'{}'", name),
            Res::Unknown => "this function".to_string(),
        };
        let span = inner.span();
        let verdict = match self.resolve(key, func) {
            Res::Std(path, name) => match crate::stdlib_effects::lookup(&path, &name) {
                None => None,
                // `set` of a shared cell replaces its content, which the effects table records as keeping it.
                Some((writes, _)) if writes.contains(&idx) || (wide.is_some() && idx == 0 && path == "std/async" && name == "set") => Some(Verdict::Reject(crate::anon_safety::Reject {
                    param: String::new(),
                    reason: RejectReason::Passed { callee: name, path: String::new(), declared: declared.clone(), caller: real.clone() },
                    span,
                })),
                Some((_, keeps)) if keeps.contains(&idx) => Some(Verdict::Copy),
                Some(_) => Some(Verdict::Share),
            },
            Res::Def { func: def, module, bound, .. } => {
                let idx = idx + bound;
                self.depth.set(0);
                match wide {
                    Some(w) => {
                        // An `AnyVal` element views every list exactly; judge it as a value of another type.
                        let other = w.dynamic.then(|| Type::Union(vec![w.element.clone(), Type::Array(Box::new(w.element.clone()))]));
                        self.judge_widened(&module, def, idx, other.as_ref().unwrap_or(&w.value), &real, &mut HashSet::new())
                    }
                    None => self.judge_def(&module, def, idx, &real),
                }
            }
            Res::Unknown => None,
        };
        let shown = |t: &Type| lin_check::compat::render_type_vars(&t.to_string());
        let copy_help = format!(
            "declare {who} as `{decl}`, or pass a copy typed `{decl}` (`val copy: {decl} = {spread}`; writes then reach the copy, not {who})",
            spread = if matches!(declared, Type::Map { .. }) { format!("{{ ...{} }}", copy_of) } else { format!("[...{}]", copy_of) },
            who = who,
            decl = shown(&declared)
        );
        let held = format!("{} is a {}", who, shown(&real));
        // Widening a list the callee only reads, or copies, is what it is for.
        if wide.is_some() && !matches!(verdict, Some(Verdict::Reject(_))) {
            return;
        }
        if let (Some(w), Some(Verdict::Reject(_))) = (dynamic, &verdict) {
            // What `a[0] = v` accepts is checked when it runs; what it refuses is refused.
            if lin_check::compat::is_compatible(&w.value, &w.element) {
                let decl = |n: &str| self.decl_body(n);
                let mut named_defs = Vec::new();
                // A type parameter is judged when it is lowered, at the type it was instantiated at.
                let generic = w.element.contains_type_var();
                let shape = (generic || lin_check::compat::needs_shape_check(&w.element, &decl, 0)).then(|| {
                    self.collect_decls(&w.element, &mut named_defs);
                    named_defs
                });
                if shape.as_ref().is_some_and(|defs| lin_check::compat::mentions_function_value(&w.element, defs, &mut Vec::new())) {
                    out.push(Diagnostic::error(
                        w.span,
                        format!("an AnyVal value cannot be used as {}: a function inside it cannot be checked", w.element),
                    ));
                    return;
                }
                self.checks.borrow_mut().push(RuntimeCheck { span: w.span, to: w.element.clone(), shape, copy: None });
            } else {
                let into = who_or(&who, "the list");
                out.push(Diagnostic::error(
                    w.span,
                    format!("this value is an AnyVal, but {} stores it in {}, a {}; narrow it first", callee, into, shown(&real)),
                ));
            }
            return;
        }
        if let (Some(w), Some(Verdict::Reject(_))) = (lost_null, &verdict) {
            let into = who_or(&who, "the list");
            let d = Diagnostic::error(
                w.span,
                format!("this value is a {}, but {} stores it in {}, a {}, which cannot hold null", shown(&w.value), callee, into, shown(&real)),
            );
            out.push(d.with_help(format!(
                "check for null first (`if v != null then ...`, or `v ?? default`), or declare {} as `{}`",
                into,
                shown(&declared)
            )));
            return;
        }
        let diag = match verdict {
            Some(Verdict::Share) => return,
            Some(Verdict::Reject(r)) => {
                let name = if r.param.is_empty() { "the argument".to_string() } else { r.param.clone() };
                let param = format!("`{}`", name);
                let may = matches!(&r.reason, RejectReason::WriteToCopy { path, .. } if is_flowed(path));
                let what = match &r.reason {
                    RejectReason::WriteToCopy { path, declared: d, caller: c } => {
                        let (writes, reaches) = if may { ("may write", "may not reach") } else { ("writes", "would not reach") };
                        format!(
                            "{callee} {writes} {} into an element that is a copy typed `{d}` of the `{c}` held by {who}, so the write {reaches} {who}",
                            written(&name, path)
                        )
                    }
                    RejectReason::Write { path, declared: d, .. } => format!(
                        "{} writes `{}{}` as {}, which could store a value {} cannot hold",
                        callee, name, path, shown(d), who
                    ),
                    RejectReason::Passed { .. } if r.param.is_empty() => format!("{} writes through it", callee),
                    RejectReason::Passed { callee: c, .. } => {
                        format!("{} passes {} to '{}', which writes through it", callee, param, c)
                    }
                    RejectReason::WriteAndEscape => {
                        format!("{} writes through {} and also keeps or returns it", callee, param)
                    }
                    RejectReason::Unprovable => format!("{} writes through {} in a way that cannot be proved safe", callee, param),
                };
                lost_write(span, may, format!("{}, but {}", held, what))
            }
            // A list the call makes for the callee to keep is nobody else's view.
            Some(Verdict::Copy) if own_list => return,
            Some(Verdict::Copy) => Diagnostic::error(
                span,
                format!("{}, but {} keeps or returns its `{}` parameter, so a later write through it could reach {}", held, callee, shown(&declared), who),
            ),
            None => {
                let d = Diagnostic::error(
                    span,
                    format!(
                        "{}, but {} is not a function this compiler can see into (a function parameter, a record field, an array element or a library function it does not know), so it might write a value {} cannot hold through its `{}` parameter",
                        held, callee, who, shown(&declared)
                    ),
                );
                out.push(d.with_help(format!(
                    "give the function's parameter the exact type `{real}` (here `{real}` rather than `{decl}`), or pass a copy typed `{decl}` (`val copy: {decl} = {spread}`; writes then reach the copy, not {who})",
                    real = shown(&real),
                    decl = shown(&declared),
                    spread = if matches!(declared, Type::Map { .. }) { format!("{{ ...{} }}", copy_of) } else { format!("[...{}]", copy_of) },
                    who = who,
                )));
                return;
            }
        };
        out.push(diag.with_help(copy_help));
    }
}

fn tail_of(e: &TypedExpr) -> &TypedExpr {
    match e {
        TypedExpr::Block { expr, .. } => tail_of(expr),
        other => other,
    }
}

/// The slot a chain of field and element reads starts from.
fn root_slot(e: &TypedExpr) -> Option<usize> {
    match strip_coerce(e) {
        TypedExpr::LocalGet { slot, .. } => Some(*slot),
        TypedExpr::FieldGet { object, .. } | TypedExpr::Index { object, .. } => root_slot(object),
        _ => None,
    }
}

/// The values an expression may evaluate to, through blocks, `if` and `match`.
fn leaves_of<'e>(e: &'e TypedExpr, f: &mut dyn FnMut(&'e TypedExpr)) {
    match strip_coerce(e) {
        TypedExpr::Block { expr, .. } => leaves_of(expr, f),
        TypedExpr::If { then_br, else_br, .. } => {
            leaves_of(then_br, f);
            leaves_of(else_br, f);
        }
        TypedExpr::Match { arms, .. } => arms.iter().for_each(|a| leaves_of(&a.body, f)),
        TypedExpr::Return { .. } => {}
        _ => f(e),
    }
}

/// Every `return` value of a function body, not looking into nested functions.
fn returns_of<'e>(e: &'e TypedExpr, f: &mut dyn FnMut(&'e TypedExpr)) {
    match e {
        TypedExpr::Function { .. } => {}
        TypedExpr::Return { value, .. } => f(value),
        other => for_each_child(other, &mut |c| returns_of(c, f)),
    }
}

/// The calls in `e` that pass the binding `slot` as it is, with the argument position.
fn calls_passing<'e>(e: &'e TypedExpr, slot: usize, out: &mut Vec<(&'e TypedExpr, usize)>) {
    if let TypedExpr::Call { func, args, .. } = e {
        for (j, a) in args.iter().enumerate() {
            if matches!(strip_coerce(a), TypedExpr::LocalGet { slot: s, .. } if *s == slot) {
                out.push((func, j));
            }
        }
    }
    for_each_child(e, &mut |c| calls_passing(c, slot, out));
}

/// A container parameter whose element type a sibling argument widens.
struct Widened {
    /// The type the callee sees the container as.
    container: Type,
    value: Type,
    /// The element type the container was made with.
    element: Type,
    /// The value is an `AnyVal`, checked where it is passed.
    dynamic: bool,
    /// Where the sibling argument is written.
    span: lin_common::Span,
    /// The value may be null and the container cannot hold one.
    lost_null: bool,
}

/// The type parameter a `T[]`, `{ K: T }` or `Shared<T>` parameter holds, and the elements `arg` of it holds.
fn element_of<'t>(param: &Type, arg: &'t Type) -> Option<(u32, &'t Type)> {
    let (declared, held) = match (param, arg) {
        (Type::Array(p), Type::Array(a)) | (Type::Shared(p), Type::Shared(a)) => (&**p, &**a),
        (Type::Map { value: p, .. }, Type::Map { value: a, .. }) => (&**p, &**a),
        _ => return None,
    };
    match declared {
        Type::TypeVar(id) if *id != u32::MAX => Some((*id, held)),
        _ => None,
    }
}

/// Whether a slot of type `t` can hold null. A type parameter may be instantiated at a type that cannot.
fn holds_null(t: &Type) -> bool {
    match t {
        Type::TypeVar(id) => *id == u32::MAX,
        _ => lin_check::compat::is_compatible(&Type::Null, t),
    }
}

/// A container parameter whose element type a sibling argument instantiates with a value the
/// container cannot hold (`push(ints, intOrString)`, `push(ints, maybe)`, `push(pairs, list)`), which the
/// callee must not write through.
fn widened_by_sibling(params: &[Type], args: &[TypedExpr], idx: usize) -> Option<Widened> {
    let param = params.get(idx)?;
    let container = strip_coerce(args.get(idx)?).ty_ref();
    let (id, held) = element_of(param, &container)?;
    // `Never[]` is a shared list whose element type the checker never learnt.
    if *held == Type::Never {
        return None;
    }
    params.iter().zip(args).enumerate().find_map(|(j, (p, a))| {
        if j == idx {
            return None;
        }
        // An argument already converted from `AnyVal` to the parameter's type has been checked.
        let dynamic_arg = a.ty_ref().is_any_val();
        let a = strip_coerce(a);
        let ty = a.ty_ref();
        let (value, bare) = match p {
            Type::TypeVar(v) if *v == id => (ty.into_owned(), true),
            _ => match element_of(p, &ty) {
                Some((v, elem)) if v == id => (elem.clone(), false),
                _ => return None,
            },
        };
        let holds_any = held.is_any_val() || matches!(held, Type::Union(ms) if ms.iter().any(|m| m.is_any_val()));
        // Only a value passed by itself can be checked here.
        let dynamic = bare && dynamic_arg && value.is_any_val() && !holds_any;
        let lost_null = !value.is_any_val() && !matches!(value, Type::TypeVar(_)) && holds_null(&value) && !holds_null(held);
        let core = value.without_null().unwrap_or_else(|| value.clone());
        // A list is laid out differently from a tuple, so it can be neither stored nor read as one.
        let list_for_tuple = matches!((&core, held), (Type::Array(_), Type::FixedArray(_)));
        let unfit = lost_null
            || dynamic
            || list_for_tuple
            || (!core.contains_type_var() && !held.contains_type_var() && !lin_check::compat::is_compatible(&core, held));
        if !unfit {
            return None;
        }
        let wide = Box::new(value.clone());
        let container = match &*container {
            Type::Map { key, name, .. } => Type::Map { key: key.clone(), value: wide, name: name.clone() },
            Type::Shared(_) => Type::Shared(wide),
            _ => Type::Array(wide),
        };
        Some(Widened { container, value, element: held.clone(), dynamic, span: a.span(), lost_null })
    })
}

fn who_or<'w>(who: &'w str, fallback: &'w str) -> &'w str {
    if who == "this value" { fallback } else { who }
}

/// `def` with the type parameter that parameter `idx` holds instantiated at `elem`.
fn specialised_at(def: &TypedExpr, idx: usize, elem: &Type) -> Option<TypedExpr> {
    let TypedExpr::Function { params, .. } = def else { return None };
    let declared = &params.get(idx)?.ty;
    let (id, _) = element_of(declared, declared)?;
    Some(crate::monomorphize::specialise(def, &HashMap::from([(id, elem.clone())])))
}

/// Bind the type parameters of `param` from the argument type `arg`.
fn bind_tvars(param: &Type, arg: &Type, out: &mut HashMap<u32, Type>) {
    match (param, arg) {
        (Type::TypeVar(id), a) if *id != u32::MAX => {
            out.entry(*id).or_insert_with(|| a.clone());
        }
        (Type::Array(p), Type::Array(a)) | (Type::Iterator(p), Type::Iterator(a)) => bind_tvars(p, a, out),
        (Type::Map { value: p, .. }, Type::Map { value: a, .. }) => bind_tvars(p, a, out),
        (Type::Union(ms), a) => ms.iter().for_each(|m| bind_tvars(m, a, out)),
        _ => {}
    }
}

fn subst_tvars(t: &Type, binds: &HashMap<u32, Type>) -> Type {
    match t {
        Type::TypeVar(id) => binds.get(id).cloned().unwrap_or_else(|| t.clone()),
        Type::Array(e) => Type::Array(Box::new(subst_tvars(e, binds))),
        other => other.clone(),
    }
}

/// The error, or for a value that may be exactly the target type at run time the warning, for a write
/// that goes to a copy.
/// A record type that is no union and no sum, so converting between two of them always copies.
fn plain_record(ty: &Type) -> bool {
    let ty = unfolded(&crate::anon_safety::non_null(ty));
    matches!(ty, Type::Object { .. }) && !stored_as_sum(&ty)
}

fn lost_write(span: lin_common::Span, may: bool, message: String) -> Diagnostic {
    if may { Diagnostic::warning(span, message) } else { Diagnostic::error(span, message) }
}

/// The type of an array literal as its elements were declared: an element that is a narrowed name has
/// the type it was declared with.
fn literal_origin_ty(ix: &ModIndex<'_>, e: &TypedExpr) -> Type {
    if let TypedExpr::MakeArray { elements, .. } = strip_coerce(e) {
        if let Some(TypedExpr::LocalGet { slot, ty, .. }) = elements.first().map(strip_coerce) {
            if let Some(d) = ix.decl.get(slot).filter(|d| *d != ty) {
                return Type::Array(Box::new(d.clone()));
            }
        }
    }
    e.ty()
}

/// The parameters with each inline record parameter typed as the record it declares.
fn close_hidden_params(params: &[TypedParam]) -> Vec<TypedParam> {
    let mut closed = params.to_vec();
    for p in closed.iter_mut() {
        if let Some(Type::Object { fields, .. }) = lin_check::compat::record_bound_of(&p.ty) {
            p.ty = Type::object_sealing(fields.into());
        }
    }
    closed
}

pub(crate) fn strip_coerce(mut e: &TypedExpr) -> &TypedExpr {
    loop {
        match e {
            TypedExpr::Coerce { expr, .. } => e = expr,
            // A read that first tests a narrowing that may no longer hold is still that read.
            TypedExpr::Block { stmts, expr, .. } if matches!(stmts.as_slice(), [TypedStmt::Expr(test)] if faults(test)) => e = expr,
            _ => return e,
        }
    }
}

fn faults(test: &TypedExpr) -> bool {
    match test {
        TypedExpr::Fault { .. } => true,
        TypedExpr::If { then_br, else_br, .. } => faults(then_br) || faults(else_br),
        _ => false,
    }
}

/// How a diagnostic names the value an argument expression reads.
fn value_name(ix: &ModIndex<'_>, e: &TypedExpr) -> String {
    match e {
        TypedExpr::LocalGet { slot, .. } => ix.names.get(slot).map(|n| format!("`{}`", n)),
        _ => None,
    }
    .unwrap_or_else(|| "this value".to_string())
}

/// The inline spelling of a record type: its fields without its name.
fn inline_type(t: &Type) -> String {
    match t {
        Type::Object { fields, .. } => {
            let fs: Vec<String> = fields.iter().map(|(k, v)| format!("\"{}\": {}", k, v)).collect();
            format!("{{ {} }}", fs.join(", "))
        }
        Type::Union(ms) => ms.iter().map(inline_type).collect::<Vec<_>>().join(" | "),
        other => other.to_string(),
    }
}

/// The fields in which record `to` differs from `from`, the inline record type that would share a
/// `from` for a function declared to take a `to`, and whether that type leaves fields out: one whose
/// type differs by a record it holds cannot be shared.
fn record_difference(from: &Type, to: &Type) -> (Vec<String>, String, bool) {
    let (Type::Object { fields: from, .. }, Type::Object { fields: to_fields, sealed, .. }) = (unfolded(from), unfolded(to)) else {
        return (Vec::new(), inline_type(to), false);
    };
    let mut differs: Vec<String> = to_fields.iter().filter(|(k, t)| from.get(*k) != Some(t)).map(|(k, _)| format!("`{k}`")).collect();
    differs.extend(from.keys().filter(|k| !to_fields.contains_key(*k)).map(|k| format!("`{k}`")));
    let kept: indexmap::IndexMap<String, Type> = to_fields
        .iter()
        .filter(|(k, t)| from.get(*k) == Some(t) || !names_a_type(t))
        .map(|(k, t)| (k.clone(), t.clone()))
        .collect();
    let left_out = kept.len() < to_fields.len();
    (differs, inline_type(&Type::Object { fields: kept.into(), sealed, name: None }), left_out)
}

fn names_a_type(t: &Type) -> bool {
    match t {
        Type::Named(_) => true,
        Type::Union(ts) | Type::FixedArray(ts) => ts.iter().any(names_a_type),
        Type::Array(t) | Type::Map { value: t, .. } => names_a_type(t),
        Type::Object { fields, .. } => fields.values().any(names_a_type),
        _ => false,
    }
}

fn is_fresh(e: &TypedExpr) -> bool {
    match e {
        TypedExpr::MakeObject { .. } | TypedExpr::MakeArray { .. } => true,
        TypedExpr::Coerce { expr, .. } => is_fresh(expr),
        _ => false,
    }
}

fn takes_record(f: &TypedExpr) -> bool {
    matches!(f, TypedExpr::Function { params, .. } if params.iter().any(|p| lin_check::compat::record_bound_of(&p.ty).is_some()))
}

/// What a specialised body does with copies of nested records of its record parameters.
pub(crate) struct NestedCheck<'a> {
    pass: Pass<'a>,
}

impl<'a> NestedCheck<'a> {
    pub(crate) fn new(main: &'a TypedModule, imports: &'a std::collections::BTreeMap<String, TypedModule>) -> Self {
        set_decls(std::iter::once(main).chain(imports.values()));
        NestedCheck { pass: Pass { main, imports, index: RefCell::new(HashMap::new()), depth: Cell::new(0), call_copies: RefCell::new(Vec::new()), rewritten: RefCell::new(Vec::new()), copy_visiting: RefCell::new(HashSet::new()), current_call: RefCell::new(None), fn_cache: RefCell::new(HashMap::new()), checks: RefCell::new(Vec::new()) } }
    }

    /// What `func`, in the module being compiled, does with the converted copy it is given as its
    /// `idx`th argument: `None` where it may write it, `Some(true)` where it also returns and stores
    /// none of it.
    pub(crate) fn unwritten_copy(&self, func: &TypedExpr, idx: usize, declared: &Type) -> Option<bool> {
        self.pass.copy_visiting.borrow_mut().clear();
        self.pass.depth.set(0);
        let u = self.pass.copy_use(MAIN, func, idx, declared, declared)?;
        (u.write.is_none() && u.passed_unknown.is_none()).then_some(!u.returned && !u.kept)
    }

    /// Whether the function `func` names, in the module `origin`, takes the caller's own record at `idx`.
    pub(crate) fn takes_record(&self, origin: Option<&str>, func: &TypedExpr, idx: usize) -> bool {
        self.pass.takes_caller_record(origin.unwrap_or(MAIN), func, idx)
    }

    /// The first of `func`'s parameters at the positions `records` whose nested copies lose a write.
    /// `func` is specialised from the module `origin` (`None`: the module being compiled), in whose
    /// slots its calls are written.
    pub(crate) fn judge(&self, origin: Option<&str>, func: &TypedExpr, records: &[usize]) -> Option<(String, NestedLoss)> {
        let TypedExpr::Function { params, body, .. } = func else { return None };
        let key = origin.unwrap_or(MAIN);
        let pass = &self.pass;
        pass.copy_visiting.borrow_mut().clear();
        let classify = |f: &TypedExpr| pass.classify(key, f);
        let anon_fn = |f: &TypedExpr| match pass.resolve(key, f) {
            Res::Def { func, bound: 0, .. } => Some(pass.shared_fn(func)),
            _ => None,
        };
        let sub = |f: &TypedExpr, i: usize, r: &Type| pass.judge_call(key, f, i, r);
        let copy_sub = |f: &TypedExpr, i: usize, d: &Type, c: &Type| {
            pass.copy_visiting.borrow_mut().clear();
            pass.copy_use(key, f, i, d, c)
        };
        let returned_copy = |f: &TypedExpr, args: &[TypedExpr]| match pass.resolve(key, f) {
            Res::Def { func, module, bound: 0, .. } => {
                let args: Vec<Type> = args.iter().map(|a| strip_coerce(a).ty()).collect();
                pass.returned_part(&module, func, &args, 0).filter(|(d, n)| is_narrowing(n, d))
            }
            _ => None,
        };
        records.iter().filter_map(|i| params.get(*i)).find_map(|p| {
            judge_nested_copies(body, p, &classify, &anon_fn, &sub, &copy_sub, &returned_copy).map(|loss| (p.name.clone(), loss))
        })
    }
}

/// Diagnostics for every call in `module` that passes a non-fresh array or map as a looser view of
/// itself to a function that might write through it. `imports` holds the modules `module` imports,
/// by import path.
pub fn check_module(module: &TypedModule, imports: &std::collections::BTreeMap<String, TypedModule>) -> Findings {
    set_decls(std::iter::once(module).chain(imports.values()));
    let pass = Pass { main: module, imports, index: RefCell::new(HashMap::new()), depth: Cell::new(0), copy_visiting: RefCell::new(HashSet::new()), current_call: RefCell::new(None), fn_cache: RefCell::new(HashMap::new()), checks: RefCell::new(Vec::new()), call_copies: RefCell::new(Vec::new()), rewritten: RefCell::new(Vec::new()) };
    let mut out = Vec::new();
    pass.check_module(MAIN, &mut out);
    pass.check_narrowed_copies(MAIN, &mut out);
    Findings { diagnostics: out, checks: pass.checks.into_inner(), call_copies: pass.call_copies.into_inner() }
}

pub struct Findings {
    pub diagnostics: Vec<Diagnostic>,
    pub checks: Vec<RuntimeCheck>,
    /// The record types that a function value the compiler cannot trace converts wider records to.
    pub call_copies: Vec<Type>,
}

/// A dynamic argument that a call stores into a container of `to`.
pub struct RuntimeCheck {
    span: lin_common::Span,
    to: Type,
    /// The named types of `to`, where the value's kind does not show that it fits.
    shape: Option<Vec<(String, Type)>>,
    /// The argument is a tuple that the callee keeps: give it a list of type `to` instead.
    copy: Option<ListCopy>,
}

/// How a tuple argument is made into a list of its own.
#[derive(Clone, Copy)]
enum ListCopy {
    /// The list's representation differs from the tuple's, so converting makes a new one.
    Converted,
    /// The representation is the tuple's: the elements are spread into a new list.
    Spread,
}

/// `a.erase_lambda_sets() == b.erase_lambda_sets()`, rebuilding no more of two function types than
/// it takes to tell them apart.
fn same_without_lambda_sets(a: &Type, b: &Type) -> bool {
    let same = |a: &Type, b: &Type| a.erase_lambda_sets() == b.erase_lambda_sets();
    match (a, b) {
        (Type::Function { params, ret, required, .. }, Type::Function { params: ps, ret: r, required: q, .. }) => {
            required == q && params.len() == ps.len() && params.iter().zip(ps).all(|(a, b)| same(a, b)) && same(ret, r)
        }
        _ => same(a, b),
    }
}

/// Check each such argument where the call makes it, as `a[0] = v` checks `v`. The argument keeps its type.
pub fn insert_checks(module: &mut TypedModule, imports: &std::collections::BTreeMap<String, TypedModule>, checks: &[RuntimeCheck]) {
    // The type a generic check is instantiated at may name any declared type.
    let declared: Vec<(String, Type)> = std::iter::once(&*module)
        .chain(imports.values())
        .flat_map(|m| &m.decls)
        .filter(|(_, params, _)| params.is_empty())
        .map(|(n, _, body)| (n.clone(), body.clone()))
        .collect();
    fn name_types(e: &mut TypedExpr, declared: &[(String, Type)]) {
        lin_check::typed_ir::for_each_child_mut(e, &mut |c| name_types(c, declared));
        if let TypedExpr::FromJson { check: true, target, named_defs, .. } = e {
            if target.contains_type_var() {
                *named_defs = declared.to_vec();
            }
        }
    }
    fn visit(e: &mut TypedExpr, checks: &[RuntimeCheck]) {
        lin_check::typed_ir::for_each_child_mut(e, &mut |c| visit(c, checks));
        // A function body that goes into its declared return as a copy says so, for the callers that
        // inline the body.
        if let TypedExpr::Function { body, ret_type, .. } = e {
            let from = body.ty();
            if crate::lower::needs_own_copy(&from, ret_type) {
                let span = body.span();
                let value = std::mem::replace(body.as_mut(), TypedExpr::NullLit(span));
                **body = TypedExpr::Coerce { expr: Box::new(value), from, to: ret_type.clone(), span };
            }
        }
        let TypedExpr::Call { func, args, result_type, .. } = e else { return };
        // A generic argument that may be handed back is taken at the type the call gives the result,
        // which a function that is not specialised does not convert to itself.
        if let Type::Function { params, ret, .. } = func.ty() {
            for (a, p) in args.iter_mut().zip(&params) {
                let from = a.ty_ref().into_owned();
                if matches!(p, Type::TypeVar(n) if *n != u32::MAX) && *p == *ret && crate::lower::needs_own_copy(&from, result_type) {
                    let span = a.span();
                    let value = std::mem::replace(a, TypedExpr::NullLit(span));
                    *a = TypedExpr::Coerce { expr: Box::new(value), from, to: result_type.clone(), span };
                }
            }
        }
        for a in args.iter_mut() {
            let span = strip_coerce(a).span();
            let Some(check) = checks.iter().find(|c| c.span == span) else { continue };
            let from = a.ty_ref().into_owned();
            let value = std::mem::replace(a, TypedExpr::NullLit(span));
            if let Some(copy) = check.copy {
                let tuple = strip_coerce(&value).clone();
                let to = check.to.clone();
                *a = match copy {
                    ListCopy::Converted => TypedExpr::Coerce { from: tuple.ty(), expr: Box::new(tuple), to, span },
                    ListCopy::Spread => TypedExpr::MakeArray { elements: Vec::new(), spreads: vec![(0, tuple)], ty: to, span },
                };
                continue;
            }
            let value = match &check.shape {
                Some(named_defs) => TypedExpr::FromJson {
                    check: true,
                    tested: false,
                    target: check.to.clone(),
                    value: Box::new(value),
                    result_type: from.clone(),
                    named_defs: named_defs.clone(),
                    span,
                },
                None => value,
            };
            let checked = TypedExpr::Coerce { expr: Box::new(value), from: from.clone(), to: check.to.clone(), span };
            *a = TypedExpr::Coerce { expr: Box::new(checked), from: check.to.clone(), to: from, span };
        }
    }
    for s in &mut module.statements {
        match s {
            TypedStmt::Val { value, .. }
            | TypedStmt::Var { value, .. }
            | TypedStmt::Destructure { value, .. }
            | TypedStmt::ArrayDestructure { value, .. } => {
                visit(value, checks);
                name_types(value, &declared);
            }
            TypedStmt::Expr(e) => {
                visit(e, checks);
                name_types(e, &declared);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod same_without_lambda_sets_tests {
    use super::*;
    use lin_check::types::LambdaSet;

    #[test]
    fn agrees_with_erasing_both_sides() {
        let function = |params: Vec<Type>, ret: Type, required: usize, opaque: bool| Type::Function {
            params,
            ret: Box::new(ret),
            required,
            lset: LambdaSet::Top,
            opaque,
        };
        let inner = |opaque| function(vec![Type::Int32], Type::Str, 1, opaque);
        let types = [
            Type::Int32,
            Type::Array(Box::new(inner(true))),
            function(vec![], Type::Null, 0, false),
            function(vec![Type::Int32], Type::Null, 1, false),
            function(vec![Type::Int32], Type::Null, 0, false),
            function(vec![Type::Int32], Type::Str, 1, true),
            function(vec![Type::Str], Type::Null, 1, false),
            function(vec![inner(true)], Type::Null, 1, false),
            function(vec![inner(false)], Type::Null, 1, true),
            function(vec![Type::Int32, Type::Str], inner(true), 2, false),
        ];
        for a in &types {
            for b in &types {
                assert_eq!(same_without_lambda_sets(a, b), a.erase_lambda_sets() == b.erase_lambda_sets(), "{a:?} {b:?}");
            }
        }
    }
}
