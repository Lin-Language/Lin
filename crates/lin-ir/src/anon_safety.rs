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
use crate::container_safety::strip_coerce;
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

/// Whether `value` is a name a test narrowed from the union `held` to exactly `ty`.
fn is_narrowed_to(value: &TypedExpr, ty: &Type, held: &Type) -> bool {
    matches!(value, TypedExpr::LocalGet { ty: t, .. } if t == ty)
        && matches!(held, Type::Union(members) if !members.iter().any(Type::is_any_val))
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

/// What a function does with a parameter that receives a copy of the caller's record.
#[derive(Debug, Clone, Default)]
pub struct CopyUse {
    /// A write through the copy, which the caller would never see.
    pub write: Option<Reject>,
    /// The copy is (part of) the function's result.
    pub returned: bool,
    /// How many lists of the result's own lie between the result and the copy, at the fewest: none
    /// when the result is the copy.
    pub held_at: usize,
    /// The copy is stored into something that outlives the call.
    pub kept: bool,
    /// The declared type and path of the first copy found stored or handed on.
    pub kept_copy: Option<(Type, String)>,
    /// The copy is handed to a function that cannot be looked into.
    pub passed_unknown: Option<Span>,
    /// The copy is handed to a function the callee was itself given: which parameter holds that
    /// function, and the argument position. The function's own slot until the walk of the body ends.
    pub handed: Vec<(usize, usize)>,
}

impl CopyUse {
    /// Take in what the functions among `args` do with the copy that the callee hands them.
    pub fn follow_handed(&mut self, args: &[TypedExpr], use_of: &dyn Fn(&TypedExpr, usize) -> Option<CopyUse>) {
        for &(param, position) in &self.handed {
            let Some(function) = args.get(param) else { continue };
            if self.write.is_none() {
                // Whether the callee gets as far as the call is not known, so the write is only possible.
                self.write = use_of(function, position).and_then(|u| u.write).map(|mut w| {
                    if let RejectReason::WriteToCopy { path, .. } = &mut w.reason {
                        if !is_flowed(path) {
                            *path = format!("{FLOWED_COPY}{path}");
                        }
                    }
                    Reject { span: function.span(), ..w }
                });
            }
        }
    }
}

/// The use a known function makes of the copy `(declared, caller)` passed at an argument position;
/// `None` when the function cannot be looked into.
pub type CopySub<'a> = dyn Fn(&TypedExpr, usize, &Type, &Type) -> Option<CopyUse> + 'a;

/// The lost write of a known function whose inline record parameter at a position holds a caller's
/// record of the given type; `None` when there is none or the function cannot be looked into.
/// Whether the function called takes the caller's own record at an argument position.
pub type SharesFn<'a> = dyn Fn(&TypedExpr, usize) -> bool + 'a;

/// The path marker of a copy that a function returned.
pub const RETURNED_COPY: &str = "\u{21a9}";

/// The path of a copy that left the function it was made in through a call: reported, never refused.
pub const FLOWED_COPY: &str = "\u{21aa}";

/// Whether a write along `path` is only possibly lost: the value may or may not be the one the copy
/// was handed to.
pub fn is_flowed(path: &str) -> bool {
    path.contains(FLOWED_COPY)
}

/// What a write along `path` of the parameter `param` changes, as a message names it.
pub fn written(param: &str, path: &str) -> String {
    if let Some(rest) = path.strip_prefix(FLOWED_COPY) {
        if rest.is_empty() { format!("a record in `{param}`") } else { format!("`{param}{rest}`") }
    } else if let Some(rest) = path.strip_prefix(RETURNED_COPY) {
        format!("`{rest}` of a record that a function returns out of `{param}`")
    } else {
        format!("`{param}{path}`")
    }
}

impl Reject {
    fn only_possible(&self) -> bool {
        matches!(&self.reason, RejectReason::WriteToCopy { path, .. } if is_flowed(path))
    }
}

/// The declared and the caller's type of a copy that `k` is or holds.
fn copy_held(k: &Kind) -> Option<(Type, Type)> {
    match k {
        Kind::Copied(p, l, _) => Some((p.clone(), l.clone())),
        Kind::Elems(k) | Kind::AtT(k) => copy_held(k),
        Kind::Cell(fields) => fields.iter().find_map(|(_, k)| copy_held(k)),
        _ => None,
    }
}

/// Where a value of type `ty` holds the record `record`: itself, the elements of a list or map, or a
/// field.
fn kind_holding(ty: &Type, copy: &Kind, record: &Type, depth: usize) -> Option<Kind> {
    if depth > 3 {
        return None;
    }
    match unfolded(&non_null(ty)) {
        Type::Array(e) | Type::Map { value: e, .. } => kind_holding(&e, copy, record, depth + 1).map(|k| Kind::Elems(Box::new(k))),
        t @ Type::Object { .. } if same_shape(&t, record) => Some(copy.clone()),
        Type::Object { fields, .. } => {
            let held: Vec<(String, Kind)> = fields.iter().filter_map(|(f, t)| Some((f.clone(), kind_holding(t, copy, record, depth + 1)?))).collect();
            (!held.is_empty()).then_some(Kind::Cell(held))
        }
        _ => None,
    }
}

/// The declared record return type of a known function and the type of the shared record it converts to that
/// type, when its result is such a copy.
pub type ReturnedCopyFn<'a> = dyn Fn(&TypedExpr, &[TypedExpr]) -> Option<(Type, Type)> + 'a;

pub type LayoutSub<'a> = dyn Fn(&TypedExpr, usize, &Type) -> Option<Reject> + 'a;

impl CopyUse {
    /// Record that `result` is a result of the function.
    fn note_returned(&mut self, result: &Kind) {
        let Some(held_at) = copy_depth(result) else { return };
        self.held_at = if self.returned { self.held_at.min(held_at) } else { held_at };
        self.returned = true;
    }
}

fn copy_depth(k: &Kind) -> Option<usize> {
    match k {
        Kind::Copied(..) => Some(0),
        // A record holding the copy counts as the copy.
        Kind::Cell(fs) => fs.iter().any(|(_, k)| copy_depth(k).is_some()).then_some(0),
        Kind::Elems(k) => copy_depth(k).map(|d| d + 1),
        Kind::AtT(k) => copy_depth(k),
        _ => None,
    }
}

fn first_copied(k: &Kind) -> Option<(Type, String)> {
    match k {
        Kind::Copied(declared, _, path) => Some((declared.clone(), path.clone())),
        Kind::Cell(fs) => fs.iter().find_map(|(_, k)| first_copied(k)),
        Kind::Elems(k) | Kind::AtT(k) => first_copied(k),
        _ => None,
    }
}

fn contains_copied(k: &Kind) -> bool {
    match k {
        Kind::Copied(..) => true,
        Kind::Cell(fs) => fs.iter().any(|(_, k)| contains_copied(k)),
        Kind::Elems(k) | Kind::AtT(k) => contains_copied(k),
        _ => false,
    }
}

pub fn non_null(t: &Type) -> Type {
    match t {
        Type::Union(ms) => {
            let rest: Vec<Type> = ms.iter().filter(|m| !matches!(m, Type::Null)).cloned().collect();
            if rest.len() == 1 { rest.into_iter().next().unwrap() } else { Type::Union(rest) }
        }
        other => other.clone(),
    }
}

pub fn unfolded(t: &Type) -> Type {
    let mut t = t.clone();
    for _ in 0..8 {
        match unfold(&t) {
            Some(u) => t = u,
            None => break,
        }
    }
    t
}

/// The type of an element of a list or a value of a map.
fn element_type(container: &Type) -> Option<Type> {
    match unfolded(&non_null(container)) {
        Type::Array(elem) => Some(*elem),
        Type::Map { value, .. } => Some(*value),
        _ => None,
    }
}

/// Whether the record `value`, which someone else still holds, is copied as it enters a union.
pub fn copied_into_choice(value: &TypedExpr, from: &Type, to: &Type) -> bool {
    held_elsewhere(value)
        && is_choice(to)
        && matches!(unfolded(from), Type::Object { .. })
        && conversion_copies(from, to)
}

/// Whether the value of `e` can be one that something else also holds.
fn held_elsewhere(e: &TypedExpr) -> bool {
    match e {
        TypedExpr::LocalGet { .. } | TypedExpr::Index { .. } | TypedExpr::FieldGet { .. } => true,
        TypedExpr::Coerce { expr, .. } | TypedExpr::Block { expr, .. } => held_elsewhere(expr),
        TypedExpr::If { then_br, else_br, .. } => held_elsewhere(then_br) || held_elsewhere(else_br),
        TypedExpr::Match { arms, .. } => arms.iter().any(|a| held_elsewhere(&a.body)),
        _ => false,
    }
}

/// A union with two or more members besides `Null` names no one record type, so annotating it does not
/// ask for a copy.
pub fn is_choice(t: &Type) -> bool {
    let t = unfolded(&non_null(t));
    matches!(t, Type::Union(_)) && !stored_as_sum(&t)
}

/// Whether the record typed `from`, converted to `to`, loses a field at some depth, as opposed to
/// only having fields typed differently.
pub(crate) fn drops_fields(from: &Type, to: &Type) -> bool {
    fn at(from: &Type, to: &Type, depth: usize) -> bool {
        if depth > 8 {
            return false;
        }
        match (unfolded(&non_null(from)), unfolded(&non_null(to))) {
            (Type::Object { fields: f, .. }, Type::Object { fields: t, .. }) => {
                f.iter().any(|(k, ft)| t.get(k).is_none_or(|tt| at(ft, tt, depth + 1)))
            }
            (Type::Array(f), Type::Array(t)) | (Type::Map { value: f, .. }, Type::Map { value: t, .. }) => at(&f, &t, depth + 1),
            _ => false,
        }
    }
    at(from, to, 0)
}

/// Whether a value of type `from` handed to a slot of type `to` is the same value there (`false`) or
/// a converted copy (`true`). Only records, and arrays and maps of them, are ever copied. Whether the
/// crossing changes the representation is the lowering's own conversion plan; a record leaving a
/// boxed union or `AnyVal` is a copy unless the box holds the target's own layout.
/// What a parameter of type `ty` holds that a wider record given to it is copied into: a record, or a
/// sum's node.
pub fn param_copy_target(ty: &Type) -> Option<Type> {
    if let Some(record) = param_record(ty) {
        return Some(record.clone());
    }
    let held = unfolded(&non_null(ty));
    stored_as_sum(&held).then_some(held)
}

/// The record a parameter of type `ty` holds: `ty` itself, or the record of a `R | Null`.
pub fn param_record(ty: &Type) -> Option<&Type> {
    match ty {
        Type::Object { .. } => Some(ty),
        Type::Union(ms) if ms.len() == 2 && ms.contains(&Type::Null) => ms.iter().find(|m| matches!(m, Type::Object { .. })),
        _ => None,
    }
}

pub fn conversion_copies(from: &Type, to: &Type) -> bool {
    conversion_copies_at(from, to, 0)
}

fn conversion_copies_at(from: &Type, to: &Type, depth: usize) -> bool {
    use crate::lower::ConvKind;
    if Type::same_child_storage(from, to) || !matches!(from, Type::Object { .. } | Type::Named(_) | Type::Union(_) | Type::Array(_) | Type::Map { .. } | Type::TypeVar(_)) {
        return crate::map_copy::tuple_relayout(from, to);
    }
    let (f, t) = (unfolded(&non_null(from)), unfolded(&non_null(to)));
    if depth > 8 || t.is_any_val() {
        return false;
    }
    if f.is_any_val() {
        return matches!(&t, Type::Object { fields, .. } if !fields.is_empty()) || stored_as_sum(&t);
    }
    if same_shape(&f, &t) || same_shape(&t, &f) {
        return false;
    }
    if crate::map_copy::map_record_copy(&f, &t).is_some() {
        return true;
    }
    // A record put into a union is that record unless the union has to copy it.
    if let Type::Union(ms) = &t {
        let has_record = ms.iter().any(|m| Type::sealed_fields(&unfolded(m)).is_some());
        if Type::sealed_fields(&f).is_some() && has_record && !stored_as_sum(&t) {
            return !t.union_keeps_record_packed(&f);
        }
    }
    match (&f, &t) {
        (Type::Array(a), Type::Array(b)) => return conversion_copies_at(a, b, depth + 1),
        (Type::Map { value: a, .. }, Type::Map { value: b, .. }) => return conversion_copies_at(a, b, depth + 1),
        (Type::Map { .. }, Type::Object { fields, .. }) => return !fields.is_empty(),
        _ => {}
    }
    if !(matches!(&t, Type::Object { fields, .. } if !fields.is_empty()) || stored_as_sum(&t)) {
        return false;
    }
    match crate::lower::plan(&crate::lit_erase::erase_type(&f), &crate::lit_erase::erase_type(&t)) {
        None => false,
        Some(ConvKind::Unbox | ConvKind::NullableRecordProject | ConvKind::NamedNullableBox) => leaves_box_as_copy(&f, &t),
        Some(ConvKind::Box | ConvKind::FlatUnionBox | ConvKind::NullableRecordBox) => false,
        Some(_) => true,
    }
}

/// Whether a value of type `t` is stored as a packed sum node rather than in a box: the answer lowering
/// and code generation get, who see the type with its literal types erased.
pub(crate) fn stored_as_sum(t: &Type) -> bool {
    Type::sum_type_eligible(&crate::lit_erase::erase_type(t))
}

/// A record narrowed out of a boxed value of type `f` to `t`: a copy unless the box can only hold `t`'s
/// own layout. A box holds a record in the layout of one of its members, so `t` is shared when it is
/// the only member a record of that shape can have been boxed as.
/// Whether a value of type `origin` may be a wider record than `declared`: an `AnyVal`, or a union with a
/// member of exactly `declared`'s fields, which holds whatever record was put into it.
pub fn may_hold_wider(origin: &Type, declared: &Type) -> bool {
    if origin.is_any_val() {
        return true;
    }
    let Type::Union(ms) = origin else { return false };
    if stored_as_sum(&unfolded(origin)) {
        return false;
    }
    let declared = unfolded(&non_null(declared));
    // A union holding the whole of the narrower one, as `T | E` holds `T`, holds its value as it is.
    if let Type::Union(ds) = &declared {
        if ds.iter().map(unfolded).all(|d| ms.iter().map(unfolded).any(|m| same_shape(&m, &d))) {
            return true;
        }
    }
    may_hold_sum_node(ms, &declared)
        || ms.iter().map(unfolded).any(|m| matches!(m, Type::Object { name: None, .. }) && same_shape(&m, &declared))
}

/// Whether the union `ms`, itself no sum, may hold the record `t` as a node of a sum: `t` is a member
/// beside another record a tag tells it from. Such a value is a sum's node or a record, by how it was
/// made.
fn may_hold_sum_node(ms: &[Type], t: &Type) -> bool {
    let members: Vec<Type> = ms.iter().map(unfolded).collect();
    members.iter().any(|m| same_shape(m, t))
        && members.iter().any(|m| !same_shape(m, t) && stored_as_sum(&Type::Union(vec![m.clone(), t.clone()])))
}

fn leaves_box_as_copy(f: &Type, t: &Type) -> bool {
    if f.is_any_val() || stored_as_sum(f) {
        return true;
    }
    let Type::Union(ms) = f else { return false };
    let Type::Object { fields: tf, .. } = t else { return false };
    // A recursive union type holds each variant as that variant exactly, whichever of the two was
    // declared first.
    if Type::sum_recursive_self_name(&unfolded(&non_null(f))).is_some() && ms.iter().any(|m| same_shape(&unfolded(m), t)) {
        return false;
    }
    may_hold_sum_node(ms, t) || ms.iter().map(|raw| (matches!(raw, Type::Named(_)), unfolded(raw))).any(|(by_name, m)| match &m {
        // An inline record member holds the caller's own record, which may be wider. A member naming
        // a record type is a record type, however its written-out form is labelled.
        Type::Object { name: None, .. } if !by_name && same_shape(&m, t) => true,
        Type::Object { fields: mf, .. } => !same_shape(&m, t) && tf.keys().all(|k| mf.contains_key(k)),
        Type::Map { .. } => true,
        m => m.is_any_val(),
    })
}

/// The type of field `f` on the one member of the union `ms` that has the shape of `narrowed`.
fn member_field(ms: &[Type], narrowed: &Type, f: &str) -> Option<Type> {
    let mut same = ms.iter().map(unfolded).filter(|m| same_shape(m, narrowed) || same_shape(narrowed, m));
    let Some(Type::Object { fields, .. }) = same.next() else { return None };
    if same.next().is_some() {
        return None;
    }
    fields.get(f).cloned()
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
        Type::Named(n) => DECLS.with(|d| d.borrow().get(n).cloned()).or_else(|| Type::alias_body(n)),
        _ => None,
    }
}

