//! Safety of sharing a caller's record with an anonymous record parameter.
//!
//! A call to a function whose parameter is an inline record type (`(a: { "balance": Int32 })`) is
//! specialised to the caller's layout, so the body reads and writes the caller's record in place.
//! The body was checked against the DECLARED type, which can be wider or looser than the caller's
//! type: a write the declared type allows (`d["title"] = 42` through `Int32 | String`, `a["in"] = {
//! "balance": 5 }` through a narrower nested record) would put a value of the wrong type or shape
//! into the caller's record. This pass walks the body once per layout and decides:
//!
//! - `Share`: every use of the parameter is safe at the caller's layout;
//! - `Copy`: some use cannot be proved safe but the function never writes through the parameter, so
//!   the caller's record is copied into the declared type instead (nothing is lost);
//! - `Reject`: a write could store a mistyped value, or the function both writes and lets the
//!   parameter escape, where a copy would silently lose the write.
//!
//! A field whose declared type equals the caller's is "exact": any use is safe. A field whose types
//! differ is a "view": reads are safe, but it must not be written, stored, returned or aliased
//! into something that is.

use lin_check::typed_ir::{TypedExpr, TypedMatchPattern, TypedParam, TypedPattern, TypedStmt, TypedStringPart};
use lin_check::types::Type;
use lin_common::Span;
use std::collections::HashMap;

/// What a call does with a record argument, as far as the caller of `judge` can tell.
#[derive(Debug, Clone)]
pub enum Callee {
    /// Never writes through its arguments (a library function that only reads).
    ReadOnly,
    /// A function with an anonymous record parameter: it is judged on its own at the layout it receives.
    Anon,
    /// Writes through its argument; the name is for diagnostics.
    Mutating(String),
    /// Not known.
    Unknown,
}

#[derive(Debug, Clone)]
pub enum Verdict {
    Share,
    Copy,
    Reject(Reject),
}

#[derive(Debug, Clone)]
pub struct Reject {
    pub param: String,
    pub reason: RejectReason,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub enum RejectReason {
    /// A write to `path` whose declared type differs from the caller's.
    Write { path: String, declared: Type, caller: Type },
    /// A differently typed part is passed to a function that writes through its argument.
    Passed { callee: String, path: String, declared: Type, caller: Type },
    /// The function writes through the parameter and also lets a differently typed part of it escape.
    WriteAndEscape,
    /// A runtime-keyed or pattern-matched use of a differently typed part, beside a write.
    Unprovable,
}

#[derive(Clone)]
enum Kind {
    Plain,
    /// Derived from a parameter and typed identically at the caller: any use is safe.
    Exact,
    /// Derived from a parameter, declared `.0` but really `.1` at the caller, reached through `.2`.
    View(Type, Type, String),
}

/// True when a value of this type can be written through (a record, array, map, ...), as opposed to
/// an immutable value that is read by copying it.
fn is_container(t: &Type) -> bool {
    match t {
        Type::Object { .. }
        | Type::Array(_)
        | Type::FixedArray(_)
        | Type::Map { .. }
        | Type::Shared(_)
        | Type::Iterator(_)
        | Type::Stream(_) => true,
        Type::Union(ts) => ts.iter().any(is_container),
        _ => false,
    }
}

/// True when the caller's record type `l` carries every field of the declared record type `p` at the
/// same type, plus possibly more. Writing a field of such a value is as safe as at an identical type;
/// only replacing the whole value (a write to the slot that holds it) is not.
fn only_wider(p: &Type, l: &Type) -> bool {
    match (p, l) {
        (Type::Object { fields: pf, .. }, Type::Object { fields: lf, .. }) => pf.iter().all(|(k, t)| lf.get(k) == Some(t)),
        _ => false,
    }
}

/// True when `p` declares a container field that the caller's `l` types differently other than by
/// carrying extra fields.
fn hides_unsafe(p: &Type, l: &Type) -> bool {
    match (p, l) {
        (Type::Object { fields: pf, .. }, Type::Object { fields: lf, .. }) => pf
            .iter()
            .any(|(k, t)| lf.get(k).is_some_and(|lt| lt != t && is_container(t) && !only_wider(t, lt))),
        _ => true,
    }
}

fn pattern_slots(p: &TypedPattern, out: &mut Vec<usize>) {
    match p {
        TypedPattern::Binding(s, _, _) => out.push(*s),
        TypedPattern::Object { fields, rest, .. } => {
            for f in fields {
                if let Some(s) = f.binding_slot {
                    out.push(s);
                }
                if let Some(t) = &f.type_test {
                    pattern_slots(t, out);
                }
            }
            out.extend(rest.iter().copied());
        }
        TypedPattern::Array { elements, rest, .. } => {
            for e in elements {
                pattern_slots(e, out);
            }
            out.extend(rest.iter().copied());
        }
        _ => {}
    }
}

struct Walker<'a> {
    classify: &'a dyn Fn(&TypedExpr) -> Callee,
    env: HashMap<usize, Kind>,
    param: String,
    reject: Option<Reject>,
    escaped: bool,
    opaque: bool,
    may_write: bool,
    any_write: bool,
    /// The body assigns an element or field of something, whether or not it is reachable from a parameter.
    any_index_set: bool,
}

