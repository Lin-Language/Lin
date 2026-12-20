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

use crate::anon_safety::{container_pair, judge, record_is_exact, set_decls, view_is_exact, Callee, RejectReason, Verdict};
use lin_check::typed_ir::{TypedExpr, TypedModule, TypedParam, TypedStmt, TypedStringPart};
use lin_check::types::Type;
use lin_common::Diagnostic;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

const MAIN: &str = "";

#[derive(Default)]
struct ModIndex<'a> {
    fns: HashMap<usize, &'a TypedExpr>,
    aliases: HashMap<usize, usize>,
    imports: HashMap<usize, (String, String)>,
    names: HashMap<usize, String>,
}

fn index_expr<'a>(e: &'a TypedExpr, ix: &mut ModIndex<'a>) {
    if let TypedExpr::Function { params, .. } = e {
        for p in params {
            ix.names.insert(p.slot, p.name.clone());
        }
    }
    if let TypedExpr::Block { stmts, .. } = e {
        for s in stmts {
            index_stmt(s, ix);
        }
    }
    for_each_child(e, &mut |c| index_expr(c, ix));
}

fn index_stmt<'a>(s: &'a TypedStmt, ix: &mut ModIndex<'a>) {
    match s {
        TypedStmt::Val { slot, name, value, .. } | TypedStmt::Var { slot, name, value, .. } => {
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
            for (n, slot, _) in fields {
                ix.names.insert(*slot, n.clone());
            }
            index_expr(value, ix);
        }
        TypedStmt::ArrayDestructure { value, .. } => index_expr(value, ix),
        TypedStmt::Expr(e) => index_expr(e, ix),
        TypedStmt::ForeignImport { .. } => {}
    }
}

/// Every direct child expression of `expr`, including statement values and branch bodies.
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
        TypedExpr::Is { expr, .. } | TypedExpr::Has { expr, .. } => f(expr),
        TypedExpr::Return { value, .. } => f(value),
        _ => {}
    }
}

enum Res<'a> {
    /// A library function: module path and name.
    Std(String, String),
    /// A function whose body is known, in the module with this key.
    Def { name: String, func: &'a TypedExpr, module: String },
    Unknown,
}

struct Pass<'a> {
    main: &'a TypedModule,
    imports: &'a HashMap<String, TypedModule>,
    index: RefCell<HashMap<String, Rc<ModIndex<'a>>>>,
    depth: Cell<usize>,
}