/// Whether `a` is `b` up to type variables in `b` (which stand for whatever the caller passes) and up
/// to unfolding named types.
pub(crate) fn same_shape(a: &Type, b: &Type) -> bool {
    same_shape_in(a, b, false, &mut HashSet::new())
}

/// [`same_shape`] for two types of which one may be spelled with its literal types erased
/// (`lit_erase`) and the other, reached through a name, with them.
pub(crate) fn same_shape_erased(a: &Type, b: &Type) -> bool {
    same_shape_in(a, b, true, &mut HashSet::new())
}

fn same_shape_in(a: &Type, b: &Type, erased: bool, seen: &mut HashSet<(String, String)>) -> bool {
    // Two names are two declarations, neither of them erased.
    let erased = erased && !(matches!(a, Type::Named(_)) && matches!(b, Type::Named(_)));
    let spelled = erased.then(|| (crate::lit_erase::erase_type(a), crate::lit_erase::erase_type(b)));
    let (a, b) = spelled.as_ref().map_or((a, b), |(a, b)| (a, b));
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
        return same_shape_in(&ua, &ub, erased, seen);
    }
    match (a, b) {
        (Type::Array(x), Type::Array(y)) | (Type::Iterator(x), Type::Iterator(y)) => same_shape_in(x, y, erased, seen),
        (Type::Map { key: k1, value: x, .. }, Type::Map { key: k2, value: y, .. }) => k1 == k2 && same_shape_in(x, y, erased, seen),
        (Type::FixedArray(xs), Type::FixedArray(ys)) => xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| same_shape_in(x, y, erased, seen)),
        (Type::Object { fields: f1, .. }, Type::Object { fields: f2, .. }) => {
            f1.len() == f2.len() && f1.iter().all(|(k, x)| f2.get(k).is_some_and(|y| same_shape_in(x, y, erased, seen)))
        }
        (Type::Union(xs), Type::Union(ys)) => {
            if !seen.insert((a.to_string(), b.to_string())) {
                return true;
            }
            let (xs, ys) = (flat_members(xs), flat_members(ys));
            xs.iter().all(|x| ys.iter().any(|y| same_shape_in(x, y, erased, seen))) && ys.iter().all(|y| xs.iter().any(|x| same_shape_in(x, y, erased, seen)))
        }
        (
            Type::Function { params: p1, ret: r1, .. },
            Type::Function { params: p2, ret: r2, .. },
        ) => p1.len() == p2.len() && p1.iter().zip(p2).all(|(x, y)| same_shape_in(x, y, erased, seen)) && same_shape_in(r1, r2, erased, seen),
        _ => false,
    }
}