impl Walker<'_> {
    fn merge(a: Kind, b: Kind) -> Kind {
        match (a, b) {
            (Kind::Plain, k) | (k, Kind::Plain) => k,
            (v @ Kind::View(..), _) | (_, v @ Kind::View(..)) => v,
            (Kind::Exact, Kind::Exact) => Kind::Exact,
        }
    }

    fn escape(&mut self, k: &Kind) {
        if matches!(k, Kind::View(..)) {
            self.escaped = true;
        }
    }

    fn norm(k: Kind, ty: &Type) -> Kind {
        if is_container(ty) { k } else { Kind::Plain }
    }

    fn project(&mut self, k: Kind, sel: Option<&str>, result_ty: &Type) -> Kind {
        match k {
            Kind::Plain => Kind::Plain,
            Kind::Exact => Self::norm(Kind::Exact, result_ty),
            Kind::View(p, l, path) => {
                let (pf, lf, seg) = match (&p, &l, sel) {
                    (Type::Object { fields: pf, .. }, Type::Object { fields: lf, .. }, Some(f)) => {
                        match (pf.get(f), lf.get(f)) {
                            (Some(a), Some(b)) => (a.clone(), b.clone(), format!("[\"{}\"]", f)),
                            _ => {
                                self.opaque = true;
                                return Kind::Plain;
                            }
                        }
                    }
                    (Type::Array(a), Type::Array(b), _) => ((**a).clone(), (**b).clone(), "[..]".to_string()),
                    (Type::Map { value: a, .. }, Type::Map { value: b, .. }, _) => ((**a).clone(), (**b).clone(), "[..]".to_string()),
                    _ => {
                        self.opaque = true;
                        return Kind::Plain;
                    }
                };
                if pf == lf || only_wider(&pf, &lf) {
                    Self::norm(Kind::Exact, &pf)
                } else if !is_container(&pf) {
                    Kind::Plain
                } else {
                    Kind::View(pf, lf, format!("{}{}", path, seg))
                }
            }
        }
    }

    fn set_slot(&mut self, k: &Kind, sel: Option<&str>, span: Span) {
        match k {
            Kind::Plain => {}
            Kind::Exact => {
                self.may_write = true;
                self.any_write = true;
            }
            Kind::View(p, l, path) => {
                self.any_write = true;
                let slots = match (p, l, sel) {
                    (Type::Object { fields: pf, .. }, Type::Object { fields: lf, .. }, Some(f)) => {
                        match (pf.get(f), lf.get(f)) {
                            (Some(a), Some(b)) => Some((a.clone(), b.clone(), format!("{}[\"{}\"]", path, f))),
                            _ => None,
                        }
                    }
                    (Type::Array(a), Type::Array(b), _) => Some(((**a).clone(), (**b).clone(), format!("{}[..]", path))),
                    (Type::Map { value: a, .. }, Type::Map { value: b, .. }, _) => Some(((**a).clone(), (**b).clone(), format!("{}[..]", path))),
                    _ => None,
                };
                match slots {
                    Some((pd, ld, full)) => {
                        if pd == ld {
                            self.may_write = true;
                        } else if self.reject.is_none() {
                            self.reject = Some(Reject {
                                param: self.param.clone(),
                                reason: RejectReason::Write { path: full, declared: pd, caller: ld },
                                span,
                            });
                        }
                    }
                    None => {
                        self.opaque = true;
                        self.may_write = true;
                    }
                }
            }
        }
    }

    fn eval(&mut self, e: &TypedExpr) -> Kind {
        let k = self.eval_inner(e);
        Self::norm(k, &e.ty())
    }

    fn eval_all<'a>(&mut self, es: impl IntoIterator<Item = &'a TypedExpr>) {
        for e in es {
            let k = self.eval(e);
            self.escape(&k);
        }
    }

    fn key_sel(key: &TypedExpr) -> Option<&str> {
        match key {
            TypedExpr::StringLit(s, _, _) => Some(s.as_str()),
            _ => None,
        }
    }

    fn eval_inner(&mut self, e: &TypedExpr) -> Kind {
        match e {
            TypedExpr::LocalGet { slot, .. } => self.env.get(slot).cloned().unwrap_or(Kind::Plain),
            TypedExpr::FieldGet { object, field, result_type, .. } => {
                let k = self.eval(object);
                self.project(k, Some(field), result_type)
            }
            TypedExpr::Index { object, key, result_type, .. } => {
                let k = self.eval(object);
                let kk = self.eval(key);
                self.escape(&kk);
                match (&k, Self::key_sel(key)) {
                    (Kind::View(Type::Object { .. }, _, _), None) => {
                        self.opaque = true;
                        Kind::Plain
                    }
                    (_, sel) => self.project(k, sel, result_type),
                }
            }
            TypedExpr::IndexSet { object, key, value, span, .. } => {
                self.any_index_set = true;
                let ko = self.eval(object);
                let kk = self.eval(key);
                self.escape(&kk);
                let kv = self.eval(value);
                self.escape(&kv);
                match (&ko, Self::key_sel(key)) {
                    (Kind::View(Type::Object { .. }, _, _), None) => {
                        self.opaque = true;
                        self.may_write = true;
                        self.any_write = true;
                    }
                    (_, sel) => self.set_slot(&ko, sel, *span),
                }
                Kind::Plain
            }
            TypedExpr::Call { func, args, span, .. } => {
                let kf = self.eval(func);
                self.escape(&kf);
                let callee = (self.classify)(func);
                let param_tys: Vec<Type> = match func.ty() {
                    Type::Function { params, .. } => params,
                    _ => Vec::new(),
                };
                for (i, a) in args.iter().enumerate() {
                    let k = self.eval(a);
                    // A record handed to a record parameter is either laid out as that parameter
                    // declares (so the callee's writes fit) or copied into it.
                    let callee = if matches!(param_tys.get(i), Some(Type::Object { .. })) { Callee::Anon } else { callee.clone() };
                    match (&k, &callee) {
                        (Kind::Plain, _) | (_, Callee::ReadOnly) => {}
                        (Kind::Exact, _) | (_, Callee::Anon) => self.may_write = true,
                        (Kind::View(p, l, path), Callee::Mutating(name)) => {
                            self.any_write = true;
                            if self.reject.is_none() {
                                self.reject = Some(Reject {
                                    param: self.param.clone(),
                                    reason: RejectReason::Passed { callee: name.clone(), path: path.clone(), declared: p.clone(), caller: l.clone() },
                                    span: *span,
                                });
                            }
                        }
                        (Kind::View(..), Callee::Unknown) => {
                            self.opaque = true;
                            self.may_write = true;
                        }
                    }
                }
                Kind::Plain
            }
            TypedExpr::Block { stmts, expr, .. } => {
                for s in stmts {
                    self.stmt(s);
                }
                self.eval(expr)
            }
            TypedExpr::LocalSet { value, .. } => {
                let k = self.eval(value);
                self.escape(&k);
                Kind::Plain
            }
            TypedExpr::If { cond, then_br, else_br, .. } => {
                let kc = self.eval(cond);
                self.escape(&kc);
                let a = self.eval(then_br);
                let b = self.eval(else_br);
                Self::merge(a, b)
            }
            TypedExpr::Match { scrutinee, arms, .. } => {
                let ks = self.eval(scrutinee);
                let mut out = Kind::Plain;
                for arm in arms {
                    let mut slots = Vec::new();
                    match &arm.pattern {
                        TypedMatchPattern::Is(p) | TypedMatchPattern::Has(p) => pattern_slots(p, &mut slots),
                        TypedMatchPattern::Else => {}
                    }
                    match &ks {
                        Kind::Exact => {
                            for s in &slots {
                                self.env.insert(*s, Kind::Exact);
                            }
                        }
                        Kind::View(..) => {
                            self.opaque = true;
                            self.escaped = true;
                        }
                        Kind::Plain => {}
                    }
                    if let Some(g) = &arm.guard {
                        let kg = self.eval(g);
                        self.escape(&kg);
                    }
                    let kb = self.eval(&arm.body);
                    out = Self::merge(out, kb);
                }
                out
            }
            TypedExpr::Function { params, body, .. } => {
                for p in params {
                    if let Some(d) = &p.default {
                        let k = self.eval(d);
                        self.escape(&k);
                    }
                }
                let k = self.eval(body);
                self.escape(&k);
                Kind::Plain
            }
            TypedExpr::Return { value, .. } => {
                let k = self.eval(value);
                self.escape(&k);
                Kind::Plain
            }
            TypedExpr::Coerce { expr, .. } => self.eval(expr),
            TypedExpr::BinaryOp { left, right, .. } => {
                let a = self.eval(left);
                let b = self.eval(right);
                Self::merge(a, b)
            }
            TypedExpr::UnaryOp { operand, .. } => self.eval(operand),
            TypedExpr::Is { expr, .. } | TypedExpr::Has { expr, .. } => {
                self.eval(expr);
                Kind::Plain
            }
            TypedExpr::FromJson { value, .. } => {
                let k = self.eval(value);
                self.escape(&k);
                Kind::Plain
            }
            TypedExpr::MakeObject { fields, spreads, computed_fields, .. } => {
                self.eval_all(fields.iter().map(|(_, v)| v));
                for sp in spreads {
                    let k = self.eval(sp);
                    // A spread copies the fields, not the record: only a container field the caller
                    // types differently (beyond extra fields) stays reachable through the copy.
                    if let Kind::View(p, l, _) = &k {
                        if hides_unsafe(p, l) {
                            self.escaped = true;
                        }
                    }
                }
                for (k, v) in computed_fields {
                    self.eval_all([k, v]);
                }
                Kind::Plain
            }
            TypedExpr::MakeArray { elements, spreads, .. } => {
                self.eval_all(elements.iter());
                self.eval_all(spreads.iter().map(|(_, s)| s));
                Kind::Plain
            }
            TypedExpr::StringInterp { parts, .. } => {
                for p in parts {
                    if let TypedStringPart::Expr(e) = p {
                        self.eval(e);
                    }
                }
                Kind::Plain
            }
            _ => Kind::Plain,
        }
    }

    fn stmt(&mut self, s: &TypedStmt) {
        match s {
            TypedStmt::Val { slot, value, .. } => {
                let k = self.eval(value);
                if !matches!(k, Kind::Plain) {
                    self.env.insert(*slot, k);
                }
            }
            TypedStmt::Var { slot, value, .. } => {
                let k = self.eval(value);
                match k {
                    Kind::View(..) => {
                        self.escaped = true;
                        self.opaque = true;
                    }
                    Kind::Exact => {
                        self.env.insert(*slot, Kind::Exact);
                    }
                    Kind::Plain => {}
                }
            }
            TypedStmt::Destructure { value, obj_ty, fields, rest, .. } => {
                let k = self.eval(value);
                let _ = obj_ty;
                for (name, slot, fty) in fields {
                    let fk = self.project(k.clone(), Some(name), fty);
                    if !matches!(fk, Kind::Plain) {
                        self.env.insert(*slot, fk);
                    }
                }
                if rest.is_some() && matches!(k, Kind::View(..)) {
                    self.escaped = true;
                    self.opaque = true;
                }
            }
            TypedStmt::ArrayDestructure { value, elements, rest, .. } => {
                let k = self.eval(value);
                for (_, slot, ety) in elements {
                    let ek = self.project(k.clone(), None, ety);
                    if !matches!(ek, Kind::Plain) {
                        self.env.insert(*slot, ek);
                    }
                }
                if rest.is_some() && matches!(k, Kind::View(..)) {
                    self.escaped = true;
                    self.opaque = true;
                }
            }
            TypedStmt::Expr(e) => {
                let k = self.eval(e);
                let _ = k;
            }
            _ => {}
        }
    }
}