impl<'a> Pass<'a> {
    fn module(&self, key: &str) -> Option<&'a TypedModule> {
        if key == MAIN { Some(self.main) } else { self.imports.get(key) }
    }

    fn index_of(&self, key: &str) -> Rc<ModIndex<'a>> {
        if let Some(ix) = self.index.borrow().get(key) {
            return ix.clone();
        }
        let mut ix = ModIndex::default();
        if let Some(m) = self.module(key) {
            for s in &m.statements {
                index_stmt(s, &mut ix);
            }
        }
        let ix = Rc::new(ix);
        self.index.borrow_mut().insert(key.to_string(), ix.clone());
        ix
    }

    fn resolve(&self, key: &str, func: &TypedExpr) -> Res<'a> {
        let TypedExpr::LocalGet { slot, ty, .. } = func else { return Res::Unknown };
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
            return Res::Def { name, func: f, module: key.to_string() };
        }
        let Some((path, name)) = ix.imports.get(&slot) else { return Res::Unknown };
        if path.starts_with("std/") {
            return Res::Std(path.clone(), name.clone());
        }
        let Some(m) = self.imports.get(path) else { return Res::Unknown };
        let want = ty.erase_lambda_sets();
        let mut found: Vec<&'a TypedExpr> = m
            .statements
            .iter()
            .filter_map(|s| match s {
                TypedStmt::Val { name: Some(n), value: v @ TypedExpr::Function { .. }, .. } if n == name => Some(v),
                _ => None,
            })
            .collect();
        if found.len() > 1 {
            found.retain(|f| f.ty().erase_lambda_sets() == want);
        }
        match found.as_slice() {
            [f] => Res::Def { name: name.clone(), func: f, module: path.clone() },
            _ => Res::Unknown,
        }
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
        let Res::Def { func: def, module, .. } = self.resolve(key, func) else { return None };
        if self.depth.get() >= 4 {
            return None;
        }
        self.depth.set(self.depth.get() + 1);
        let v = self.judge_def(&module, def, idx, real);
        self.depth.set(self.depth.get() - 1);
        v
    }

    fn judge_def(&self, module: &str, def: &TypedExpr, idx: usize, real: &Type) -> Option<Verdict> {
        let TypedExpr::Function { params, body, .. } = def else { return None };
        let classify = |f: &TypedExpr| self.classify(module, f);
        let anon_fn = |f: &TypedExpr| match self.resolve(module, f) {
            Res::Def { func, .. } => Some(func.clone()),
            _ => None,
        };
        let sub = |f: &TypedExpr, i: usize, r: &Type| self.judge_call(module, f, i, r);
        Some(judge(params, body, &[(idx, real.clone())], &classify, &anon_fn, &sub))
    }

    fn check_module(&self, key: &str, out: &mut Vec<Diagnostic>) {
        let Some(m) = self.module(key) else { return };
        let ix = self.index_of(key);
        for s in &m.statements {
            match s {
                TypedStmt::Val { value, .. } | TypedStmt::Var { value, .. } => self.walk(key, &ix, value, out),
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
                            if kept && into_param && !args.iter().any(|a| holds(&a.ty(), &param.ty)) {
                                *found = Some(format!("'{}'", name));
                            }
                        }
                    }
                    Res::Def { func: TypedExpr::Function { params, body, .. }, module: callee_module, .. } if this.depth.get() < 4 => {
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
        let Res::Def { name, func: def, module } = self.resolve(key, func) else { return };
        let TypedExpr::Function { params, body, .. } = def else { return };
        for (j, p) in params.iter().enumerate() {
            let Some(declared @ Type::Object { .. }) = lin_check::compat::hidden_view(&p.ty) else { continue };
            let Some(arg) = args.get(j) else { continue };
            let mut inner = arg;
            while let TypedExpr::Coerce { expr, .. } = inner {
                inner = expr;
            }
            let real = inner.ty();
            if real.contains_type_var() || !matches!(real, Type::Object { .. } | Type::Named(_)) || record_is_exact(&declared, &real) {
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

    fn walk(&self, key: &str, ix: &ModIndex<'a>, e: &TypedExpr, out: &mut Vec<Diagnostic>) {
        if let TypedExpr::Call { func, args, .. } = e {
            self.check_stored_params(key, ix, func, args, out);
            if let Type::Function { params, .. } = func.ty() {
                for (i, a) in args.iter().enumerate() {
                    if let Some(p) = params.get(i) {
                        self.check_arg(key, ix, func, i, a, p, out);
                    }
                }
            }
        }
        for_each_child(e, &mut |c| self.walk(key, ix, c, out));
    }

    #[allow(clippy::too_many_arguments)]
    fn check_arg(&self, key: &str, ix: &ModIndex<'a>, func: &TypedExpr, idx: usize, arg: &TypedExpr, param: &Type, out: &mut Vec<Diagnostic>) {
        let mut inner = arg;
        while let TypedExpr::Coerce { expr, .. } = inner {
            inner = expr;
        }
        if is_fresh(inner) {
            return;
        }
        let arg_ty = inner.ty();
        let Some((declared, real)) = container_pair(param, &arg_ty) else { return };
        if view_is_exact(&declared, &real) {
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
                Some((writes, _)) if writes.contains(&idx) => Some(Verdict::Reject(crate::anon_safety::Reject {
                    param: String::new(),
                    reason: RejectReason::Passed { callee: name, path: String::new(), declared: declared.clone(), caller: real.clone() },
                    span,
                })),
                Some((_, keeps)) if keeps.contains(&idx) => Some(Verdict::Copy),
                Some(_) => Some(Verdict::Share),
            },
            Res::Def { func: def, module, .. } => {
                self.depth.set(0);
                self.judge_def(&module, def, idx, &real)
            }
            Res::Unknown => None,
        };
        let shown = |t: &Type| t.to_string();
        let copy_help = format!(
            "declare {who} as `{decl}`, or pass a copy typed `{decl}` (`val copy: {decl} = {spread}`; writes then reach the copy, not {who})",
            spread = if matches!(declared, Type::Map { .. }) { format!("{{ ...{} }}", copy_of) } else { format!("[...{}]", copy_of) },
            who = who,
            decl = shown(&declared)
        );
        let held = format!("{} is a {}", who, shown(&real));
        let diag = match verdict {
            Some(Verdict::Share) => return,
            Some(Verdict::Reject(r)) => {
                let name = if r.param.is_empty() { "the argument".to_string() } else { r.param.clone() };
                let param = format!("`{}`", name);
                let what = match &r.reason {
                    RejectReason::WriteToCopy { path, declared: d, caller: c } => format!(
                        "{} writes `{}{}` into an element that is a copy typed `{}` of the `{}` held by {}, so the write would not reach {}",
                        callee, name, path, d, c, who, who
                    ),
                    RejectReason::Write { path, declared: d, .. } => format!(
                        "{} writes `{}{}` as {}, which could store a value {} cannot hold",
                        callee, name, path, shown(d), who
                    ),
                    RejectReason::Passed { callee: c, .. } => {
                        format!("{} passes {} to '{}', which writes through it", callee, param, c)
                    }
                    RejectReason::WriteAndEscape => {
                        format!("{} writes through {} and also keeps or returns it", callee, param)
                    }
                    RejectReason::Unprovable => format!("{} writes through {} in a way that cannot be proved safe", callee, param),
                };
                Diagnostic::error(span, format!("{}, but {}", held, what))
            }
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

fn is_fresh(e: &TypedExpr) -> bool {
    match e {
        TypedExpr::MakeObject { .. } | TypedExpr::MakeArray { .. } => true,
        TypedExpr::Coerce { expr, .. } => is_fresh(expr),
        _ => false,
    }
}

/// Diagnostics for every call in `module` that passes a non-fresh array or map as a looser view of
/// itself to a function that might write through it. `imports` holds the modules `module` imports,
/// by import path.
pub fn check_module(module: &TypedModule, imports: &HashMap<String, TypedModule>) -> Vec<Diagnostic> {
    set_decls(std::iter::once(module).chain(imports.values()));
    let pass = Pass { main: module, imports, index: RefCell::new(HashMap::new()), depth: Cell::new(0) };
    let mut out = Vec::new();
    pass.check_module(MAIN, &mut out);
    out
}