/// The members of a union, with those of any named union among them in its place.
pub(crate) fn flat_members(members: &[Type]) -> Vec<Type> {
    fn add(member: &Type, depth: u32, out: &mut Vec<Type>) {
        match unfold(member) {
            Some(Type::Union(inner)) if depth < 8 => inner.iter().for_each(|m| add(m, depth + 1, out)),
            _ => match member {
                Type::Union(inner) => inner.iter().for_each(|m| add(m, depth, out)),
                other => out.push(other.clone()),
            },
        }
    }
    let mut out = Vec::new();
    members.iter().for_each(|m| add(m, 0, &mut out));
    out
}

/// True when the record the caller passes (`real`) is typed exactly as the record a parameter declares.
pub fn record_is_exact(declared: &Type, real: &Type) -> bool {
    same_shape(real, declared)
}

/// Whether two record types (either may be nullable) are declared alike, literal types included.
/// Layouts are spelled with the literal types erased, so records that share one may still have to be
/// kept apart: what decides whether a value is shared is the declarations, what decides offsets is
/// the layout. Only recursive records have a declared body here; the others are alike.
pub fn declared_alike(a: &Type, b: &Type) -> bool {
    fn name(ty: &Type) -> Option<&String> {
        match ty {
            Type::Named(n) | Type::Object { name: Some(n), .. } => Some(n),
            Type::Union(members) => members.iter().find(|m| !matches!(m, Type::Null)).and_then(name),
            _ => None,
        }
    }
    let (Some(n), Some(m)) = (name(a), name(b)) else { return true };
    if n == m {
        return true;
    }
    match (Type::alias_body(n), Type::alias_body(m)) {
        (Some(x), Some(y)) => same_shape(&x, &y),
        _ => true,
    }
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
    anon_fn: &'a dyn Fn(&TypedExpr) -> Option<std::rc::Rc<TypedExpr>>,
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
    /// Set when judging a parameter that holds a copy of the caller's record.
    copy_sub: Option<&'a CopySub<'a>>,
    copy_use: CopyUse,
    fn_depth: usize,
    /// Every write through a copy, when the whole of a module is walked.
    copy_writes: Vec<Reject>,
    /// The type each slot was declared with: a read at another record type is a converted copy.
    decl: Option<&'a HashMap<usize, Type>>,
    /// Slots that hold a caller's record of a known type (an inline record parameter and its aliases).
    layouts: HashMap<usize, Type>,
    layout_sub: Option<&'a LayoutSub<'a>>,
    /// Whether a known function takes the caller's own record at an argument position (an inline record parameter).
    shares: Option<&'a SharesFn<'a>>,
    /// A call of a known function whose declared record return converts a shared record to a copy.
    returned_copy: Option<&'a ReturnedCopyFn<'a>>,
    /// Set when judging a specialised body: the slots holding a record parameter or a part of one.
    /// A conversion of a nested record read from them to fewer fields is a copy of the caller's record.
    nested: Option<HashMap<usize, String>>,
    /// Slots bound inside the body.
    bound: HashSet<usize>,
    /// The closures that return a copy, by the slot each is bound to.
    closures: HashMap<usize, Kind>,
    /// What the function literal evaluated last returns.
    last_result: Kind,
}

