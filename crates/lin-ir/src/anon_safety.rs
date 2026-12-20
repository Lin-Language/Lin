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
use std::collections::{HashMap, HashSet};

/// What a call does with a record argument, as far as the caller of `judge` can tell.
#[derive(Debug, Clone)]
pub enum Callee {
    /// Never writes through its arguments (a library function that only reads).
    ReadOnly,
    /// A function with an anonymous record parameter: it is judged on its own at the layout it receives.
    Anon,
    /// A library function that writes through the arguments at `writes` and keeps or returns those at
    /// `keeps`; it only reads the rest. The name is for diagnostics.
    Library { name: String, writes: &'static [usize], keeps: &'static [usize] },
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
    /// A write to a record `path` reached through an array or map whose element the caller types with
    /// more fields than the parameter declares: the function is given a copy of the element, so the
    /// write would never reach the caller's record.
    WriteToCopy { path: String, declared: Type, caller: Type },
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
    /// A record literal built here whose fields hold parameter-derived values.
    Cell(Vec<(String, Kind)>),
    /// An array literal built here whose elements hold parameter-derived values.
    Elems(Box<Kind>),
    /// A value whose static type is the hidden parameter itself (the caller's own record type): it has
    /// exactly the caller's layout wherever it flows, so returning, storing or passing it on needs no
    /// conversion. Reads and writes through it behave as through the kind inside.
    AtT(Box<Kind>),
    /// A record element of a looser array or map view whose layout differs from the caller's: it is a
    /// copy, so reads are safe and a write to it is lost. Declared `.0`, the caller's `.1`, reached through `.2`.
    Copied(Type, Type, String),
}

/// The type parameter a generic parameter type holds as the element of an array or map.
fn element_type_param(t: &Type) -> Option<u32> {
    match t {
        Type::Array(e) | Type::Map { value: e, .. } => match &**e {
            Type::TypeVar(t) if *t != u32::MAX => Some(*t),
            _ => None,
        },
        Type::Union(ms) => ms.iter().find_map(element_type_param),
        _ => None,
    }
}

fn strip_t(k: Kind) -> Kind {
    match k {
        Kind::AtT(k) => strip_t(*k),
        k => k,
    }
}

fn contains_view(k: &Kind) -> bool {
    match k {
        Kind::View(..) => true,
        Kind::Cell(fs) => fs.iter().any(|(_, k)| contains_view(k)),
        Kind::Elems(k) => contains_view(k),
        Kind::AtT(_) => false,
        _ => false,
    }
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
        Type::TypeVar(id) => lin_check::compat::record_bound(*id).is_some(),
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

fn is_view_container(t: &Type) -> bool {
    matches!(t, Type::Array(_) | Type::Map { .. })
}

fn without_null(t: &Type) -> Vec<&Type> {
    match t {
        Type::Union(ms) => ms.iter().filter(|m| !matches!(m, Type::Null)).collect(),
        other => vec![other],
    }
}

/// The array or map a parameter declares and the one the caller passes, each with `Null` set aside
/// (`(Int32 | String)[] | Null` taking a `String[]`). `None` when either is not a single container
/// of the same kind.
pub fn container_pair(declared: &Type, caller: &Type) -> Option<(Type, Type)> {
    let ds = without_null(declared);
    let cs = without_null(caller);
    let d = ds.iter().find(|t| is_view_container(t))?;
    if cs.len() != 1 {
        return None;
    }
    match (d, cs[0]) {
        (Type::Array(_), Type::Array(_) | Type::FixedArray(_)) | (Type::Map { .. }, Type::Map { .. }) => {
            Some(((*d).clone(), cs[0].clone()))
        }
        _ => None,
    }
}

thread_local! {
    /// The body of every `type` declaration of the program, by name, for unfolding `Named` types.
    static DECLS: std::cell::RefCell<HashMap<String, Type>> = std::cell::RefCell::new(HashMap::new());
}

/// Make the type declarations of `modules` known to the equivalence test.
pub fn set_decls<'a>(modules: impl IntoIterator<Item = &'a lin_check::typed_ir::TypedModule>) {
    DECLS.with(|d| {
        let mut d = d.borrow_mut();
        d.clear();
        for m in modules {
            for (name, params, body) in &m.decls {
                if params.is_empty() {
                    d.insert(name.clone(), body.clone());
                }
            }
        }
    });
}