/// Decide whether `body` (of a function with `params`) may share each caller record in `layouts`
/// (`(param index, the caller's record type)`) under the declared parameter types.
pub fn judge(params: &[TypedParam], body: &TypedExpr, layouts: &[(usize, Type)], classify: &dyn Fn(&TypedExpr) -> Callee) -> Verdict {
    let mut env: HashMap<usize, Kind> = HashMap::new();
    let mut any_view = false;
    let mut name = String::new();
    for (i, caller) in layouts {
        let Some(p) = params.get(*i) else { continue };
        let (Type::Object { fields: pf, .. }, Type::Object { fields: lf, .. }) = (&p.ty, caller) else { continue };
        let differs = pf.iter().any(|(k, t)| lf.get(k) != Some(t));
        if differs {
            any_view = true;
            if name.is_empty() {
                name = p.name.clone();
            }
            env.insert(p.slot, Kind::View(p.ty.clone(), caller.clone(), String::new()));
        } else {
            env.insert(p.slot, Kind::Exact);
        }
    }
    if !any_view {
        return Verdict::Share;
    }
    let mut w = Walker { classify, env, param: name, reject: None, escaped: false, opaque: false, may_write: false, any_write: false, any_index_set: false };
    let top = w.eval(body);
    w.escape(&top);
    if let Some(r) = w.reject {
        return Verdict::Reject(r);
    }
    if w.opaque && w.any_write || w.escaped && (w.may_write || w.any_index_set) {
        let reason = if w.opaque { RejectReason::Unprovable } else { RejectReason::WriteAndEscape };
        return Verdict::Reject(Reject { param: w.param, reason, span: body.span() });
    }
    if w.escaped || w.opaque {
        Verdict::Copy
    } else {
        Verdict::Share
    }
}