fn is_fresh_literal(e: &TypedExpr) -> bool {
    match e {
        TypedExpr::MakeObject { .. } | TypedExpr::MakeArray { .. } => true,
        TypedExpr::Coerce { expr, .. } => is_fresh_literal(expr),
        _ => false,
    }
}

impl Walker<'_> {
    fn derive(&mut self, slot: usize, value: &TypedExpr) {
        if let Some(roots) = &mut self.nested {
            if derived(roots, value) {
                let path = part_path(roots, value).unwrap_or_default();
                roots.insert(slot, path);
            }
        }
    }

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

    /// The kind of `value` once it sits in a slot of type `slot`: a union may have to copy it.
    fn enters(&self, value: &TypedExpr, slot: Option<&Type>, k: Kind) -> Kind {
        match slot {
            Some(slot) if self.decl.is_some() && matches!(k, Kind::Plain) && copied_into_choice(value, &value.ty_ref(), slot) => {
                Kind::Copied(slot.clone(), value.ty(), String::new())
            }
            _ => k,
        }
    }

    /// A local list or map that a converted copy was stored into hands copies back.
    fn holds(&mut self, container: &TypedExpr, copy: &Kind) {
        let mut inner = container;
        while let TypedExpr::Coerce { expr, .. } = inner {
            inner = expr;
        }
        if let (true, TypedExpr::LocalGet { slot, .. }) = (self.decl.is_some(), inner) {
            self.env.insert(*slot, Kind::Elems(Box::new(copy.clone())));
        }
    }

    fn hand_to(&mut self, function: usize, position: usize) {
        if !self.copy_use.handed.contains(&(function, position)) {
            self.copy_use.handed.push((function, position));
        }
    }

    fn note_kept(&mut self, k: &Kind) {
        if self.copy_use.kept_copy.is_none() {
            self.copy_use.kept_copy = first_copied(k);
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
            Kind::Copied(p, l, path) => {
                let (pu, lu) = (unfolded(&non_null(&p)), unfolded(&non_null(&l)));
                let (pf, lf, seg) = match (&pu, sel) {
                    (Type::Object { fields: pf, .. }, Some(f)) => {
                        let lf = match &lu {
                            Type::Object { fields: lf, .. } => lf.get(f).cloned(),
                            Type::Map { value, .. } => Some((**value).clone()),
                            other if other.is_any_val() => Some(lu.clone()),
                            Type::Union(ms) => member_field(ms, &pu, f),
                            _ => None,
                        };
                        match pf.get(f) {
                            Some(a) => (a.clone(), lf, format!("[\"{}\"]", f)),
                            None => return Kind::Plain,
                        }
                    }
                    (Type::Array(a), _) | (Type::Map { value: a, .. }, _) => {
                        let lf = match &lu {
                            Type::Array(b) | Type::Map { value: b, .. } => Some((**b).clone()),
                            other if other.is_any_val() => Some(lu.clone()),
                            _ => None,
                        };
                        ((**a).clone(), lf, "[..]".to_string())
                    }
                    _ => return Self::norm(Kind::Copied(p.clone(), l.clone(), path), result_ty),
                };
                match lf {
                    Some(lf) if !conversion_copies(&lf, &pf) => Self::norm(Kind::Exact, result_ty),
                    Some(lf) => Self::norm(Kind::Copied(pf, lf, format!("{}{}", path, seg)), result_ty),
                    None => Self::norm(Kind::Copied(pf.clone(), pf, format!("{}{}", path, seg)), result_ty),
                }
            }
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
                let path = match sel {
                    Some(f) => format!("{}[\"{}\"]", path, f),
                    None => path.clone(),
                };
                let r = Reject { param: self.param.clone(), reason: RejectReason::WriteToCopy { path, declared: p.clone(), caller: l.clone() }, span };
                self.copy_writes.push(r.clone());
                self.refuse(r);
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
                        let typed = !matches!(pd, Type::TypeVar(_)) && !matches!(ld, Type::TypeVar(_));
                        if pd == ld || typed && same_shape(&ld, &pd) {
                            self.may_write = true;
                        } else {
                            let reason = RejectReason::Write { path: full, declared: pd, caller: ld };
                            self.refuse(Reject { param: self.param.clone(), reason, span });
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

    /// The caller's record type behind an argument that is an inline record parameter or an alias of one.
    fn arg_layout(&self, a: &TypedExpr) -> Option<Type> {
        match a {
            TypedExpr::Coerce { expr, .. } => self.arg_layout(expr),
            TypedExpr::LocalGet { slot, .. } => self.layouts.get(slot).cloned(),
            _ => None,
        }
    }

    /// Bind the names a pattern introduces when it matches a copy `k`.
    fn bind_copied_pattern(&mut self, pat: &TypedPattern, k: &Kind) {
        match pat {
            TypedPattern::Binding(slot, _, _) => {
                self.env.insert(*slot, k.clone());
            }
            TypedPattern::Object { fields, .. } => {
                for f in fields {
                    let fk = self.project(k.clone(), Some(&f.key), &f.ty);
                    if let Some(slot) = f.binding_slot {
                        if !matches!(fk, Kind::Plain) {
                            self.env.insert(slot, fk.clone());
                        }
                    }
                    if let Some(t) = &f.type_test {
                        self.bind_copied_pattern(t, &fk);
                    }
                }
            }
            TypedPattern::Array { elements, .. } => {
                for e in elements {
                    let ety = match e {
                        TypedPattern::Binding(_, t, _) => t.clone(),
                        _ => Type::Null,
                    };
                    let ek = self.project(k.clone(), None, &ety);
                    self.bind_copied_pattern(e, &ek);
                }
            }
            _ => {}
        }
    }

    /// Keep the first write that cannot be shown safe, one that is certainly lost before one that is
    /// only possibly lost.
    fn refuse(&mut self, r: Reject) {
        if self.reject.as_ref().is_none_or(|old| old.only_possible() && !r.only_possible()) {
            self.reject = Some(r);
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
                self.refuse(Reject { param: self.param.clone(), reason: r.reason, span });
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
        self.arg_written_as(func, idx, Kind::Exact)
    }

    fn arg_written_as(&self, func: &TypedExpr, idx: usize, seed: Kind) -> bool {
        if self.depth >= 3 {
            return true;
        }
        let Some(def) = (self.anon_fn)(func) else { return true };
        let TypedExpr::Function { params, body, .. } = &*def else { return true };
        let Some(p) = params.get(idx) else { return true };
        let mut env = HashMap::new();
        env.insert(p.slot, seed);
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
            copy_sub: None,
            copy_use: CopyUse::default(),
            fn_depth: 0,
            copy_writes: Vec::new(),
            decl: None,
            layouts: HashMap::new(),
            layout_sub: None,
            shares: None,
            returned_copy: None,
            nested: None,
            bound: HashSet::new(),
            closures: HashMap::new(),
            last_result: Kind::Plain,
        };
        let top = w.eval(&body);
        w.escape(&top);
        w.may_write || w.any_write || w.opaque || w.any_index_set
    }

    fn eval(&mut self, e: &TypedExpr) -> Kind {
        let k = self.eval_inner(e);
        // A write through a narrowing of a boxed value reads the stored value at the dynamic type, and a
        // generic function hands a copy on at its type parameter.
        let k = if matches!(k, Kind::Copied(..)) && (e.ty_ref().is_any_val() || matches!(*e.ty_ref(), Type::TypeVar(_))) { k } else { Self::norm(k, &e.ty_ref()) };
        match (&k, &*e.ty_ref()) {
            (Kind::View(..), Type::TypeVar(id)) if lin_check::compat::record_bound(*id).is_some() => Kind::AtT(Box::new(k)),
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

    /// What reading `slot` at type `ty` gives.
    fn local(&self, slot: usize, ty: &Type) -> Kind {
        let held = self.env.get(&slot);
        match self.decl.and_then(|d| d.get(&slot)) {
            Some(d) if d != ty && conversion_copies(d, ty) && !held.is_some_and(contains_copied) => Kind::Copied(ty.clone(), d.clone(), String::new()),
            _ => held.cloned().unwrap_or(Kind::Plain),
        }
    }

    fn eval_inner(&mut self, e: &TypedExpr) -> Kind {
        match e {
            TypedExpr::LocalGet { slot, ty, .. } => self.local(*slot, ty),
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
                let stores_into_container = matches!(*object.ty_ref(), Type::Map { .. } | Type::Array(_))
                    && matches!(object.as_ref(), TypedExpr::LocalGet { slot, .. } if !self.may_alias.contains(slot));
                self.any_index_set |= !matches!(ko, Kind::Cell(_) | Kind::Elems(_)) && !stores_into_container;
                let kk = self.eval(key);
                self.escape(&kk);
                let kv = self.eval(value);
                let slot = match (unfolded(&object.ty_ref()), key.as_ref()) {
                    (Type::FixedArray(positions), TypedExpr::IntLit(i, ..)) => usize::try_from(*i).ok().and_then(|i| positions.get(i).cloned()),
                    _ => element_type(&object.ty_ref()),
                };
                let kv = self.enters(value, slot.as_ref(), kv);
                self.escape(&kv);
                if let Kind::Copied(..) = kv {
                    self.holds(object, &kv);
                }
                if contains_copied(&kv) && !matches!(ko, Kind::Cell(_) | Kind::Elems(_)) {
                    self.copy_use.kept = true;
                    self.note_kept(&kv);
                }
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
                let result_ty = e.ty_ref();
                let kf = self.eval(func);
                self.escape(&kf);
                let callee = (self.classify)(func);
                let param_tys: Vec<Type> = match &*func.ty_ref() {
                    Type::Function { params, .. } => params.clone(),
                    _ => Vec::new(),
                };
                let mut element_view: Option<(Type, Kind)> = None;
                let mut element_tv: Option<u32> = None;
                let mut ret_copied: Option<Kind> = None;
                // A copy named among the arguments, known before a callback to its left is walked.
                let mut given: Option<(Type, Type)> = args.iter().find_map(|a| match strip_coerce(a) {
                    TypedExpr::LocalGet { slot, ty, .. } => copy_held(&self.local(*slot, ty)),
                    _ => None,
                });
                let mut makes_own = false;
                for (i, a) in args.iter().enumerate() {
                    // A callback beside a copy, taking a value of its type, is taken to be handed it.
                    if let (TypedExpr::Function { params, .. }, Some((p, l))) = (strip_coerce(a), &given) {
                        for param in params.iter().filter(|param| !param.ty.contains_type_var() && same_shape(&param.ty, p)) {
                            self.env.entry(param.slot).or_insert_with(|| Kind::Copied(p.clone(), l.clone(), FLOWED_COPY.to_string()));
                        }
                    }
                    // A callback over a looser view of an array or map is handed its elements: they are
                    // the view's elements, so a write to one is judged like a write through the view.
                    if let (TypedExpr::Function { params, .. }, Some((pf, ek))) = (a, &element_view) {
                        if let Some(p0) = params.first().filter(|p| p.ty == *pf) {
                            self.env.insert(p0.slot, ek.clone());
                        }
                    }
                    let k = self.eval(a);
                    if let TypedExpr::Function { body, .. } = strip_coerce(a) {
                        makes_own |= is_fresh_literal(body);
                        given = given.or_else(|| copy_held(&self.last_result));
                    }
                    let k = match (self.arg_layout(a), param_tys.get(i)) {
                        (Some(l), Some(p)) if !p.contains_type_var() && conversion_copies(&l, p) && !matches!(p, Type::Array(_) | Type::Map { .. }) => {
                            Kind::Copied(p.clone(), l, String::new())
                        }
                        (Some(l), Some(p)) if lin_check::compat::record_bound_of(p).is_some() => {
                            // Handed on to another inline record parameter: that function sees the same record.
                            if let Some(cs) = self.layout_sub {
                                if let Some(r) = cs(func, i, &l) {
                                    let r = Reject { param: self.param.clone(), reason: r.reason, span: a.span() };
                                    self.copy_writes.push(r.clone());
                                    self.refuse(r);
                                }
                            }
                            k
                        }
                        // A named or local record of another layout handed to a record parameter is a copy
                        // there: what the callee returns of it is still that copy.
                        (None, Some(p)) if self.decl.is_some() && matches!(k, Kind::Plain) && matches!(p, Type::Object { .. } | Type::Named(_) | Type::Union(_)) && !p.contains_type_var() && !self.shares.is_some_and(|s| s(func, i)) => {
                            let mut inner = a;
                            while let TypedExpr::Coerce { expr, .. } = inner {
                                inner = expr;
                            }
                            let named = matches!(inner, TypedExpr::LocalGet { .. } | TypedExpr::Index { .. } | TypedExpr::FieldGet { .. });
                            if named && conversion_copies(&inner.ty(), p) { Kind::Copied(p.clone(), inner.ty(), String::new()) } else { k }
                        }
                        _ => k,
                    };
                    given = given.or_else(|| copy_held(&k));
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
                    // Likewise a callback over an array that holds copies of the caller's records.
                    if element_view.is_none() {
                        if let Kind::Elems(ek) = &k {
                            if let (true, Kind::Copied(declared, ..)) = (self.nested.is_some(), &**ek) {
                                element_view = Some((declared.clone(), (**ek).clone()));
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
                                if let Some(into) = writes.first().and_then(|&w| args.get(w)) {
                                    let k = self.enters(a, element_type(&into.ty_ref()).as_ref(), k.clone());
                                    if let Kind::Copied(..) = k {
                                        self.holds(into, &k);
                                    }
                                }
                                self.escape(&k);
                                self.copy_use.kept |= contains_copied(&k);
                                self.note_kept(&k);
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
                        (Kind::Copied(p, l, path), Callee::Library { .. } | Callee::Anon | Callee::Unknown) if self.copy_sub.is_some() && !matches!(callee, Callee::Library { .. }) => {
                            match (self.copy_sub.unwrap())(func, i, p, l) {
                                Some(mut u) => {
                                    let copy_sub = self.copy_sub.unwrap();
                                    u.follow_handed(args, &|f, j| copy_sub(f, j, p, l));
                                    for &(param, position) in &u.handed {
                                        if let Some(TypedExpr::LocalGet { slot, .. }) = args.get(param).map(|a| strip_coerce(a)) {
                                            self.hand_to(*slot, position);
                                        }
                                    }
                                    self.copy_use.kept |= u.kept;
                                    if u.kept || u.passed_unknown.is_some() {
                                        self.note_kept(&k);
                                    }
                                    if u.returned {
                                        ret_copied = Some((0..u.held_at).fold(k.clone(), |k, _| Kind::Elems(Box::new(k))));
                                    }
                                    if self.copy_use.passed_unknown.is_none() {
                                        self.copy_use.passed_unknown = u.passed_unknown;
                                    }
                                    if let Some(write) = &u.write {
                                        self.any_write = true;
                                        let path = match &write.reason {
                                            RejectReason::WriteToCopy { path: inner, .. } if is_flowed(inner) && !is_flowed(path) => format!("{FLOWED_COPY}{path}"),
                                            _ => path.clone(),
                                        };
                                        let r = Reject {
                                            param: self.param.clone(),
                                            reason: RejectReason::WriteToCopy { path, declared: p.clone(), caller: l.clone() },
                                            span: a.span(),
                                        };
                                        self.copy_writes.push(r.clone());
                                        self.refuse(r);
                                    }
                                }
                                None => {
                                    if let TypedExpr::LocalGet { slot, .. } = strip_coerce(func) {
                                        self.hand_to(*slot, i);
                                    }
                                    if self.copy_use.passed_unknown.is_none() {
                                        self.copy_use.passed_unknown = Some(*span);
                                        self.note_kept(&k);
                                    }
                                }
                            }
                        }
                        (Kind::Copied(p, l, path), Callee::Library { .. } | Callee::Anon) => {
                            let writes = matches!(callee, Callee::Library { .. }) || self.arg_written(func, i);
                            if writes {
                                self.any_write = true;
                                let reason = RejectReason::WriteToCopy { path: path.clone(), declared: p.clone(), caller: l.clone() };
                                self.refuse(Reject { param: self.param.clone(), reason, span: *span });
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
                            let reason = RejectReason::Passed { callee: name.clone(), path: path.clone(), declared: p.clone(), caller: l.clone() };
                            self.refuse(Reject { param: self.param.clone(), reason, span: *span });
                        }
                        (Kind::View(..), Callee::Unknown) => {
                            self.opaque = true;
                            self.may_write = true;
                        }
                    }
                }
                // A function that hands back the elements it was given (`filter`, `find`, `at`) hands back
                // the copies when the elements of the view are copies.
                if let (Some((pf, ek @ Kind::Copied(..))), Some(t), Type::Function { ret, .. }) = (element_view, element_tv, &*func.ty_ref()) {
                    let is_elem = |r: &Type| matches!(r, Type::TypeVar(x) if *x == t);
                    match &**ret {
                        r if is_elem(r) => return ek,
                        Type::Union(ms) if ms.iter().any(is_elem) && result_ty.without_null().is_some_and(|r| r == pf) => return ek,
                        Type::Array(e) | Type::Map { value: e, .. } if is_elem(e) => return Kind::Elems(Box::new(ek)),
                        _ => {}
                    }
                }
                if let Some(k) = ret_copied {
                    return k;
                }
                if let Some((declared, origin)) = self.returned_copy.and_then(|f| f(func, args)) {
                    return Kind::Copied(declared, origin, RETURNED_COPY.to_string());
                }
                if let TypedExpr::LocalGet { slot, .. } = strip_coerce(func) {
                    if let Some(k) = self.closures.get(slot) {
                        return k.clone();
                    }
                }
                // A generic callee may hand back what it was given, as itself or inside what it builds.
                // A call's own type is instantiated; the callee's declaration says whether it is generic.
                let declared = match strip_coerce(func) {
                    TypedExpr::LocalGet { slot, .. } => self.decl.and_then(|d| d.get(slot)).cloned(),
                    _ => None,
                };
                let generic = matches!(&*declared.map_or_else(|| func.ty_ref(), std::borrow::Cow::Owned), Type::Function { ret, .. } if ret.contains_type_var());
                if let (true, false, Some((p, l))) = (generic && self.decl.is_some(), makes_own, given) {
                    let copy = Kind::Copied(p.clone(), l, FLOWED_COPY.to_string());
                    if let Some(k) = kind_holding(&result_ty, &copy, &p, 0) {
                        return k;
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
            TypedExpr::LocalSet { slot, value, .. } => {
                let k = self.eval(value);
                let k = self.enters(value, self.decl.and_then(|d| d.get(slot)), k);
                self.escape(&k);
                self.derive(*slot, value);
                if let c @ Kind::Copied(..) = strip_t(k) {
                    self.copy_use.kept |= self.nested.is_some() && !self.bound.contains(slot);
                    self.note_kept(&c);
                    self.env.insert(*slot, c);
                }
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
                    for s in &slots {
                        self.derive(*s, scrutinee);
                    }
                    match &ks {
                        Kind::Exact => {
                            for s in &slots {
                                self.env.insert(*s, Kind::Exact);
                            }
                        }
                        Kind::Plain => {}
                        Kind::Copied(..) => match &arm.pattern {
                            TypedMatchPattern::Is(p) | TypedMatchPattern::Has(p) => self.bind_copied_pattern(p, &ks),
                            TypedMatchPattern::Else => {}
                        },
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
                self.fn_depth += 1;
                let k = self.eval(body);
                self.fn_depth -= 1;
                self.escape(&k);
                self.copy_use.kept |= contains_copied(&k);
                self.note_kept(&k);
                self.last_result = k;
                Kind::Plain
            }
            TypedExpr::Return { value, .. } => {
                let k = self.eval(value);
                self.escape(&k);
                self.copy_use.kept |= self.nested.is_some() && holds_copied(&k);
                self.note_kept(&k);
                if self.fn_depth == 0 {
                    self.copy_use.note_returned(&k);
                }
                self.copy_use.kept |= self.fn_depth > 0 && contains_copied(&k);
                Kind::Plain
            }
            TypedExpr::Retag { expr, .. } => self.eval(expr),
            TypedExpr::Coerce { expr, from, to, .. } => {
                let k = self.eval(expr);
                if let Some(roots) = &self.nested {
                    if is_narrowing(from, to) {
                        if let Some(path) = part_path(roots, expr) {
                            return Kind::Copied(to.clone(), from.clone(), path);
                        }
                    }
                }
                if self.decl.is_some() && matches!(k, Kind::Plain) && copied_into_choice(expr, from, to) {
                    Kind::Copied(to.clone(), from.clone(), String::new())
                } else {
                    k
                }
            }
            TypedExpr::BinaryOp { left, right, .. } => {
                let a = self.eval(left);
                let b = self.eval(right);
                self.merge(a, b)
            }
            TypedExpr::UnaryOp { operand, .. } => self.eval(operand),
            TypedExpr::Is { expr, .. } => {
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
                // A record's own field holds the record it is given; only a map may store a copy.
                let slot = match unfolded(&e.ty_ref()) {
                    Type::Map { value, .. } => Some(*value),
                    _ => None,
                };
                for (k, v) in fields {
                    let kind = self.eval(v);
                    let kind = self.enters(v, slot.as_ref(), kind);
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
                let mut computed = None;
                for (k, v) in computed_fields {
                    self.eval_all([k]);
                    let kind = self.eval(v);
                    let kind = self.enters(v, slot.as_ref(), kind);
                    self.escape(&kind);
                    if let Kind::Copied(..) = kind {
                        computed = Some(Kind::Elems(Box::new(kind)));
                    }
                }
                match computed {
                    Some(k) if cell.is_empty() => k,
                    _ if cell.is_empty() => Kind::Plain,
                    _ => Kind::Cell(cell),
                }
            }
            TypedExpr::MakeArray { elements, spreads, .. } => {
                let mut elem = Kind::Plain;
                let ty = e.ty_ref();
                for (i, e) in elements.iter().enumerate() {
                    let k = self.eval(e);
                    let slot = match &*ty {
                        Type::Array(elem) => Some(&**elem),
                        Type::FixedArray(elems) => elems.get(i),
                        _ => None,
                    };
                    let k = self.enters(e, slot, k);
                    elem = self.merge(elem, k);
                }
                for (_, sp) in spreads {
                    let k = self.eval(sp);
                    self.escape(&k);
                    if let Kind::Elems(spread) = strip_t(k) {
                        if let c @ Kind::Copied(..) = *spread {
                            elem = self.merge(elem, c);
                        }
                    }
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
            TypedExpr::IntLit(..) | TypedExpr::FloatLit(..) | TypedExpr::StringLit(..) | TypedExpr::BoolLit(..) | TypedExpr::NullLit(..) | TypedExpr::Fault { .. } => Kind::Plain,
        }
    }

    fn stmt(&mut self, s: &TypedStmt) {
        match s {
            TypedStmt::Val { slot, value, annotated, ty, .. } => {
                self.bound.insert(*slot);
                let k = self.eval(value);
                // An annotation asks for a copy.
                if *annotated && self.nested.is_some() {
                    return;
                }
                if matches!(strip_coerce(value), TypedExpr::Function { .. }) && copy_held(&self.last_result).is_some() {
                    let flowed = match &self.last_result {
                        Kind::Copied(p, l, _) => Kind::Copied(p.clone(), l.clone(), FLOWED_COPY.to_string()),
                        k => k.clone(),
                    };
                    self.closures.insert(*slot, flowed);
                }
                self.derive(*slot, value);
                let k = self.enters(value, Some(ty), k);
                // An annotation that names another record type asks for the copy.
                let k = match k {
                    Kind::Copied(p, caller, path) if is_narrowed_to(value, ty, &caller) => Kind::Copied(p, caller, path),
                    Kind::Copied(p, ..) if *annotated && self.decl.is_some() && p == *ty && !is_choice(ty) && matches!(value, TypedExpr::LocalGet { .. } | TypedExpr::Coerce { .. }) => Kind::Plain,
                    k => k,
                };
                if let Some(l) = self.arg_layout(value) {
                    self.layouts.insert(*slot, l);
                }
                if !is_fresh_literal(value) {
                    self.may_alias.insert(*slot);
                }
                if !matches!(k, Kind::Plain) {
                    self.env.insert(*slot, k);
                }
            }
            TypedStmt::Var { slot, value, annotated, ty, .. } => {
                self.bound.insert(*slot);
                let k = self.eval(value);
                if *annotated && self.nested.is_some() {
                    return;
                }
                self.derive(*slot, value);
                let k = strip_t(self.enters(value, Some(ty), k));
                self.may_alias.insert(*slot);
                match k {
                    Kind::Exact => {
                        self.env.insert(*slot, Kind::Exact);
                    }
                    view @ Kind::View(Type::Array(_) | Type::Map { .. }, _, _) => {
                        self.env.insert(*slot, view);
                    }
                    c @ Kind::Copied(..) => {
                        self.env.insert(*slot, c);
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
                    self.bound.insert(*slot);
                    self.derive(*slot, value);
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

/// A record declaring some of the fields of `natural`, at the same types: converting to it copies.
pub(crate) fn is_narrowing(natural: &Type, declared: &Type) -> bool {
    let (Type::Object { fields: nf, sealed: true, .. }, Type::Object { fields: df, sealed: true, .. }) = (unfolded(natural), unfolded(declared)) else { return false };
    nf != df && df.iter().all(|(k, t)| nf.get(k).is_some_and(|n| n == t || is_narrowing(n, t)))
}

/// Whether `e` may evaluate to a slot of `roots` or a part of one.
fn derived(roots: &HashMap<usize, String>, e: &TypedExpr) -> bool {
    match e {
        TypedExpr::LocalGet { slot, .. } => roots.contains_key(slot),
        TypedExpr::Coerce { expr, .. } => derived(roots, expr),
        TypedExpr::FieldGet { object, .. } | TypedExpr::Index { object, .. } => derived(roots, object),
        TypedExpr::Block { expr, .. } => derived(roots, expr),
        TypedExpr::If { then_br, else_br, .. } => derived(roots, then_br) || derived(roots, else_br),
        TypedExpr::Match { arms, .. } => arms.iter().any(|a| derived(roots, &a.body)),
        _ => false,
    }
}

/// How `e` reads a part of a slot of `roots`, as field selectors (`["r"]`).
fn part_path(roots: &HashMap<usize, String>, e: &TypedExpr) -> Option<String> {
    let field = |object: &TypedExpr, name: &str| {
        derived(roots, object).then(|| format!("{}[\"{}\"]", part_path(roots, object).unwrap_or_default(), name))
    };
    match e {
        TypedExpr::FieldGet { object, field: f, .. } => field(object, f),
        TypedExpr::Index { object, key, .. } => match Walker::key_sel(key) {
            Some(k) => field(object, k),
            None => derived(roots, object).then(|| "[..]".to_string()),
        },
        TypedExpr::LocalGet { slot, .. } => roots.get(slot).cloned(),
        TypedExpr::Coerce { expr, .. } => part_path(roots, expr),
        TypedExpr::Block { expr, .. } => part_path(roots, expr),
        TypedExpr::If { then_br, else_br, .. } => part_path(roots, then_br).or_else(|| part_path(roots, else_br)),
        TypedExpr::Match { arms, .. } => arms.iter().find_map(|a| part_path(roots, &a.body)),
        _ => None,
    }
}

/// A copy held inside a record or array, which outlives the expression that made it.
fn holds_copied(k: &Kind) -> bool {
    !matches!(k, Kind::Copied(..)) && contains_copied(k)
}

/// A lost write of a body specialised at caller layouts: what it does with a copy of a nested record
/// of its record parameter `root`.
pub enum NestedLoss {
    /// Written through, here or by a function it is passed to.
    Written(Reject),
    /// Stored, captured by a returned closure, or passed to a function that cannot be looked into.
    Kept(Option<(Type, String)>),
}

#[allow(clippy::too_many_arguments)]
pub fn judge_nested_copies(
    body: &TypedExpr,
    root: &TypedParam,
    classify: &dyn Fn(&TypedExpr) -> Callee,
    anon_fn: &dyn Fn(&TypedExpr) -> Option<std::rc::Rc<TypedExpr>>,
    sub: &SubJudge<'_>,
    copy_sub: &CopySub<'_>,
    returned_copy: &ReturnedCopyFn<'_>,
) -> Option<NestedLoss> {
    let mut w = Walker {
        classify,
        anon_fn,
        sub,
        depth: 0,
        env: HashMap::new(),
        param: root.name.clone(),
        reject: None,
        escaped: false,
        opaque: false,
        may_write: false,
        any_write: false,
        any_index_set: false,
        may_alias: HashSet::new(),
        copy_sub: Some(copy_sub),
        copy_use: CopyUse::default(),
        fn_depth: 0,
        copy_writes: Vec::new(),
        decl: None,
        layouts: HashMap::new(),
        layout_sub: None,
        shares: None,
        returned_copy: Some(returned_copy),
        nested: Some(HashMap::from([(root.slot, String::new())])),
        bound: HashSet::new(),
        closures: HashMap::new(),
        last_result: Kind::Plain,
    };
    let top = w.eval(body);
    if let Some(r) = w.reject.filter(|r| matches!(r.reason, RejectReason::WriteToCopy { .. }) && !r.only_possible()) {
        return Some(NestedLoss::Written(r));
    }
    (w.copy_use.kept || w.copy_use.passed_unknown.is_some() || holds_copied(&top))
        .then(|| NestedLoss::Kept(w.copy_use.kept_copy.take().or_else(|| first_copied(&top))))
}

/// Decide whether `body` (of a function with `params`) may share each caller record in `layouts`
/// (`(param index, the caller's record type)`) under the declared parameter types.
pub fn judge(
    params: &[TypedParam],
    body: &TypedExpr,
    layouts: &[(usize, Type)],
    classify: &dyn Fn(&TypedExpr) -> Callee,
    anon_fn: &dyn Fn(&TypedExpr) -> Option<std::rc::Rc<TypedExpr>>,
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
    let mut w = Walker { classify, anon_fn, sub, depth: 0, env, param: name, reject: None, escaped: false, opaque: false, may_write: false, any_write: false, any_index_set: false, may_alias: HashSet::new(), copy_sub: None, copy_use: CopyUse::default(), fn_depth: 0, copy_writes: Vec::new(), decl: None, layouts: HashMap::new(), layout_sub: None, shares: None, returned_copy: None, nested: None, bound: HashSet::new(), closures: HashMap::new(), last_result: Kind::Plain };
    let top = w.eval(body);
    w.escape(&top);
    // A function cannot be refused a specialisation over a write that is only possibly lost.
    if let Some(r) = w.reject.filter(|r| !r.only_possible()) {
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

/// What `body` does with the parameter at `idx` when that parameter holds a copy (typed `declared`)
/// of a caller's value typed `caller`.
#[allow(clippy::too_many_arguments)]
pub fn judge_copy(
    params: &[TypedParam],
    body: &TypedExpr,
    idx: usize,
    declared: &Type,
    caller: &Type,
    classify: &dyn Fn(&TypedExpr) -> Callee,
    anon_fn: &dyn Fn(&TypedExpr) -> Option<std::rc::Rc<TypedExpr>>,
    sub: &SubJudge<'_>,
    copy_sub: &CopySub<'_>,
) -> CopyUse {
    let Some(p) = params.get(idx) else { return CopyUse::default() };
    let mut env: HashMap<usize, Kind> = HashMap::new();
    env.insert(p.slot, Kind::Copied(declared.clone(), caller.clone(), String::new()));
    let mut w = Walker {
        classify,
        anon_fn,
        sub,
        depth: 0,
        env,
        param: p.name.clone(),
        reject: None,
        escaped: false,
        opaque: false,
        may_write: false,
        any_write: false,
        any_index_set: false,
        may_alias: HashSet::new(),
        copy_sub: Some(copy_sub),
        copy_use: CopyUse::default(),
        fn_depth: 0,
        copy_writes: Vec::new(),
        decl: None,
        layouts: HashMap::new(),
        layout_sub: None,
        shares: None,
        returned_copy: None,
        nested: None,
        bound: HashSet::new(),
        closures: HashMap::new(),
        last_result: Kind::Plain,
    };
    let top = w.eval(body);
    let mut u = w.copy_use;
    u.note_returned(&top);
    u.handed = u.handed.iter().filter_map(|&(slot, j)| Some((params.iter().position(|p| p.slot == slot)?, j))).collect();
    u.write = w.reject.filter(|r| matches!(r.reason, RejectReason::WriteToCopy { .. }));
    u
}

/// Every write in `stmts` (the statements of a module) that goes through a converted copy of a
/// narrowed value: a binding declared with one type and read as a record of another layout.
pub fn module_copy_writes(
    stmts: &[TypedStmt],
    decl: &HashMap<usize, Type>,
    classify: &dyn Fn(&TypedExpr) -> Callee,
    anon_fn: &dyn Fn(&TypedExpr) -> Option<std::rc::Rc<TypedExpr>>,
    sub: &SubJudge<'_>,
    copy_sub: &CopySub<'_>,
    shares: &SharesFn<'_>,
    returned_copy: &ReturnedCopyFn<'_>,
) -> Vec<Reject> {
    let mut w = Walker {
        classify,
        anon_fn,
        sub,
        depth: 0,
        env: HashMap::new(),
        param: String::new(),
        reject: None,
        escaped: false,
        opaque: false,
        may_write: false,
        any_write: false,
        any_index_set: false,
        may_alias: HashSet::new(),
        copy_sub: Some(copy_sub),
        copy_use: CopyUse::default(),
        fn_depth: 0,
        copy_writes: Vec::new(),
        decl: Some(decl),
        layouts: HashMap::new(),
        layout_sub: None,
        shares: Some(shares),
        returned_copy: Some(returned_copy),
        nested: None,
        bound: HashSet::new(),
        closures: HashMap::new(),
        last_result: Kind::Plain,
    };
    for s in stmts {
        w.stmt(s);
    }
    w.copy_writes
}

/// The first lost write of `body` when its inline record parameter at `idx` holds a caller's record
/// typed `caller`: the parameter (or an alias) handed to a function that takes a copy and writes it.
#[allow(clippy::too_many_arguments)]
pub fn judge_layout(
    params: &[TypedParam],
    body: &TypedExpr,
    idx: usize,
    caller: &Type,
    classify: &dyn Fn(&TypedExpr) -> Callee,
    anon_fn: &dyn Fn(&TypedExpr) -> Option<std::rc::Rc<TypedExpr>>,
    sub: &SubJudge<'_>,
    copy_sub: &CopySub<'_>,
    layout_sub: &LayoutSub<'_>,
) -> Option<Reject> {
    let p = params.get(idx)?;
    let mut w = Walker {
        classify,
        anon_fn,
        sub,
        depth: 0,
        env: HashMap::new(),
        param: p.name.clone(),
        reject: None,
        escaped: false,
        opaque: false,
        may_write: false,
        any_write: false,
        any_index_set: false,
        may_alias: HashSet::new(),
        copy_sub: Some(copy_sub),
        copy_use: CopyUse::default(),
        fn_depth: 0,
        copy_writes: Vec::new(),
        decl: None,
        layouts: HashMap::from([(p.slot, caller.clone())]),
        layout_sub: Some(layout_sub),
        shares: None,
        returned_copy: None,
        nested: None,
        bound: HashSet::new(),
        closures: HashMap::new(),
        last_result: Kind::Plain,
    };
    w.eval(body);
    w.copy_writes.into_iter().next()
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