fn unfold(t: &Type) -> Option<Type> {
    match t {
        Type::Named(n) => DECLS.with(|d| d.borrow().get(n).cloned()),
        _ => None,
    }
}

/// Whether `a` is `b` up to type variables in `b` (which stand for whatever the caller passes) and up
/// to unfolding named types.
fn same_shape(a: &Type, b: &Type) -> bool {
    same_shape_in(a, b, &mut HashSet::new())
}

fn same_shape_in(a: &Type, b: &Type, seen: &mut HashSet<(String, String)>) -> bool {
    if matches!(b, Type::TypeVar(_)) || a == b {
        return true;
    }
    if matches!(a, Type::Named(_)) || matches!(b, Type::Named(_)) {
        if !seen.insert((a.to_string(), b.to_string())) {
            return true;
        }
        let ua = unfold(a).unwrap_or_else(|| a.clone());
        let ub = unfold(b).unwrap_or_else(|| b.clone());
        if matches!(ua, Type::Named(_)) && matches!(ub, Type::Named(_)) {
            return ua == ub;
        }
        return same_shape_in(&ua, &ub, seen);
    }
    match (a, b) {
        (Type::Array(x), Type::Array(y)) | (Type::Iterator(x), Type::Iterator(y)) => same_shape_in(x, y, seen),
        (Type::Map { key: k1, value: x, .. }, Type::Map { key: k2, value: y, .. }) => k1 == k2 && same_shape_in(x, y, seen),
        (Type::FixedArray(xs), Type::FixedArray(ys)) => xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| same_shape_in(x, y, seen)),
        (Type::Object { fields: f1, .. }, Type::Object { fields: f2, .. }) => {
            f1.len() == f2.len() && f1.iter().all(|(k, x)| f2.get(k).is_some_and(|y| same_shape_in(x, y, seen)))
        }
        (Type::Union(xs), Type::Union(ys)) => {
            xs.iter().all(|x| ys.iter().any(|y| same_shape_in(x, y, seen))) && ys.iter().all(|y| xs.iter().any(|x| same_shape_in(x, y, seen)))
        }
        (
            Type::Function { params: p1, ret: r1, .. },
            Type::Function { params: p2, ret: r2, .. },
        ) => p1.len() == p2.len() && p1.iter().zip(p2).all(|(x, y)| same_shape_in(x, y, seen)) && same_shape_in(r1, r2, seen),
        _ => false,
    }
}

/// True when the record the caller passes (`real`) is typed exactly as the record a parameter declares.
pub fn record_is_exact(declared: &Type, real: &Type) -> bool {
    same_shape(real, declared)
}

/// True when the array or map the caller passes (`real`) is typed exactly as the parameter declares it
/// (`declared`), so a write through the parameter is as safe as at the caller. A tuple is exact only
/// when every element is.
pub fn view_is_exact(declared: &Type, real: &Type) -> bool {
    match (declared, real) {
        (Type::Array(d), Type::FixedArray(es)) => es.iter().all(|e| same_shape(e, d)),
        (Type::Array(d), Type::Array(r)) => same_shape(r, d),
        (Type::Map { value: d, key: k1, .. }, Type::Map { value: r, key: k2, .. }) => k1 == k2 && same_shape(r, d),
        _ => false,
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

/// See `Walker::sub`.
pub type SubJudge<'a> = dyn Fn(&TypedExpr, usize, &Type) -> Option<Verdict> + 'a;

struct Walker<'a> {
    classify: &'a dyn Fn(&TypedExpr) -> Callee,
    /// The definition of a callee that has an anonymous record parameter, when known.
    anon_fn: &'a dyn Fn(&TypedExpr) -> Option<TypedExpr>,
    /// The verdict on a known function that receives a looser view of an array or map as its
    /// argument at the given position (the argument's real type is the third parameter); `None` when
    /// the function cannot be looked into.
    sub: &'a SubJudge<'a>,
    depth: usize,
    env: HashMap<usize, Kind>,
    param: String,
    reject: Option<Reject>,
    escaped: bool,
    opaque: bool,
    may_write: bool,
    any_write: bool,
    /// The body assigns an element or field of something, whether or not it is reachable from a parameter.
    any_index_set: bool,
    /// Slots bound inside the body to something other than a fresh literal: such a name may alias a
    /// value the function stored or read from a parameter.
    may_alias: HashSet<usize>,
}

fn is_fresh_literal(e: &TypedExpr) -> bool {
    match e {
        TypedExpr::MakeObject { .. } | TypedExpr::MakeArray { .. } => true,
        TypedExpr::Coerce { expr, .. } => is_fresh_literal(expr),
        _ => false,
    }
}

impl Walker<'_> {
    /// Join of two branches. Only one view can be tracked, so two different ones make the result
    /// opaque: it is then treated as escaping and as written through, which no longer shares.
    fn merge(&mut self, a: Kind, b: Kind) -> Kind {
        if matches!(a, Kind::AtT(_)) || matches!(b, Kind::AtT(_)) {
            let at = matches!(a, Kind::AtT(_)) && (matches!(b, Kind::AtT(_) | Kind::Plain));
            let at = at || (matches!(b, Kind::AtT(_)) && matches!(a, Kind::Plain));
            let m = self.merge(strip_t(a), strip_t(b));
            return if at { Kind::AtT(Box::new(m)) } else { m };
        }
        if let (Kind::View(p1, l1, s1), Kind::View(p2, l2, s2)) = (&a, &b) {
            if p1 == p2 && l1 == l2 && s1 == s2 {
                return a;
            }
        }
        if matches!(a, Kind::Copied(..)) || matches!(b, Kind::Copied(..)) {
            let (c, other) = if matches!(a, Kind::Copied(..)) { (a, b) } else { (b, a) };
            return if matches!(other, Kind::Plain | Kind::Exact | Kind::Copied(..)) { c } else { other };
        }
        if contains_view(&a) && contains_view(&b) {
            self.opaque = true;
            self.escaped = true;
        }
        match (a, b) {
            (Kind::Plain, k) | (k, Kind::Plain) => k,
            (v @ Kind::View(..), _) | (_, v @ Kind::View(..)) => v,
            (c @ (Kind::Cell(..) | Kind::Elems(..)), _) | (_, c @ (Kind::Cell(..) | Kind::Elems(..))) => c,
            (Kind::Exact, Kind::Exact) => Kind::Exact,
            (Kind::AtT(k), _) | (_, Kind::AtT(k)) => *k,
            (c @ Kind::Copied(..), _) | (_, c @ Kind::Copied(..)) => c,
        }
    }

    fn escape(&mut self, k: &Kind) {
        if contains_view(k) {
            self.escaped = true;
        }
    }

    fn norm(k: Kind, ty: &Type) -> Kind {
        if is_container(ty) { k } else { Kind::Plain }
    }

    fn project(&mut self, k: Kind, sel: Option<&str>, result_ty: &Type) -> Kind {
        match k {
            Kind::AtT(k) => self.project(*k, sel, result_ty),
            Kind::Plain => Kind::Plain,
            Kind::Exact => Self::norm(Kind::Exact, result_ty),
            Kind::Cell(fs) => match sel {
                Some(f) => match fs.iter().find(|(k, _)| k == f) {
                    Some((_, k)) => Self::norm(k.clone(), result_ty),
                    None => Kind::Plain,
                },
                None => {
                    if fs.iter().any(|(_, k)| contains_view(k)) {
                        self.opaque = true;
                    }
                    Kind::Plain
                }
            },
            Kind::Elems(k) => Self::norm(*k, result_ty),
            Kind::Copied(..) => Self::norm(Kind::Exact, result_ty),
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
                    (Type::Array(a), Type::FixedArray(es), _) if !es.iter().any(is_container) => {
                        ((**a).clone(), Type::Union(es.clone()), "[..]".to_string())
                    }
                    (Type::Map { value: a, .. }, Type::Map { value: b, .. }, _) => ((**a).clone(), (**b).clone(), "[..]".to_string()),
                    _ => {
                        self.opaque = true;
                        return Kind::Plain;
                    }
                };
                let element = matches!(&p, Type::Array(_) | Type::Map { .. });
                if element && pf != lf && matches!((&pf, &lf), (Type::Object { .. }, Type::Object { .. })) && only_wider(&pf, &lf) {
                    Kind::Copied(pf, lf, format!("{}{}", path, seg))
                } else if pf == lf || only_wider(&pf, &lf) {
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
            Kind::AtT(k) => self.set_slot(k, sel, span),
            Kind::Plain | Kind::Cell(_) | Kind::Elems(_) => {}
            Kind::Exact => {
                self.may_write = true;
                self.any_write = true;
            }
            Kind::Copied(p, l, path) => {
                self.any_write = true;
                if self.reject.is_none() {
                    let path = match sel {
                        Some(f) => format!("{}[\"{}\"]", path, f),
                        None => path.clone(),
                    };
                    self.reject = Some(Reject { param: self.param.clone(), reason: RejectReason::WriteToCopy { path, declared: p.clone(), caller: l.clone() }, span });
                }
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
                    (Type::Array(a), Type::FixedArray(es), _) => Some(((**a).clone(), Type::FixedArray(es.clone()), format!("{}[..]", path))),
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

    /// Bind the names a pattern introduces when it matches `k`, a view of an array or map. A name
    /// bound to the whole value is the same view; an element is read as the view's element; the
    /// `...rest` of an array pattern is a new array.
    fn bind_view_pattern(&mut self, pat: &TypedPattern, k: &Kind) {
        match pat {
            TypedPattern::Binding(slot, _, _) => {
                self.may_alias.insert(*slot);
                self.env.insert(*slot, k.clone());
            }
            TypedPattern::Array { elements, rest, .. } => {
                for e in elements {
                    let ety = match e {
                        TypedPattern::Binding(_, t, _) => t.clone(),
                        _ => Type::Null,
                    };
                    let ek = self.project(k.clone(), None, &ety);
                    self.bind_view_pattern(e, &ek);
                }
                self.may_alias.extend(rest.iter().copied());
            }
            TypedPattern::Object { .. } => {
                self.opaque = true;
                self.escaped = true;
            }
            _ => {}
        }
    }

    /// A looser view of an array or map handed to a function that is not a library function: the
    /// function's own verdict at the argument's real type decides, and one that cannot be looked
    /// into is assumed to write and keep it.
    fn pass_container_view(&mut self, func: &TypedExpr, idx: usize, k: &Kind, span: Span) {
        let Kind::View(p, l, path) = k else { return };
        let verdict = if self.depth >= 3 { None } else { (self.sub)(func, idx, l) };
        match verdict {
            Some(Verdict::Share) => {}
            Some(Verdict::Copy) => self.escaped = true,
            Some(Verdict::Reject(r)) => {
                self.any_write = true;
                if self.reject.is_none() {
                    self.reject = Some(Reject { param: self.param.clone(), reason: r.reason, span });
                }
            }
            None => {
                let _ = (p, path);
                self.opaque = true;
                self.may_write = true;
                self.escaped = true;
            }
        }
    }

    /// Whether the function called through `func` may write through its `idx`th argument, when
    /// that function is known and shallow enough to look into; otherwise it is assumed to.
    fn arg_written(&self, func: &TypedExpr, idx: usize) -> bool {
        if self.depth >= 3 {
            return true;
        }
        let Some(TypedExpr::Function { params, body, .. }) = (self.anon_fn)(func) else { return true };
        let Some(p) = params.get(idx) else { return true };
        let mut env = HashMap::new();
        env.insert(p.slot, Kind::Exact);
        let mut w = Walker {
            classify: self.classify,
            anon_fn: self.anon_fn,
            sub: self.sub,
            depth: self.depth + 1,
            env,
            param: String::new(),
            reject: None,
            escaped: false,
            opaque: false,
            may_write: false,
            any_write: false,
            any_index_set: false,
            may_alias: HashSet::new(),
        };
        let top = w.eval(&body);
        w.escape(&top);
        w.may_write || w.any_write || w.opaque || w.any_index_set
    }

    fn eval(&mut self, e: &TypedExpr) -> Kind {
        let k = self.eval_inner(e);
        let k = Self::norm(k, &e.ty());
        match (&k, e.ty()) {
            (Kind::View(..), Type::TypeVar(id)) if lin_check::compat::record_bound(id).is_some() => Kind::AtT(Box::new(k)),
            _ => k,
        }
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
                let k = strip_t(self.eval(object));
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
                let ko = strip_t(self.eval(object));
                // A literal built in this function is not caller data, so assigning one of its slots is no write through a parameter.
                // Nor is storing into an array or map the function did not obtain from stored or read data.
                let stores_into_container = matches!(object.ty(), Type::Map { .. } | Type::Array(_))
                    && matches!(object.as_ref(), TypedExpr::LocalGet { slot, .. } if !self.may_alias.contains(slot));
                self.any_index_set |= !matches!(ko, Kind::Cell(_) | Kind::Elems(_)) && !stores_into_container;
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
                let result_ty = e.ty();
                let kf = self.eval(func);
                self.escape(&kf);
                let callee = (self.classify)(func);
                let param_tys: Vec<Type> = match func.ty() {
                    Type::Function { params, .. } => params,
                    _ => Vec::new(),
                };
                let mut element_view: Option<(Type, Kind)> = None;
                let mut element_tv: Option<u32> = None;
                for (i, a) in args.iter().enumerate() {
                    // A callback over a looser view of an array or map is handed its elements: they are
                    // the view's elements, so a write to one is judged like a write through the view.
                    if let (TypedExpr::Function { params, .. }, Some((pf, ek))) = (a, &element_view) {
                        if let Some(p0) = params.first().filter(|p| p.ty == *pf) {
                            self.env.insert(p0.slot, ek.clone());
                        }
                    }
                    let k = self.eval(a);
                    if element_view.is_none() {
                        if let Kind::View(Type::Array(pf) | Type::Map { value: pf, .. }, _, _) = &k {
                            let pf = (**pf).clone();
                            let ek = self.project(k.clone(), None, &pf);
                            if matches!(ek, Kind::Copied(..) | Kind::View(..)) {
                                element_view = Some((pf, ek));
                                element_tv = param_tys.get(i).and_then(element_type_param);
                            }
                        }
                    }
                    // A record handed to a record parameter is either laid out as that parameter
                    // declares (so the callee's writes fit) or copied into it.
                    let callee = if matches!(param_tys.get(i), Some(Type::Object { .. })) || param_tys.get(i).is_some_and(|t| lin_check::compat::record_bound_of(t).is_some()) { Callee::Anon } else { callee.clone() };
                    if let Kind::View(p, _, _) = &k {
                        if is_view_container(p) && !matches!(callee, Callee::ReadOnly | Callee::Library { .. }) {
                            self.pass_container_view(func, i, &k, *span);
                            continue;
                        }
                    }
                    // A library function writes through only some of its arguments, and keeps only some.
                    if let Callee::Library { writes, keeps, .. } = &callee {
                        if !writes.contains(&i) {
                            if keeps.contains(&i) {
                                self.escape(&k);
                            }
                            continue;
                        }
                    }
                    let k = if matches!(callee, Callee::Anon) { k } else { strip_t(k) };
                    match (&k, &callee) {
                        (Kind::AtT(_), _) => {}
                        (Kind::Cell(_) | Kind::Elems(_), _) => {
                            if contains_view(&k) {
                                self.opaque = true;
                            }
                            self.may_write = true;
                        }
                        (Kind::Plain, _) | (_, Callee::ReadOnly) => {}
                        (Kind::Copied(p, l, path), Callee::Library { .. } | Callee::Anon) => {
                            let writes = matches!(callee, Callee::Library { .. }) || self.arg_written(func, i);
                            if writes {
                                self.any_write = true;
                                if self.reject.is_none() {
                                    self.reject = Some(Reject {
                                        param: self.param.clone(),
                                        reason: RejectReason::WriteToCopy { path: path.clone(), declared: p.clone(), caller: l.clone() },
                                        span: *span,
                                    });
                                }
                            }
                        }
                        (Kind::Copied(..), Callee::Unknown) => {}
                        (_, Callee::Anon) => {
                            if self.arg_written(func, i) {
                                self.may_write = true;
                            }
                        }
                        (Kind::Exact, _) => self.may_write = true,
                        (Kind::View(p, l, path), Callee::Library { name, .. }) => {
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
                // A function that hands back the elements it was given (`filter`, `find`, `at`) hands back
                // the copies when the elements of the view are copies.
                if let (Some((pf, ek @ Kind::Copied(..))), Some(t), Type::Function { ret, .. }) = (element_view, element_tv, func.ty()) {
                    let is_elem = |r: &Type| matches!(r, Type::TypeVar(x) if *x == t);
                    match &*ret {
                        r if is_elem(r) => return ek,
                        Type::Union(ms) if ms.iter().any(is_elem) && result_ty.without_null().is_some_and(|r| r == pf) => return ek,
                        Type::Array(e) | Type::Map { value: e, .. } if is_elem(e) => return Kind::Elems(Box::new(ek)),
                        _ => {}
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
                self.merge(a, b)
            }
            TypedExpr::Match { scrutinee, arms, .. } => {
                let ks = strip_t(self.eval(scrutinee));
                let mut out = Kind::Plain;
                for arm in arms {
                    let mut slots = Vec::new();
                    match &arm.pattern {
                        TypedMatchPattern::Is(p) | TypedMatchPattern::Has(p) => pattern_slots(p, &mut slots),
                        TypedMatchPattern::Else => {}
                    }
                    self.may_alias.extend(slots.iter().copied());
                    match &ks {
                        Kind::Exact => {
                            for s in &slots {
                                self.env.insert(*s, Kind::Exact);
                            }
                        }
                        Kind::Plain => {}
                        Kind::View(Type::Array(_) | Type::Map { .. }, _, _) => match &arm.pattern {
                            TypedMatchPattern::Is(p) | TypedMatchPattern::Has(p) => self.bind_view_pattern(p, &ks),
                            TypedMatchPattern::Else => {}
                        },
                        other => {
                            if contains_view(other) {
                                self.opaque = true;
                                self.escaped = true;
                            }
                        }
                    }
                    if let Some(g) = &arm.guard {
                        let kg = self.eval(g);
                        self.escape(&kg);
                    }
                    let kb = self.eval(&arm.body);
                    out = self.merge(out, kb);
                }
                out
            }
            TypedExpr::Function { params, body, .. } => {
                for p in params {
                    self.may_alias.insert(p.slot);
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
                self.merge(a, b)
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
                let mut cell: Vec<(String, Kind)> = Vec::new();
                let entry = |cell: &mut Vec<(String, Kind)>, k: String, kind: Kind| {
                    cell.retain(|(n, _)| *n != k);
                    if !matches!(kind, Kind::Plain) {
                        cell.push((k, kind));
                    }
                };
                for (k, v) in fields {
                    let kind = self.eval(v);
                    entry(&mut cell, k.clone(), kind);
                }
                for sp in spreads {
                    let kind = strip_t(self.eval(sp));
                    let own = match sp.ty() {
                        Type::Object { fields, .. } => fields,
                        _ => Default::default(),
                    };
                    match &kind {
                        Kind::View(..) => {
                            for (f, ft) in &own {
                                let fk = self.project(kind.clone(), Some(f), ft);
                                entry(&mut cell, f.clone(), fk);
                            }
                        }
                        Kind::Exact => {
                            for (f, ft) in &own {
                                entry(&mut cell, f.clone(), Self::norm(Kind::Exact, ft));
                            }
                        }
                        Kind::Cell(fs) => {
                            for (f, fk) in fs {
                                entry(&mut cell, f.clone(), fk.clone());
                            }
                        }
                        Kind::Elems(_) | Kind::Plain | Kind::AtT(_) | Kind::Copied(..) => {}
                    }
                }
                for (k, v) in computed_fields {
                    self.eval_all([k, v]);
                }
                if cell.is_empty() { Kind::Plain } else { Kind::Cell(cell) }
            }
            TypedExpr::MakeArray { elements, spreads, .. } => {
                let mut elem = Kind::Plain;
                for e in elements {
                    let k = self.eval(e);
                    elem = self.merge(elem, k);
                }
                for (_, sp) in spreads {
                    let k = self.eval(sp);
                    self.escape(&k);
                }
                if matches!(elem, Kind::Plain) { Kind::Plain } else { Kind::Elems(Box::new(elem)) }
            }
            TypedExpr::StringInterp { parts, .. } => {
                for p in parts {
                    if let TypedStringPart::Expr(e) = p {
                        self.eval(e);
                    }
                }
                Kind::Plain
            }
            TypedExpr::IntLit(..) | TypedExpr::FloatLit(..) | TypedExpr::StringLit(..) | TypedExpr::BoolLit(..) | TypedExpr::NullLit(..) => Kind::Plain,
        }
    }

    fn stmt(&mut self, s: &TypedStmt) {
        match s {
            TypedStmt::Val { slot, value, .. } => {
                let k = self.eval(value);
                if !is_fresh_literal(value) {
                    self.may_alias.insert(*slot);
                }
                if !matches!(k, Kind::Plain) {
                    self.env.insert(*slot, k);
                }
            }
            TypedStmt::Var { slot, value, .. } => {
                let k = strip_t(self.eval(value));
                self.may_alias.insert(*slot);
                match k {
                    Kind::Exact => {
                        self.env.insert(*slot, Kind::Exact);
                    }
                    view @ Kind::View(Type::Array(_) | Type::Map { .. }, _, _) => {
                        self.env.insert(*slot, view);
                    }
                    Kind::Plain => {}
                    other => {
                        if contains_view(&other) {
                            self.escaped = true;
                            self.opaque = true;
                        }
                    }
                }
            }
            TypedStmt::Destructure { value, obj_ty, fields, rest, .. } => {
                let k = strip_t(self.eval(value));
                let _ = obj_ty;
                for (name, slot, fty) in fields {
                    self.may_alias.insert(*slot);
                    let fk = self.project(k.clone(), Some(name), fty);
                    if !matches!(fk, Kind::Plain) {
                        self.env.insert(*slot, fk);
                    }
                }
                self.may_alias.extend(rest.iter().copied());
                if rest.is_some() && contains_view(&k) {
                    self.escaped = true;
                    self.opaque = true;
                }
            }
            TypedStmt::ArrayDestructure { value, elements, rest, .. } => {
                let k = strip_t(self.eval(value));
                for (_, slot, ety) in elements {
                    self.may_alias.insert(*slot);
                    let ek = self.project(k.clone(), None, ety);
                    if !matches!(ek, Kind::Plain) {
                        self.env.insert(*slot, ek);
                    }
                }
                self.may_alias.extend(rest.iter().map(|(slot, _)| *slot));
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
pub fn judge(
    params: &[TypedParam],
    body: &TypedExpr,
    layouts: &[(usize, Type)],
    classify: &dyn Fn(&TypedExpr) -> Callee,
    anon_fn: &dyn Fn(&TypedExpr) -> Option<TypedExpr>,
    sub: &SubJudge<'_>,
) -> Verdict {
    let mut env: HashMap<usize, Kind> = HashMap::new();
    let mut any_view = false;
    let mut name = String::new();
    for (i, caller) in layouts {
        let Some(p) = params.get(*i) else { continue };
        if let Some((declared, real)) = container_pair(&p.ty, caller) {
            if view_is_exact(&declared, &real) {
                env.insert(p.slot, Kind::Exact);
            } else {
                any_view = true;
                if name.is_empty() {
                    name = p.name.clone();
                }
                env.insert(p.slot, Kind::View(declared, real, String::new()));
            }
            continue;
        }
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
    let mut w = Walker { classify, anon_fn, sub, depth: 0, env, param: name, reject: None, escaped: false, opaque: false, may_write: false, any_write: false, any_index_set: false, may_alias: HashSet::new() };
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

#[cfg(test)]
mod tests {
    use super::*;

    fn arr(t: Type) -> Type {
        Type::Array(Box::new(t))
    }

    #[test]
    fn an_array_is_exact_only_when_its_element_matches() {
        let strings = arr(Type::Str);
        let loose = arr(Type::Union(vec![Type::Int32, Type::Str]));
        assert!(view_is_exact(&strings, &strings));
        assert!(!view_is_exact(&loose, &strings));
        assert!(view_is_exact(&arr(Type::TypeVar(9001)), &strings));
    }

    #[test]
    fn a_tuple_is_exact_only_when_every_element_matches() {
        let loose = arr(Type::Union(vec![Type::Int32, Type::Str]));
        assert!(!view_is_exact(&loose, &Type::FixedArray(vec![Type::Str, Type::Int32])));
        assert!(view_is_exact(&arr(Type::Str), &Type::FixedArray(vec![Type::Str, Type::Str])));
    }

    #[test]
    fn a_container_pair_sets_null_aside() {
        let declared = Type::Union(vec![arr(Type::Union(vec![Type::Int32, Type::Str])), Type::Null]);
        let caller = Type::Union(vec![arr(Type::Str), Type::Null]);
        let (d, c) = container_pair(&declared, &caller).expect("a pair");
        assert_eq!(c, arr(Type::Str));
        assert!(matches!(d, Type::Array(_)));
        assert!(container_pair(&Type::Int32, &arr(Type::Str)).is_none());
    }
}
