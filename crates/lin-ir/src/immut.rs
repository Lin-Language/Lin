//! Whole-program inferred immutability of record layouts (issue #885, PERFORMANCE.md § Immutability inference).
//!
//! Records are reference types: a field write is visible through every alias. But a record whose
//! fields no instruction of the program can write after construction behaves the same under value
//! and reference semantics (equality is structural, there is no identity test), so later passes may
//! treat its fields as constants. This pass finds those layouts, soundly, over the lowered IR of
//! every module of the program.
//!
//! # Model
//!
//! A LAYOUT is a physical record form: a packed record (keyed by codegen's layout key,
//! `Codegen::record_layout_key`, so the analysis and the runtime's notion of "same layout" cannot
//! drift), a sum node type (keyed by its root sum), or a map-backed object type (tracked, never
//! reported immutable). A BOX is a dynamic slot: the class of one dynamically typed temp
//! (`AnyVal`, an unspecialised type variable, a union with such a member), one boxed union type, or
//! `Dyn`, the class of every dynamic slot in the heap.
//!
//! - Two layouts are ALIASED when one object can be viewed under both without a copy. A conversion
//!   between records of different layouts copies (`lower::convert`), so this only happens on an
//!   identity conversion or where the IR passes a value between two static types with no `Coerce`.
//! - A layout is HELD by a box when a value of it can sit in the box: boxing is by pointer.
//! - Dynamic temps are connected by directed edges: a value flows (`a -> b`), `b` is read out of
//!   `a`, `v` is stored into `j`. Each class has what its value can itself be and what is reachable
//!   from it; a class something is stored into is one class with every class its value came from.
//!   Anything stored in a heap slot of dynamic type, captured, or handed to code the analysis
//!   cannot see joins `Dyn`.
//! - A write through a static record or sum type taints that layout (and its aliases). A write
//!   through a box taints every layout the box's value can itself be.
//!
//! A runtime routine is parametric in the records it handles: it never changes a record's layout.
//! One whose parameters are all `Borrow` in the audited ownership tables
//! (`ownership_verify::intrinsic_conventions`, `rc_insert::runtime_symbol_borrows_args`) can only
//! pass what it is given into its result or its other arguments; any other may also keep it. A
//! user `import foreign` symbol taints everything reachable from its signature.
//!
//! Construction is not mutation: literal construction, projection and destination-passing build a
//! record with `MakeObject` / `Coerce`, never `FieldSet`, which lowering emits only for a user
//! assignment.
//!
//! `LIN_VERIFY_IMMUT=1` checks the result at run time: see `docs/COMPILER.md`.

use crate::ir::*;
use indexmap::IndexMap;
use lin_check::types::Type;
use lin_common::Span;
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Record,
    Sum,
    MapObject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Reason {
    /// `r["f"] = v` on a value statically typed as the record / sum (`FieldSet`).
    FieldWrite,
    /// A by-name runtime write on a value statically typed as the record (`IndexSet` on a record).
    DynamicKeyWrite,
    /// A write on a value typed as a boxed union that can hold the layout.
    UnionWrite,
    /// A write on an `AnyVal` value, and the layout can be held by an `AnyVal`.
    AnyValWrite,
    /// A write on an unspecialised generic (`TypeVar`) value.
    GenericBoxedWrite,
    /// `lin_object_set` / `lin_array_set` style stdlib mutator on a record or dynamic value.
    StdlibMutator,
    /// Passed to (or returned from) an `import foreign` function.
    Ffi,
}

impl Reason {
    pub fn label(self) -> &'static str {
        match self {
            Reason::FieldWrite => "user-field-write",
            Reason::DynamicKeyWrite => "dynamic-key-write",
            Reason::UnionWrite => "union-write",
            Reason::AnyValWrite => "anyval-write",
            Reason::GenericBoxedWrite => "generic-boxed-write",
            Reason::StdlibMutator => "stdlib-mutator",
            Reason::Ffi => "ffi",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Site {
    pub module: usize,
    pub func: String,
    pub span: Option<Span>,
}

#[derive(Debug, Clone)]
pub struct Taint {
    pub reason: Reason,
    pub site: Site,
    /// How the write reached this layout: empty for a write on the layout's own static type.
    pub via: String,
}

#[derive(Debug, Clone)]
pub struct Layout {
    pub kind: Kind,
    pub key: String,
    pub display: String,
    pub ty: Type,
    /// Constructed by a `MakeObject` (or as a conversion target) somewhere in the program.
    pub made: bool,
    pub all_scalar: bool,
    pub field_count: usize,
    /// Indices of the modules that mention the layout.
    pub origins: BTreeSet<usize>,
    /// A write instruction whose static object type is exactly this layout (the per-layout census).
    pub static_write: Option<Site>,
    pub in_dyn: bool,
    /// What first put the layout in `Dyn` (a category and where).
    pub dyn_why: Option<(String, Site)>,
    pub taint: Option<Taint>,
}

pub struct ModuleInput<'a> {
    pub path: &'a str,
    pub module: &'a LinModule,
}

#[derive(Clone)]
pub struct Options {
    pub record_key: RecordKey,
    /// Symbols declared by a user `import foreign` (not `lin-runtime`).
    pub user_foreign: HashSet<String>,
    pub debug: bool,
}

pub struct Analysis {
    pub layouts: Vec<Layout>,
    pub dyn_written: Option<(Reason, Site)>,
}

impl Analysis {
    pub fn immutable_keys(&self) -> HashSet<String> {
        self.layouts.iter().filter(|l| l.taint.is_none()).map(|l| l.key.clone()).collect()
    }

    pub fn facts(&self, record_key: RecordKey) -> Facts {
        Facts { immutable: self.immutable_keys(), all: self.layouts.iter().map(|l| l.key.clone()).collect(), elements_kept: false, record_key }
    }
}

/// The whole-program result the later passes and codegen consume: the layouts no instruction of the
/// program can write a field of once the record is constructed.
#[derive(Debug, Clone)]
pub struct Facts {
    pub immutable: HashSet<String>,
    /// Every layout of the program, immutable or not.
    pub all: HashSet<String>,
    /// No list of the program that another thread may read ever loses an element (`append_borrow`).
    pub elements_kept: bool,
    record_key: RecordKey,
}

impl Facts {
    /// Whether a value of static type `ty` is a packed record or sum node whose fields never change
    /// after construction. False for anything that is not exactly one layout (a boxed union, an
    /// `AnyVal`, a map-backed object), whatever it holds.
    pub fn immutable_value(&self, ty: &Type) -> bool {
        let key = match ty {
            Type::Object { fields, .. } if Type::sealed_fields(ty).is_some() => record_node_key(&(self.record_key)(fields)),
            Type::Named(n) => match (named_record(n), named_sum(n)) {
                (Some(f), _) => record_node_key(&(self.record_key)(&f)),
                (None, Some(s)) => sum_key(&s, self.record_key),
                (None, None) => return false,
            },
            Type::Union(_) => {
                if Type::sum_type_eligible(ty) {
                    sum_key(ty, self.record_key)
                } else if let Some(s) = Type::nullable_sum(ty) {
                    sum_key(&s, self.record_key)
                } else if let Some(f) = Type::nullable_record_fields(ty) {
                    record_node_key(&(self.record_key)(&f))
                } else {
                    return false;
                }
            }
            _ => return false,
        };
        self.immutable.contains(&key)
    }
}

const ANY: Type = Type::TypeVar(u32::MAX);

/// The key function of a packed record's physical layout: codegen's (`Codegen::record_layout_key`),
/// so the analysis and the descriptors it is checked against cannot drift apart.
pub type RecordKey = fn(&IndexMap<String, Type>) -> String;

/// The node key of a packed record whose layout key is `layout`.
pub fn record_node_key(layout: &str) -> String {
    format!("R{layout}")
}

/// The node key of a sum type: its root sum's variants, each with its string-literal fields (the
/// discriminant) and its payload layout.
pub fn sum_key(ty: &Type, record_key: RecordKey) -> String {
    let canon = Type::sum_canon(ty);
    let variants = match &canon {
        Type::Union(vs) => vs.clone(),
        other => vec![other.clone()],
    };
    let parts: Vec<String> = variants
        .iter()
        .map(|v| match v {
            Type::Object { fields, .. } => {
                let lits: Vec<String> =
                    fields.iter().filter_map(|(k, t)| if let Type::StrLit(s) = t { Some(format!("{k}='{s}'")) } else { None }).collect();
                format!("{}{}", lits.join(","), record_key(fields))
            }
            other => ty_key(other, record_key),
        })
        .collect();
    format!("SUM({})", parts.join("|"))
}

fn named_record(n: &str) -> Option<IndexMap<String, Type>> {
    Type::named_record_fields(n)
}

fn named_sum(n: &str) -> Option<Type> {
    Type::unique_sum_alias_body(n)
}

/// A canonical string for a whole type: equal for two types whose values the analysis treats alike.
pub fn ty_key(ty: &Type, rk: RecordKey) -> String {
    let mut out = String::new();
    write_key(ty, rk, &mut out);
    out
}

fn write_list(ts: &[Type], separator: char, rk: RecordKey, out: &mut String) {
    for (i, t) in ts.iter().enumerate() {
        if i > 0 {
            out.push(separator);
        }
        write_key(t, rk, out);
    }
}

fn write_wrapped(open: &str, inner: &Type, close: char, rk: RecordKey, out: &mut String) {
    out.push_str(open);
    write_key(inner, rk, out);
    out.push(close);
}

/// Appends [`ty_key`] of `ty` to `out`.
fn write_key(ty: &Type, rk: RecordKey, out: &mut String) {
    use std::fmt::Write;
    match ty {
        Type::Null => out.push_str("Null"),
        Type::Never => out.push_str("Never"),
        Type::StrLit(s) => {
            out.push('\'');
            out.push_str(s);
            out.push('\'');
        }
        Type::IntLit(i) => write!(out, "#{i}").unwrap(),
        Type::Bool | Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::UInt8 | Type::UInt16 | Type::UInt32
        | Type::UInt64 | Type::Float32 | Type::Float64 | Type::Str => write!(out, "{ty}").unwrap(),
        Type::Array(e) => write_wrapped("[", e, ']', rk, out),
        Type::FixedArray(es) => {
            out.push('[');
            write_list(es, ';', rk, out);
            out.push(']');
        }
        Type::Object { fields, .. } => {
            if Type::sealed_fields(ty).is_some() {
                out.push_str(&record_node_key(&rk(fields)));
            } else {
                out.push_str("O{");
                for (i, (k, t)) in fields.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(k);
                    out.push(':');
                    write_key(t, rk, out);
                }
                out.push('}');
            }
        }
        Type::Map { key, value, .. } => {
            out.push_str("M{");
            write_key(key, rk, out);
            out.push(':');
            write_key(value, rk, out);
            out.push('}');
        }
        Type::Union(ms) => {
            if Type::sum_type_eligible(ty) {
                out.push_str(&sum_key(ty, rk));
                return;
            }
            let mut parts: Vec<String> = ms.iter().map(|t| ty_key(t, rk)).collect();
            parts.sort();
            parts.dedup();
            out.push('(');
            out.push_str(&parts.join("|"));
            out.push(')');
        }
        Type::Function { params, ret, .. } => {
            if ty.is_opaque_function() {
                out.push_str("Fn");
                return;
            }
            out.push_str("fn(");
            write_list(params, ',', rk, out);
            out.push_str(")->");
            write_key(ret, rk, out);
        }
        Type::Iterator(e) => write_wrapped("It<", e, '>', rk, out),
        Type::Shared(e) => write_wrapped("Sh<", e, '>', rk, out),
        Type::Stream(e) => write_wrapped("St<", e, '>', rk, out),
        Type::Promise(e) => write_wrapped("Pr<", e, '>', rk, out),
        Type::Opaque(n, xs) => {
            out.push_str("Op:");
            out.push_str(n);
            out.push('<');
            write_list(xs, ',', rk, out);
            out.push('>');
        }
        Type::TypeVar(n) => {
            if *n == u32::MAX {
                out.push_str("Any");
            } else {
                write!(out, "?{n}").unwrap();
            }
        }
        // A recursive record's own reference: the name stands for the record, so the key stays finite.
        Type::Named(n) => match named_record(n) {
            Some(f) => out.push_str(&record_node_key(&rk(&f))),
            None => {
                out.push('@');
                out.push_str(n);
            }
        },
    }
}

fn is_scalar(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Bool | Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::UInt8 | Type::UInt16 | Type::UInt32
            | Type::UInt64 | Type::Float32 | Type::Float64 | Type::IntLit(_)
    ) || ty.is_pure_int_lit_union()
}

const DYN: usize = 0;

struct BoxNode {
    key: String,
    /// `Dyn` or the class of a dynamically typed temp: closed under reachability.
    dynamic: bool,
    written: Option<(Reason, Site)>,
    /// The layouts a value of this class can itself be.
    contents: HashSet<usize>,
    /// The layouts reachable from a value of this class (dynamic temp classes only).
    reach: HashSet<usize>,
    /// Something was stored into a value of this class.
    stored: bool,
}

struct State<'a> {
    opts: &'a Options,
    layouts: Vec<Layout>,
    by_key: HashMap<String, usize>,
    uf: Vec<usize>,
    boxes: Vec<BoxNode>,
    box_by_key: HashMap<String, usize>,
    buf: Vec<usize>,
    flowed: HashSet<(String, String, bool)>,
    escaped: HashSet<String>,
    direct: Vec<(usize, Reason, Site, String)>,
    cur_module: usize,
    ctx: (String, Site),
    tboxes: HashMap<(usize, usize, u32), usize>,
    /// `(from, to, kind)` between dynamic temp classes: 0 the value flows, 1 `to` is read out of `from`,
    /// 2 `from` is stored into `to`.
    edges: HashSet<(usize, usize, u8)>,
}

impl<'a> State<'a> {
    fn find(&mut self, mut x: usize) -> usize {
        while self.uf[x] != x {
            self.uf[x] = self.uf[self.uf[x]];
            x = self.uf[x];
        }
        x
    }

    fn union(&mut self, a: usize, b: usize, why: &str) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            if self.opts.debug {
                eprintln!("[immut] alias {} ~ {} ({why})", self.layouts[a].display, self.layouts[b].display);
            }
            self.uf[ra] = rb;
        }
    }

    fn dyn_insert(&mut self, l: usize) {
        if self.boxes[DYN].contents.insert(l) && self.layouts[l].dyn_why.is_none() {
            if self.opts.debug {
                eprintln!("[immut] dyn += {} ({} in {})", self.layouts[l].display, self.ctx.0, self.ctx.1.func);
            }
            self.layouts[l].dyn_why = Some(self.ctx.clone());
        }
    }

    fn bfind(&mut self, mut x: usize) -> usize {
        while self.buf[x] != x {
            self.buf[x] = self.buf[self.buf[x]];
            x = self.buf[x];
        }
        x
    }

    fn bunion(&mut self, a: usize, b: usize) {
        let (ra, rb) = (self.bfind(a), self.bfind(b));
        if ra == rb {
            return;
        }
        // DYN stays the root of its class.
        let (child, root) = if ra == DYN { (rb, ra) } else { (ra, rb) };
        if self.opts.debug && root == DYN {
            eprintln!("[immut] class -> Dyn ({} in {}; {} layouts)", self.ctx.0, self.ctx.1.func, self.boxes[child].contents.len());
        }
        self.buf[child] = root;
        let reach: Vec<usize> = self.boxes[child].reach.drain().collect();
        if root == DYN {
            for l in reach {
                self.dyn_insert(l);
            }
        } else {
            self.boxes[root].reach.extend(reach);
            self.boxes[root].stored |= self.boxes[child].stored;
        }
        let moved: Vec<usize> = self.boxes[child].contents.drain().collect();
        if root == DYN {
            for l in moved {
                self.dyn_insert(l);
            }
        } else {
            self.boxes[root].contents.extend(moved);
        }
        if self.boxes[root].written.is_none() {
            self.boxes[root].written = self.boxes[child].written.take();
        }
        if self.boxes[child].dynamic && !self.boxes[root].dynamic {
            self.boxes[root].dynamic = true;
            self.boxes[root].key = "a dynamic value".into();
        }
    }

    fn layout(&mut self, kind: Kind, key: String, ty: &Type) -> usize {
        let id = match self.by_key.get(&key) {
            Some(i) => *i,
            None => {
                let (all_scalar, field_count) = match ty {
                    Type::Object { fields, .. } => (fields.values().all(is_scalar), fields.len()),
                    _ => (false, 0),
                };
                let id = self.layouts.len();
                self.layouts.push(Layout {
                    kind,
                    key: key.clone(),
                    display: format!("{ty}"),
                    ty: ty.clone(),
                    made: false,
                    all_scalar,
                    field_count,
                    origins: BTreeSet::new(),
                    static_write: None,
                    in_dyn: false,
                    dyn_why: None,
                    taint: None,
                });
                self.uf.push(id);
                self.by_key.insert(key, id);
                id
            }
        };
        self.layouts[id].origins.insert(self.cur_module);
        id
    }

    fn rec_node(&mut self, fields: &IndexMap<String, Type>, ty: &Type) -> usize {
        self.layout(Kind::Record, record_node_key(&(self.opts.record_key)(fields)), ty)
    }

    fn sum_node(&mut self, ty: &Type) -> usize {
        let canon = Type::sum_canon(ty);
        self.layout(Kind::Sum, sum_key(ty, self.opts.record_key), &canon)
    }

    /// The layouts a value of static type `ty` can directly be, and whether it can be a dynamic box.
    fn tops(&mut self, ty: &Type) -> (Vec<usize>, bool) {
        match ty {
            Type::Object { fields, .. } => {
                if fields.is_empty() {
                    (vec![], false)
                } else if Type::sealed_fields(ty).is_some() {
                    (vec![self.rec_node(fields, ty)], false)
                } else {
                    (vec![self.layout(Kind::MapObject, ty_key(ty, self.opts.record_key), ty)], false)
                }
            }
            Type::Named(n) => {
                if let Some(f) = named_record(n) {
                    let t = Type::sealed_object(f.clone()).with_type_name(Type::decl_display_name(n));
                    (vec![self.rec_node(&f, &t)], false)
                } else if let Some(s) = named_sum(n) {
                    (vec![self.sum_node(&s)], false)
                } else {
                    (vec![], true)
                }
            }
            Type::Union(ms) => {
                if Type::sum_type_eligible(ty) {
                    return (vec![self.sum_node(ty)], false);
                }
                if let Some(s) = Type::nullable_sum(ty) {
                    return (vec![self.sum_node(&s)], false);
                }
                let mut out = Vec::new();
                let mut dynamic = false;
                for m in ms {
                    let (ls, d) = self.tops(m);
                    dynamic |= d;
                    for l in ls {
                        if !out.contains(&l) {
                            out.push(l);
                        }
                    }
                }
                (out, dynamic)
            }
            Type::TypeVar(_) => (vec![], true),
            _ => (vec![], false),
        }
    }

    /// The box a value of static type `ty` is, when it is a `TaggedVal` box.
    fn box_of(&mut self, ty: &Type) -> Option<usize> {
        match ty {
            Type::TypeVar(_) => Some(DYN),
            Type::Named(n) => {
                if named_record(n).is_some() || named_sum(n).is_some() { None } else { Some(DYN) }
            }
            Type::Union(ms) => {
                use lin_check::classify::{classify, TypeClass};
                match classify(ty) {
                    TypeClass::NullableRecord | TypeClass::NullableSum | TypeClass::Sum => return None,
                    TypeClass::NamedNullable => {
                        return if Type::nullable_record_fields(ty).is_some() { None } else { Some(DYN) };
                    }
                    _ => {}
                }
                let (members, dynamic) = self.tops(ty);
                if dynamic {
                    for m in members {
                        self.dyn_insert(m);
                    }
                    return Some(DYN);
                }
                let key = ty_key(ty, self.opts.record_key);
                let id = match self.box_by_key.get(&key) {
                    Some(i) => *i,
                    None => {
                        let id = self.boxes.len();
                        self.boxes.push(BoxNode { key: key.clone(), dynamic: false, written: None, contents: HashSet::new(), reach: HashSet::new(), stored: false });
                        self.buf.push(id);
                        self.box_by_key.insert(key, id);
                        id
                    }
                };
                let root = self.bfind(id);
                for m in members {
                    self.boxes[root].contents.insert(m);
                }
                let _ = ms;
                Some(root)
            }
            _ => None,
        }
    }

    fn resolve_named(ty: &Type) -> Option<Type> {
        match ty {
            Type::Named(n) => named_record(n).map(Type::sealed_object).or_else(|| named_sum(n)),
            _ => None,
        }
    }

    /// Everything reachable from a value of type `ty` can be held by `Dyn`.
    fn escape(&mut self, ty: &Type) {
        if !self.escaped.insert(ty_key(ty, self.opts.record_key)) {
            return;
        }
        let (ls, _) = self.tops(ty);
        for l in ls {
            self.dyn_insert(l);
        }
        if let Some(b) = self.box_of(ty) {
            self.bunion(b, DYN);
        }
        match ty {
            Type::Object { fields, .. } => {
                for f in fields.values() {
                    self.escape(f);
                }
            }
            Type::Array(e) | Type::Iterator(e) | Type::Shared(e) | Type::Stream(e) | Type::Promise(e) => self.escape(e),
            Type::FixedArray(es) | Type::Union(es) | Type::Opaque(_, es) => {
                for e in es {
                    self.escape(e);
                }
            }
            Type::Map { key, value, .. } => {
                self.escape(key);
                self.escape(value);
            }
            Type::Function { params, ret, .. } => {
                for p in params {
                    self.escape(p);
                }
                self.escape(ret);
            }
            Type::Named(_) => {
                if let Some(t) = Self::resolve_named(ty) {
                    self.escape(&t);
                }
            }
            _ => {}
        }
    }

    /// Every layout and box reachable from `ty`.
    fn deep(&mut self, ty: &Type, layouts: &mut Vec<usize>, boxes: &mut Vec<usize>, seen: &mut HashSet<String>) {
        if !seen.insert(ty_key(ty, self.opts.record_key)) {
            return;
        }
        let (ls, _) = self.tops(ty);
        layouts.extend(ls);
        if let Some(b) = self.box_of(ty) {
            boxes.push(b);
        }
        match ty {
            Type::Object { fields, .. } => {
                for f in fields.values() {
                    self.deep(f, layouts, boxes, seen);
                }
            }
            Type::Array(e) | Type::Iterator(e) | Type::Shared(e) | Type::Stream(e) | Type::Promise(e) => {
                self.deep(e, layouts, boxes, seen)
            }
            Type::FixedArray(es) | Type::Union(es) | Type::Opaque(_, es) => {
                for e in es {
                    self.deep(e, layouts, boxes, seen);
                }
            }
            Type::Map { key, value, .. } => {
                self.deep(key, layouts, boxes, seen);
                self.deep(value, layouts, boxes, seen);
            }
            Type::Function { params, ret, .. } => {
                for p in params {
                    self.deep(p, layouts, boxes, seen);
                }
                self.deep(ret, layouts, boxes, seen);
            }
            Type::Named(_) => {
                if let Some(t) = Self::resolve_named(ty) {
                    self.deep(&t, layouts, boxes, seen);
                }
            }
            _ => {}
        }
    }

    fn fields_of(ty: &Type) -> Option<IndexMap<String, Type>> {
        match ty {
            Type::Object { fields, .. } => Some(fields.clone().into()),
            Type::Named(n) => named_record(n),
            Type::Union(_) => Type::nullable_record_fields(ty),
            _ => None,
        }
    }

    /// A value of static type `s` is used where `t` is expected. `coerce`: at a `Coerce` instruction
    /// (the conversion table says whether a record crossing copies); otherwise the value is the same
    /// object under both types.
    fn flow(&mut self, s: &Type, t: &Type, coerce: bool) {
        let (ks, kt) = (ty_key(s, self.opts.record_key), ty_key(t, self.opts.record_key));
        if ks == kt {
            // Still register the nodes (so a type only ever seen in an identity position is counted).
            self.tops(s);
            return;
        }
        if !self.flowed.insert((ks, kt, coerce)) {
            return;
        }
        match (s, t) {
            (Type::Array(a), Type::Array(b))
            | (Type::Iterator(a), Type::Iterator(b))
            | (Type::Shared(a), Type::Shared(b))
            | (Type::Stream(a), Type::Stream(b))
            | (Type::Promise(a), Type::Promise(b))
            | (Type::Array(a), Type::Iterator(b))
            | (Type::Iterator(a), Type::Array(b)) => return self.flow(a, b, coerce),
            (Type::FixedArray(xs), Type::FixedArray(ys)) => {
                for (x, y) in xs.iter().zip(ys.iter()) {
                    self.flow(x, y, coerce);
                }
                return;
            }
            (Type::FixedArray(xs), Type::Array(b)) => {
                for x in xs {
                    self.flow(x, b, coerce);
                }
                return;
            }
            (Type::Array(a), Type::FixedArray(ys)) => {
                for y in ys {
                    self.flow(a, y, coerce);
                }
                return;
            }
            (Type::Map { key: k1, value: v1, .. }, Type::Map { key: k2, value: v2, .. }) => {
                self.flow(k1, k2, coerce);
                self.flow(v1, v2, coerce);
                return;
            }
            (Type::Function { params: p1, ret: r1, .. }, Type::Function { params: p2, ret: r2, .. }) => {
                if s.is_opaque_function() || t.is_opaque_function() {
                    self.escape(s);
                    self.escape(t);
                    return;
                }
                // Arguments given to a `t` reach the function typed `s`.
                for (a, b) in p1.iter().zip(p2.iter()) {
                    self.flow(a, b, false);
                    self.flow(b, a, false);
                }
                for extra in p1.iter().skip(p2.len()).chain(p2.iter().skip(p1.len())) {
                    self.escape(extra);
                }
                self.flow(r1, r2, false);
                return;
            }
            (Type::Opaque(n1, xs), Type::Opaque(n2, ys)) if n1 == n2 => {
                for (x, y) in xs.iter().zip(ys.iter()) {
                    self.flow(x, y, coerce);
                }
                return;
            }
            _ => {}
        }
        let (bs, bt) = (self.box_of(s), self.box_of(t));
        match (bs, bt) {
            (Some(a), Some(b)) => {
                self.bunion(a, b);
                // members that are not boxes themselves (arrays, maps, functions) pair up structurally
                self.flow_members(s, t, coerce);
            }
            (None, Some(b)) => {
                let root = self.bfind(b);
                let (ls, _) = self.tops(s);
                for l in ls {
                    if root == DYN { self.dyn_insert(l) } else { self.boxes[root].contents.insert(l); }
                }
                if root == DYN {
                    self.escape(s);
                } else {
                    self.flow_into_members(s, t, coerce, true);
                }
            }
            (Some(b), None) => {
                let root = self.bfind(b);
                if root == DYN {
                    // A dynamic value read as a concrete type: a record is projected (a copy) unless it
                    // already has the target's layout, so nothing new is shared.
                    self.tops(t);
                } else {
                    self.flow_into_members(t, s, coerce, false);
                }
            }
            (None, None) => {
                let (ls, _) = self.tops(s);
                let (lt, _) = self.tops(t);
                if ls.is_empty() || lt.is_empty() {
                    return;
                }
                let copies = coerce && crate::lower::convert(s, t).is_some();
                if !copies {
                    for a in &ls {
                        for b in &lt {
                            self.union(*a, *b, if coerce { "identity conversion" } else { "same value under two types" });
                        }
                    }
                }
                if let (Some(fs), Some(ft)) = (Self::fields_of(s), Self::fields_of(t)) {
                    for (k, a) in &fs {
                        if let Some(b) = ft.get(k) {
                            self.flow(a, b, coerce);
                        }
                    }
                }
            }
        }
    }

    /// `v` (not a box) flows into / out of the union `u`: pair it with the members of the same shape.
    fn flow_into_members(&mut self, v: &Type, u: &Type, coerce: bool, into: bool) {
        let Type::Union(ms) = u else { return };
        for m in ms {
            let same_shape = matches!(
                (v, m),
                (Type::Array(_) | Type::FixedArray(_), Type::Array(_) | Type::FixedArray(_))
                    | (Type::Map { .. }, Type::Map { .. })
                    | (Type::Function { .. }, Type::Function { .. })
                    | (Type::Iterator(_), Type::Iterator(_))
                    | (Type::Shared(_), Type::Shared(_))
                    | (Type::Stream(_), Type::Stream(_))
                    | (Type::Promise(_), Type::Promise(_))
                    | (Type::Opaque(..), Type::Opaque(..))
            );
            if same_shape {
                if into { self.flow(v, m, coerce) } else { self.flow(m, v, coerce) }
            }
        }
    }

    fn flow_members(&mut self, s: &Type, t: &Type, coerce: bool) {
        let (Type::Union(a), Type::Union(_)) = (s, t) else { return };
        for m in a {
            if !matches!(m, Type::Object { .. } | Type::Null | Type::Named(_) | Type::TypeVar(_)) && !is_scalar(m) {
                self.flow_into_members(m, t, coerce, true);
            }
        }
    }

    fn write(&mut self, ty: &Type, reason: Reason, site: &Site) {
        let (ls, _) = self.tops(ty);
        if let Some(b) = self.box_of(ty) {
            let root = self.bfind(b);
            if self.boxes[root].written.is_none() {
                let r = match (reason, ty) {
                    (Reason::StdlibMutator | Reason::Ffi, _) => reason,
                    (_, Type::TypeVar(n)) if *n == u32::MAX => Reason::AnyValWrite,
                    (_, Type::TypeVar(_)) => Reason::GenericBoxedWrite,
                    _ => Reason::UnionWrite,
                };
                self.boxes[root].written = Some((r, site.clone()));
            }
            return;
        }
        for l in ls {
            if self.layouts[l].static_write.is_none() {
                self.layouts[l].static_write = Some(site.clone());
            }
            self.direct.push((l, reason, site.clone(), String::new()));
        }
    }

    /// An opaque runtime routine is parametric in the records it handles: it never changes a record's
    /// layout, but it can move any record it is given into any box it is given or returns.
    fn parametric(&mut self, tys: &[&Type]) {
        let (mut ls, mut bs, mut seen) = (Vec::new(), Vec::new(), HashSet::new());
        for t in tys {
            self.deep(t, &mut ls, &mut bs, &mut seen);
        }
        let Some(first) = bs.first().copied() else { return };
        for b in &bs {
            self.bunion(first, *b);
        }
        let root = self.bfind(first);
        if root == DYN {
            for t in tys {
                self.escape(t);
            }
        } else {
            for l in ls {
                self.boxes[root].contents.insert(l);
            }
        }
    }

    fn ffi(&mut self, tys: &[&Type], site: &Site) {
        let (mut ls, mut bs, mut seen) = (Vec::new(), Vec::new(), HashSet::new());
        for t in tys {
            self.deep(t, &mut ls, &mut bs, &mut seen);
        }
        for l in ls {
            self.direct.push((l, Reason::Ffi, site.clone(), String::new()));
        }
        for b in bs {
            let root = self.bfind(b);
            if self.boxes[root].written.is_none() {
                self.boxes[root].written = Some((Reason::Ffi, site.clone()));
            }
        }
    }
}

fn elem_tys(ty: &Type) -> (Vec<Type>, bool) {
    match ty {
        Type::Array(e) | Type::Iterator(e) => (vec![(**e).clone()], false),
        Type::FixedArray(es) => (es.clone(), false),
        Type::Map { value, .. } => (vec![(**value).clone()], false),
        Type::Object { fields, .. } => (fields.values().cloned().collect(), false),
        Type::Named(n) => match named_record(n) {
            Some(f) => (f.values().cloned().collect(), false),
            None => (vec![], true),
        },
        Type::Union(ms) => {
            let mut out = Vec::new();
            let mut d = false;
            for m in ms {
                let (e, dd) = elem_tys(m);
                out.extend(e);
                d |= dd;
            }
            (out, d)
        }
        Type::TypeVar(_) => (vec![], true),
        _ => (vec![], false),
    }
}

fn field_tys(ty: &Type, field: &str) -> (Vec<Type>, bool) {
    match ty {
        Type::Object { fields, .. } => (fields.get(field).cloned().into_iter().collect(), false),
        Type::Named(n) => match named_record(n) {
            Some(f) => (f.get(field).cloned().into_iter().collect(), false),
            None => match named_sum(n) {
                Some(s) => field_tys(&s, field),
                None => (vec![], true),
            },
        },
        Type::Union(ms) => {
            let mut out = Vec::new();
            let mut d = false;
            for m in ms {
                let (e, dd) = field_tys(m, field);
                out.extend(e);
                d |= dd;
            }
            (out, d)
        }
        Type::Map { value, .. } => (vec![(**value).clone()], false),
        Type::TypeVar(_) => (vec![], true),
        _ => (vec![], false),
    }
}

/// A temp of one function (or its return value, `t == u32::MAX`) with its static type.
#[derive(Clone)]
struct TRef {
    m: usize,
    f: usize,
    t: u32,
    ty: Type,
}

/// Records hold exactly their own fields, so two record types can describe one object only when they name
/// the same fields and no field is of a different machine type in each.
fn may_be_one_object(a: &IndexMap<String, Type>, b: &IndexMap<String, Type>) -> bool {
    a.len() == b.len()
        && a.iter().all(|(k, x)| {
            b.get(k).is_some_and(|y| match (machine_type(x), machine_type(y)) {
                (Some(x), Some(y)) => x == y,
                _ => true,
            })
        })
}

/// The kind of value a field of type `ty` holds, where the type alone settles it. An integer literal does
/// not: it is stored as whichever integer type the slot declares.
fn machine_type(ty: &Type) -> Option<std::mem::Discriminant<Type>> {
    let ty = match ty {
        Type::StrLit(_) => &Type::Str,
        Type::Bool | Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::UInt8 | Type::UInt16 | Type::UInt32
        | Type::UInt64 | Type::Float32 | Type::Float64 | Type::Str | Type::Array(_) | Type::Object { .. } => ty,
        Type::FixedArray(_) => return machine_type(&Type::Array(Box::new(Type::Null))),
        _ => return None,
    };
    Some(std::mem::discriminant(ty))
}

fn is_dyn_ty(ty: &Type) -> bool {
    match ty {
        Type::TypeVar(_) => true,
        Type::Named(n) => named_record(n).is_none() && named_sum(n).is_none(),
        Type::Union(ms) => {
            use lin_check::classify::{classify, TypeClass};
            match classify(ty) {
                TypeClass::NullableRecord | TypeClass::NullableSum | TypeClass::Sum => false,
                TypeClass::NamedNullable => Type::nullable_record_fields(ty).is_none(),
                _ => ms.iter().any(is_dyn_ty),
            }
        }
        _ => false,
    }
}

impl<'a> State<'a> {
    fn box_add(&mut self, b: usize, l: usize) {
        let root = self.bfind(b);
        if root == DYN { self.dyn_insert(l) } else { self.boxes[root].contents.insert(l); }
    }

    /// The value-flow class of a dynamically typed temp.
    fn tbox(&mut self, r: &TRef) -> Option<usize> {
        if !is_dyn_ty(&r.ty) {
            return None;
        }
        let id = match self.tboxes.get(&(r.m, r.f, r.t)) {
            Some(i) => *i,
            None => {
                let id = self.boxes.len();
                self.boxes.push(BoxNode { key: "a dynamic value".into(), dynamic: true, written: None, contents: HashSet::new(), reach: HashSet::new(), stored: false });
                self.buf.push(id);
                self.tboxes.insert((r.m, r.f, r.t), id);
                let (members, _) = self.tops(&r.ty);
                for l in members {
                    self.box_add(id, l);
                }
                id
            }
        };
        Some(self.bfind(id))
    }

    /// A value of the concrete type `ty` is boxed into the class `b`: everything reachable from it is
    /// reachable from the class.
    fn absorb(&mut self, b: usize, ty: &Type) {
        let (mut ls, mut bs, mut seen) = (Vec::new(), Vec::new(), HashSet::new());
        self.deep(ty, &mut ls, &mut bs, &mut seen);
        let (tops, _) = self.tops(ty);
        for l in tops {
            self.box_add(b, l);
        }
        for l in ls {
            self.reach_add(b, l);
        }
        for nb in bs {
            self.merge_nested(b, nb);
        }
    }

    /// A box found inside a type a dynamic class holds is the same box, when it can hold a record at all
    /// (`String | Null` cannot, and merging on it would join unrelated classes).
    fn merge_nested(&mut self, b: usize, nested: usize) {
        let r = self.bfind(nested);
        if r == DYN || self.boxes[r].dynamic || !self.boxes[r].contents.is_empty() {
            self.bunion(b, nested);
        }
    }

    fn reach_add(&mut self, b: usize, l: usize) {
        let root = self.bfind(b);
        if root == DYN { self.dyn_insert(l) } else { self.boxes[root].reach.insert(l); }
    }

    /// `v` is stored into a value of the dynamic class `j`.
    fn store_into(&mut self, v: &TRef, j: usize) {
        let root = self.bfind(j);
        self.boxes[root].stored = true;
        match self.tbox(v) {
            Some(a) => {
                self.edges.insert((a, j, 2));
            }
            None => {
                let (mut ls, mut bs, mut seen) = (Vec::new(), Vec::new(), HashSet::new());
                self.deep(&v.ty, &mut ls, &mut bs, &mut seen);
                for l in ls {
                    self.reach_add(j, l);
                }
                for nb in bs {
                    self.merge_nested(j, nb);
                }
            }
        }
    }

    /// `d` is read out of the dynamic value `c` (an element, a field).
    fn child(&mut self, c: &TRef, d: &TRef) {
        match (self.tbox(c), self.tbox(d)) {
            (Some(a), Some(b)) => {
                self.edges.insert((a, b, 1));
            }
            (Some(a), None) => self.dyn_to_concrete(a, &d.ty),
            _ => self.mv(c, d, false),
        }
    }

    /// A value of the class `a` is read as the concrete type `ty`: a record is copied or is already of
    /// that layout, but any box inside `ty` is the same box.
    fn dyn_to_concrete(&mut self, a: usize, ty: &Type) {
        let (mut ls, mut bs, mut seen) = (Vec::new(), Vec::new(), HashSet::new());
        self.deep(ty, &mut ls, &mut bs, &mut seen);
        for nb in bs {
            self.merge_nested(a, nb);
        }
    }

    fn to_global(&mut self, r: &TRef) {
        if let Some(a) = self.tbox(r) {
            self.bunion(a, DYN);
        }
    }

    /// The value of `src` becomes the value of `dst`.
    fn mv(&mut self, src: &TRef, dst: &TRef, coerce: bool) {
        match (self.tbox(src), self.tbox(dst)) {
            (Some(a), Some(b)) => {
                self.edges.insert((a, b, 0));
            }
            (None, Some(b)) => self.absorb(b, &src.ty),
            (Some(a), None) => self.dyn_to_concrete(a, &dst.ty),
            (None, None) => self.flow(&src.ty, &dst.ty, coerce),
        }
    }

    /// The value of `x` is stored into (or passed as) a slot of static type `ty` that is not a temp.
    fn use_at(&mut self, x: &TRef, ty: &Type) {
        match self.tbox(x) {
            Some(a) => {
                if is_dyn_ty(ty) { self.bunion(a, DYN) } else { self.dyn_to_concrete(a, ty) }
            }
            None => self.flow(&x.ty, ty, false),
        }
    }

    /// `x` is read out of a slot of static type `ty` that is not a temp.
    fn def_from(&mut self, ty: &Type, x: &TRef) {
        match self.tbox(x) {
            Some(b) => {
                if is_dyn_ty(ty) { self.bunion(b, DYN) } else { self.absorb(b, ty) }
            }
            None => self.flow(ty, &x.ty, false),
        }
    }

    /// A call that only borrows its arguments (the audited ownership tables): what it is handed can
    /// end up in its result or inside another argument, and nowhere else. Returns false, having done
    /// nothing, when an argument is something the callee could run.
    fn borrow_call(&mut self, args: &[TRef], dst: &TRef) -> bool {
        if args.iter().any(|a| crate::rc_insert::intrinsic_arg_runs_code(&a.ty)) {
            return false;
        }
        for (i, a) in args.iter().enumerate() {
            match (self.tbox(a), self.tbox(dst)) {
                (Some(x), Some(d)) => {
                    self.edges.insert((x, d, 0));
                    self.edges.insert((x, d, 1));
                }
                (Some(x), None) => self.dyn_to_concrete(x, &dst.ty),
                (None, Some(d)) => self.absorb(d, &a.ty),
                (None, None) => {}
            }
            for (k, b) in args.iter().enumerate() {
                if i != k {
                    if let Some(j) = self.tbox(b) {
                        self.store_into(a, j);
                    }
                }
            }
        }
        // the concretely typed operands: their boxes can exchange values
        let concrete: Vec<&Type> = args.iter().chain(std::iter::once(dst)).filter(|r| !is_dyn_ty(&r.ty)).map(|r| &r.ty).collect();
        let dynamic_arg = args.iter().chain(std::iter::once(dst)).any(|r| is_dyn_ty(&r.ty));
        let (mut ls, mut bs, mut seen) = (Vec::new(), Vec::new(), HashSet::new());
        for t in &concrete {
            self.deep(t, &mut ls, &mut bs, &mut seen);
        }
        if bs.iter().any(|b| self.bfind(*b) == DYN) && dynamic_arg {
            // a dynamic operand next to a container of dynamic slots: it may be stored there
            for r in args.iter().chain(std::iter::once(dst)) {
                self.to_global(r);
            }
        }
        self.parametric(&concrete);
        true
    }

    /// A write through `obj` (static type `obj_ty` at the instruction).
    fn write_at(&mut self, obj: &TRef, obj_ty: &Type, reason: Reason, site: &Site) {
        match self.tbox(obj) {
            Some(b) => {
                self.boxes[b].stored = true;
                if self.boxes[b].written.is_none() {
                    let r = match (reason, &obj.ty) {
                        (Reason::StdlibMutator | Reason::Ffi, _) => reason,
                        (_, Type::TypeVar(n)) if *n == u32::MAX => Reason::AnyValWrite,
                        (_, Type::TypeVar(_)) => Reason::GenericBoxedWrite,
                        _ => Reason::UnionWrite,
                    };
                    self.boxes[b].written = Some((r, site.clone()));
                }
            }
            None => self.write(obj_ty, reason, site),
        }
    }
}

pub fn analyze(mods: &[ModuleInput], opts: &Options) -> Analysis {
    let mut st = State {
        opts,
        layouts: Vec::new(),
        by_key: HashMap::new(),
        uf: Vec::new(),
        boxes: vec![BoxNode { key: "Dyn".into(), dynamic: true, written: None, contents: HashSet::new(), reach: HashSet::new(), stored: false }],
        box_by_key: HashMap::new(),
        buf: vec![0],
        flowed: HashSet::new(),
        escaped: HashSet::new(),
        direct: Vec::new(),
        cur_module: 0,
        ctx: (String::new(), Site { module: 0, func: String::new(), span: None }),
        tboxes: HashMap::new(),
        edges: HashSet::new(),
    };
    // name -> (module, function index); a name two functions share resolves to every one of them
    let mut by_name: HashMap<&str, Vec<(usize, usize)>> = HashMap::new();
    for (mi, m) in mods.iter().enumerate() {
        for (fi, f) in m.module.functions.iter().enumerate() {
            if let Some(n) = &f.name {
                by_name.entry(n.as_str()).or_default().push((mi, fi));
            }
        }
    }
    let mut globals: HashMap<(usize, usize), Type> = HashMap::new();
    let ret_of = |m: usize, f: usize| TRef { m, f, t: u32::MAX, ty: mods[m].module.functions[f].ret_ty.clone() };
    let params_of = |m: usize, f: usize| -> Vec<TRef> {
        mods[m].module.functions[f].user_params().iter().map(|(t, ty)| TRef { m, f, t: t.0, ty: ty.clone() }).collect()
    };

    for (mi, m) in mods.iter().enumerate() {
        st.cur_module = mi;
        let by_id: HashMap<FuncId, usize> = m.module.functions.iter().enumerate().map(|(i, f)| (f.id, i)).collect();
        for (fi, f) in m.module.functions.iter().enumerate() {
            let fname = f.name.clone().unwrap_or_else(|| format!("<fn{}>", f.id.0));
            let tt = |t: &Temp| f.temp_types.get(t).cloned().unwrap_or(ANY);
            let tr = |t: &Temp| TRef { m: mi, f: fi, t: t.0, ty: f.temp_types.get(t).cloned().unwrap_or(ANY) };
            let mut cells: HashSet<Temp> = HashSet::new();
            for i in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
                match i {
                    Instruction::MakeCell { dst, .. } => {
                        cells.insert(*dst);
                    }
                    Instruction::CellGet { cell, .. } | Instruction::CellSet { cell, .. } | Instruction::FreeCell { cell, .. } => {
                        cells.insert(*cell);
                    }
                    _ => {}
                }
            }
            for (pt, pty) in &f.params {
                if !cells.contains(pt) && st.tbox(&tr(pt)).is_none() {
                    st.flow(&tt(pt), pty, false);
                }
            }
            for b in &f.blocks {
                for (ii, instr) in b.instructions.iter().enumerate() {
                    let site = Site { module: mi, func: fname.clone(), span: b.instr_spans.get(ii).copied().flatten().or(b.span) };
                    let what = match instr {
                        Instruction::Coerce { to_ty, .. } => match to_ty {
                            Type::TypeVar(n) if *n == u32::MAX => "coerce-to-AnyVal".to_string(),
                            Type::TypeVar(_) => "coerce-to-generic".to_string(),
                            Type::Union(_) => "coerce-to-union-with-AnyVal".to_string(),
                            Type::Array(_) | Type::Map { .. } => "container-coerced-to-dynamic-elements".to_string(),
                            _ => "coerce-other".to_string(),
                        },
                        Instruction::Call { callee: CallTarget::Named(n), .. } if !by_name.contains_key(n.as_str()) => format!("runtime-call:{n}"),
                        Instruction::Call { callee: CallTarget::Indirect(_), .. } => "indirect-call".to_string(),
                        Instruction::Call { .. } => "call-arg-or-return-type-mismatch".to_string(),
                        Instruction::CallIntrinsic { intrinsic, .. } => {
                            let d = format!("{intrinsic:?}");
                            format!("intrinsic:{}", d.split([' ', '{', '(']).next().unwrap_or(""))
                        }
                        Instruction::MakeClosure { .. } | Instruction::MakeNamedClosure { .. } => "closure-signature".to_string(),
                        Instruction::MakeObject { .. } | Instruction::MakeArray { .. } => "stored-in-dynamic-field-or-element".to_string(),
                        Instruction::Index { .. } | Instruction::FieldGet { .. } => "read-from-dynamic".to_string(),
                        Instruction::IndexSet { .. } | Instruction::FieldSet { .. } => "stored-in-dynamic-field-or-element".to_string(),
                        other => {
                            let d = format!("{other:?}");
                            format!("instr:{}", d.split([' ', '{', '(']).next().unwrap_or(""))
                        }
                    };
                    st.ctx = (what, site.clone());
                    match instr {
                        Instruction::Copy { dst, src } => st.mv(&tr(src), &tr(dst), false),
                        Instruction::Phi { dst, ty, incomings } => {
                            let d = TRef { ty: ty.clone(), ..tr(dst) };
                            for (t, _) in incomings {
                                st.mv(&tr(t), &d, false);
                            }
                            st.flow(ty, &tt(dst), false);
                        }
                        Instruction::Coerce { dst, src, from_ty, to_ty } => {
                            let (s, d) = (TRef { ty: from_ty.clone(), ..tr(src) }, TRef { ty: to_ty.clone(), ..tr(dst) });
                            st.flow(&tt(src), from_ty, false);
                            st.mv(&s, &d, true);
                            st.flow(to_ty, &tt(dst), false);
                            // a conversion target is a constructed layout
                            let (ls, _) = st.tops(to_ty);
                            if crate::lower::convert(from_ty, to_ty).is_some() {
                                for l in ls {
                                    st.layouts[l].made = true;
                                }
                            }
                        }
                        Instruction::Call { dst, callee, args, ret_ty } => {
                            let d = TRef { ty: ret_ty.clone(), ..tr(dst) };
                            st.flow(ret_ty, &tt(dst), false);
                            let mut targets: Vec<(usize, usize)> = Vec::new();
                            let mut unresolved: Option<&str> = None;
                            let mut opaque = false;
                            match callee {
                                CallTarget::Direct(id) => match by_id.get(id) {
                                    Some(fi) => targets.push((mi, *fi)),
                                    None => opaque = true,
                                },
                                CallTarget::Named(n) => match by_name.get(n.as_str()) {
                                    Some(v) => targets.extend(v.iter().copied()),
                                    None => unresolved = Some(n.as_str()),
                                },
                                CallTarget::Indirect(t) => match tt(t) {
                                    Type::Function { params, ret, .. } if !tt(t).is_opaque_function() => {
                                        for (a, p) in args.iter().zip(params.iter()) {
                                            st.use_at(&tr(a), p);
                                        }
                                        for a in args.iter().skip(params.len()) {
                                            st.to_global(&tr(a));
                                            st.escape(&tt(a));
                                        }
                                        st.def_from(&ret, &d);
                                    }
                                    _ => opaque = true,
                                },
                            }
                            for (tm, tf) in targets {
                                // A direct call of a closure passes its env as the first argument.
                                let all = &mods[tm].module.functions[tf].params;
                                let ps: Vec<TRef> = if args.len() == all.len() {
                                    all.iter().map(|(t, ty)| TRef { m: tm, f: tf, t: t.0, ty: ty.clone() }).collect()
                                } else {
                                    params_of(tm, tf)
                                };
                                for (a, p) in args.iter().zip(ps.iter()) {
                                    st.mv(&tr(a), p, false);
                                }
                                st.mv(&ret_of(tm, tf), &d, false);
                                // under-applied: the rest of the arguments arrive through an indirect call
                                if args.len() < ps.len() && matches!(ret_ty, Type::Function { .. }) {
                                    for p in &ps {
                                        st.to_global(p);
                                    }
                                    st.to_global(&ret_of(tm, tf));
                                }
                            }
                            let arg_refs: Vec<TRef> = args.iter().map(&tr).collect();
                            // Each does what the code beside it does: the loop of pushes, and the converted `concat`.
                            if matches!(unresolved, Some("lin_list_append_range" | "lin_record_list_concat")) {
                                unresolved = None;
                            }
                            if let Some(n) = unresolved {
                                if !opts.user_foreign.contains(n) && crate::rc_insert::runtime_symbol_borrows_args(n) && st.borrow_call(&arg_refs, &d) {
                                    unresolved = None;
                                }
                            }
                            if opaque || unresolved.is_some() {
                                for a in &arg_refs {
                                    st.to_global(a);
                                }
                                st.to_global(&d);
                            }
                            if opaque {
                                for a in args {
                                    st.escape(&tt(a));
                                }
                                st.escape(ret_ty);
                            }
                            if let Some(n) = unresolved {
                                let arg_tys: Vec<Type> = args.iter().map(&tt).collect();
                                let mut all: Vec<&Type> = arg_tys.iter().collect();
                                all.push(ret_ty);
                                if opts.user_foreign.contains(n) {
                                    st.ffi(&all, &site);
                                } else {
                                    st.parametric(&all);
                                }
                            }
                        }
                        Instruction::CallIntrinsic { dst, intrinsic, args, ret_ty } => {
                            st.flow(ret_ty, &tt(dst), false);
                            let a: Vec<TRef> = args.iter().map(&tr).collect();
                            let d = TRef { ty: ret_ty.clone(), ..tr(dst) };
                            intrinsic_flow(&mut st, intrinsic, &a, &d, &site);
                        }
                        Instruction::MakeClosure { dst, func, captures, .. } => {
                            if let Some(gi) = by_id.get(func) {
                                let g = &m.module.functions[*gi];
                                let sig = Type::func(g.user_params().iter().map(|(_, t)| t.clone()).collect(), g.ret_ty.clone());
                                st.flow(&sig, &tt(dst), false);
                                // reachable through an indirect call from anywhere, unless the closure value is
                                // only ever dropped (a top-level function `val` that is always called directly)
                                let escapes = f.blocks.iter().any(|b| {
                                    b.instructions.iter().any(|i| {
                                        !matches!(i, Instruction::Release { .. } | Instruction::Retain { .. } | Instruction::DebugDeclare { .. } | Instruction::MakeClosure { .. })
                                            && crate::liveness::instr_use_def(i).0.contains(dst)
                                    }) || match &b.terminator {
                                        Terminator::Return(Some(t)) => t == dst,
                                        Terminator::TailCall { args, .. } => args.contains(dst),
                                        _ => false,
                                    }
                                });
                                if escapes {
                                    for p in params_of(mi, *gi) {
                                        st.to_global(&p);
                                    }
                                    st.to_global(&ret_of(mi, *gi));
                                }
                                for ginstr in g.blocks.iter().flat_map(|b| b.instructions.iter()) {
                                    if let Instruction::EnvCapture { index, ty, .. } = ginstr {
                                        if let Some(c) = captures.get(*index as usize) {
                                            if !cells.contains(c) {
                                                st.use_at(&tr(c), ty);
                                            }
                                        }
                                    }
                                }
                            } else {
                                // A body the analysis cannot see may do anything with what it captures.
                                for c in captures {
                                    st.to_global(&tr(c));
                                    st.escape(&tt(c));
                                }
                                st.to_global(&tr(dst));
                                st.escape(&tt(dst));
                            }
                        }
                        Instruction::MakeNamedClosure { dst, sym, ty, .. } => {
                            st.flow(ty, &tt(dst), false);
                            match by_name.get(sym.as_str()) {
                                Some(v) => {
                                    for (tm, tf) in v.clone() {
                                        let g = &mods[tm].module.functions[tf];
                                        let sig = Type::func(g.user_params().iter().map(|(_, t)| t.clone()).collect(), g.ret_ty.clone());
                                        st.flow(&sig, ty, false);
                                        for p in params_of(tm, tf) {
                                            st.to_global(&p);
                                        }
                                        st.to_global(&ret_of(tm, tf));
                                    }
                                }
                                None => {
                                    if opts.user_foreign.contains(sym) {
                                        st.ffi(&[ty], &site);
                                    } else {
                                        st.parametric(&[ty]);
                                    }
                                }
                            }
                        }
                        Instruction::MakeObject { dst, fields, spreads, computed_fields, ty, .. } => {
                            st.def_from(ty, &tr(dst));
                            let (ls, _) = st.tops(ty);
                            for l in ls {
                                st.layouts[l].made = true;
                            }
                            for (name, t) in fields {
                                let (fts, _) = field_tys(ty, name);
                                for ft in fts {
                                    st.use_at(&tr(t), &ft);
                                }
                            }
                            for (_, v) in computed_fields {
                                let (fts, _) = elem_tys(ty);
                                for ft in fts {
                                    st.use_at(&tr(v), &ft);
                                }
                            }
                            for s in spreads {
                                st.to_global(&tr(s));
                                let sty = tt(s);
                                match State::fields_of(&sty) {
                                    Some(sf) => {
                                        for (k, a) in &sf {
                                            let (fts, _) = field_tys(ty, k);
                                            for ft in fts {
                                                st.flow(a, &ft, false);
                                            }
                                        }
                                    }
                                    None => {
                                        let (es, d) = elem_tys(&sty);
                                        let (ts, _) = elem_tys(ty);
                                        for e in &es {
                                            for t in &ts {
                                                st.flow(e, t, false);
                                            }
                                        }
                                        if d {
                                            for t in &ts {
                                                st.flow(&ANY, t, false);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        Instruction::MakeArray { dst, elements, spreads, elem_ty } => {
                            st.def_from(&Type::Array(Box::new(elem_ty.clone())), &tr(dst));
                            for e in elements {
                                st.use_at(&tr(e), elem_ty);
                            }
                            for (_, s) in spreads {
                                st.to_global(&tr(s));
                                let (es, d) = elem_tys(&tt(s));
                                for e in es {
                                    st.flow(&e, elem_ty, false);
                                }
                                if d {
                                    st.flow(&ANY, elem_ty, false);
                                }
                            }
                        }
                        Instruction::Index { dst, object, obj_ty, result_ty, .. } => {
                            let d = TRef { ty: result_ty.clone(), ..tr(dst) };
                            st.flow(result_ty, &tt(dst), false);
                            if st.tbox(&tr(object)).is_some() {
                                st.child(&tr(object), &d);
                            } else {
                                st.flow(&tt(object), obj_ty, false);
                                let (es, dynamic) = elem_tys(obj_ty);
                                for e in es {
                                    st.def_from(&e, &d);
                                }
                                if dynamic {
                                    st.def_from(&ANY, &d);
                                }
                            }
                        }
                        Instruction::IndexSet { object, value, obj_ty, val_ty, .. } => {
                            let reason = if matches!(obj_ty, Type::Object { .. } | Type::Named(_)) { Reason::DynamicKeyWrite } else { Reason::FieldWrite };
                            let v = TRef { ty: val_ty.clone(), ..tr(value) };
                            st.flow(&tt(value), val_ty, false);
                            if let Some(j) = st.tbox(&tr(object)) {
                                st.store_into(&v, j);
                            } else {
                                st.flow(&tt(object), obj_ty, false);
                                let (es, dynamic) = elem_tys(obj_ty);
                                for e in es {
                                    st.use_at(&v, &e);
                                }
                                if dynamic {
                                    st.use_at(&v, &ANY);
                                }
                            }
                            st.write_at(&tr(object), obj_ty, reason, &site);
                        }
                        Instruction::FieldGet { dst, object, field, obj_ty, result_ty } => {
                            let d = TRef { ty: result_ty.clone(), ..tr(dst) };
                            st.flow(result_ty, &tt(dst), false);
                            if st.tbox(&tr(object)).is_some() {
                                st.child(&tr(object), &d);
                            } else {
                                st.flow(&tt(object), obj_ty, false);
                                let (fs, dynamic) = field_tys(obj_ty, field);
                                for e in fs {
                                    st.def_from(&e, &d);
                                }
                                if dynamic {
                                    st.def_from(&ANY, &d);
                                }
                            }
                        }
                        Instruction::FieldSet { object, field, value, obj_ty, val_ty } => {
                            let v = TRef { ty: val_ty.clone(), ..tr(value) };
                            st.flow(&tt(value), val_ty, false);
                            if let Some(j) = st.tbox(&tr(object)) {
                                st.store_into(&v, j);
                            } else {
                                st.flow(&tt(object), obj_ty, false);
                                let (fs, dynamic) = field_tys(obj_ty, field);
                                for e in fs {
                                    st.use_at(&v, &e);
                                }
                                if dynamic {
                                    st.use_at(&v, &ANY);
                                }
                            }
                            st.write_at(&tr(object), obj_ty, Reason::FieldWrite, &site);
                        }
                        Instruction::SealedArrayFieldGet { dst, array, field, arr_ty, result_ty, .. }
                        | Instruction::BoxedArrayFieldGet { dst, array, field, arr_ty, result_ty, .. } => {
                            let d = TRef { ty: result_ty.clone(), ..tr(dst) };
                            st.to_global(&tr(array));
                            st.flow(&tt(array), arr_ty, false);
                            st.flow(result_ty, &tt(dst), false);
                            let (es, dynamic) = elem_tys(arr_ty);
                            for e in es {
                                let (fs, dd) = field_tys(&e, field);
                                for ft in fs {
                                    st.def_from(&ft, &d);
                                }
                                if dd {
                                    st.def_from(&ANY, &d);
                                }
                            }
                            if dynamic {
                                st.def_from(&ANY, &d);
                            }
                        }
                        Instruction::EnvCapture { dst, ty, .. } => {
                            if !cells.contains(dst) {
                                st.def_from(ty, &tr(dst));
                                st.to_global(&tr(dst));
                            }
                        }
                        Instruction::ObjectRest { dst, src, src_ty, .. } => {
                            st.to_global(&tr(src));
                            st.to_global(&tr(dst));
                            st.flow(&tt(src), src_ty, false);
                            let dty = tt(dst);
                            match (State::fields_of(src_ty), State::fields_of(&dty)) {
                                (Some(sf), Some(df)) => {
                                    for (k, a) in &sf {
                                        if let Some(b) = df.get(k) {
                                            st.flow(a, b, false);
                                        }
                                    }
                                }
                                _ => {
                                    st.escape(src_ty);
                                    st.escape(&dty);
                                }
                            }
                        }
                        Instruction::GlobalValSet { slot, value, ty, .. } => {
                            st.mv(&tr(value), &TRef { m: mi, f: usize::MAX, t: *slot as u32, ty: ty.clone() }, false);
                            match globals.get(&(mi, *slot)) {
                                Some(g) => st.flow(ty, &g.clone(), false),
                                None => {
                                    globals.insert((mi, *slot), ty.clone());
                                }
                            }
                        }
                        Instruction::GlobalValGet { dst, slot, ty, .. } => {
                            st.mv(&TRef { m: mi, f: usize::MAX, t: *slot as u32, ty: ty.clone() }, &tr(dst), false);
                            match globals.get(&(mi, *slot)) {
                                Some(g) => st.flow(&g.clone(), ty, false),
                                None => {
                                    globals.insert((mi, *slot), ty.clone());
                                }
                            }
                        }
                        Instruction::MakeCell { init, ty, .. } => {
                            st.use_at(&tr(init), ty);
                            st.to_global(&tr(init));
                        }
                        Instruction::CellGet { dst, ty, .. } => {
                            st.def_from(ty, &tr(dst));
                            st.to_global(&tr(dst));
                        }
                        Instruction::CellSet { value, ty, .. } => {
                            st.use_at(&tr(value), ty);
                            st.to_global(&tr(value));
                        }
                        Instruction::CloneBox { dst, src, .. } => st.mv(&tr(src), &tr(dst), false),
                        Instruction::Box { dst, val, .. } => st.mv(&tr(val), &tr(dst), true),
                        Instruction::Unbox { dst, val, result_ty } => {
                            st.mv(&tr(val), &TRef { ty: result_ty.clone(), ..tr(dst) }, true);
                            st.flow(result_ty, &tt(dst), false);
                        }
                        Instruction::Bind { dst, src, ty } => {
                            st.mv(&tr(src), &TRef { ty: ty.clone(), ..tr(dst) }, false);
                            st.flow(ty, &tt(dst), false);
                        }
                        _ => {}
                    }
                }
                match &b.terminator {
                    Terminator::Return(Some(t)) => st.mv(&tr(t), &ret_of(mi, fi), false),
                    Terminator::TailCall { args, .. } => {
                        for (a, p) in args.iter().zip(params_of(mi, fi).iter()) {
                            st.mv(&tr(a), p, false);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // Solve the dynamic classes: a class something is stored into is one class with every class its
    // value came from (they hold the same object); then contents and reachability flow along the edges
    // and are closed under the type structure of what they hold.
    st.ctx = ("reachable-from-a-dynamic-value".to_string(), Site { module: 0, func: String::new(), span: None });
    st.boxes[DYN].stored = true;
    loop {
        let mut changed = false;
        let edges: Vec<(usize, usize, u8)> = st.edges.iter().copied().collect();
        // 1. stored classes absorb their value ancestors
        let mut rev: HashMap<usize, Vec<usize>> = HashMap::new();
        for (a, b, k) in &edges {
            if *k == 0 {
                let (ra, rb) = (st.bfind(*a), st.bfind(*b));
                if ra != rb {
                    rev.entry(rb).or_default().push(ra);
                }
            }
        }
        let stored: Vec<usize> = (0..st.boxes.len()).filter(|b| st.buf[*b] == *b && st.boxes[*b].stored).collect();
        for s in stored {
            let mut work = vec![s];
            let mut seen: HashSet<usize> = HashSet::new();
            while let Some(x) = work.pop() {
                if !seen.insert(x) {
                    continue;
                }
                if let Some(ps) = rev.get(&x) {
                    work.extend(ps.iter().copied());
                }
            }
            for x in seen {
                if st.bfind(x) != st.bfind(s) {
                    st.bunion(x, s);
                    changed = true;
                }
            }
        }
        // 2. flow along the edges
        for (a, b, k) in &edges {
            let (ra, rb) = (st.bfind(*a), st.bfind(*b));
            if ra == rb {
                continue;
            }
            let (ca, rea): (Vec<usize>, Vec<usize>) =
                (st.boxes[ra].contents.iter().copied().collect(), st.boxes[ra].reach.iter().copied().collect());
            let before = (st.boxes[rb].contents.len(), st.boxes[rb].reach.len());
            match k {
                0 => {
                    for l in ca {
                        st.box_add(rb, l);
                    }
                    for l in rea {
                        st.reach_add(rb, l);
                    }
                }
                1 => {
                    // a read out of `Dyn` can be anything `Dyn` holds
                    for l in rea.iter().chain(if ra == DYN { ca.iter() } else { [].iter() }) {
                        st.box_add(rb, *l);
                        st.reach_add(rb, *l);
                    }
                    let back: Vec<usize> = st.boxes[rb].reach.iter().copied().collect();
                    let b2 = st.boxes[ra].reach.len();
                    for l in back {
                        st.reach_add(ra, l);
                    }
                    changed |= st.boxes[ra].reach.len() != b2;
                }
                _ => {
                    for l in ca.into_iter().chain(rea) {
                        st.reach_add(rb, l);
                    }
                }
            }
            changed |= (st.boxes[rb].contents.len(), st.boxes[rb].reach.len()) != before;
        }
        // 3. close under the type structure
        for bi in 0..st.boxes.len() {
            if st.bfind(bi) != bi || !st.boxes[bi].dynamic {
                continue;
            }
            let held: Vec<usize> = st.boxes[bi].contents.iter().chain(st.boxes[bi].reach.iter()).copied().collect();
            for l in held {
                let ty = st.layouts[l].ty.clone();
                let root = st.bfind(bi);
                if root == DYN {
                    let before = (st.boxes[DYN].contents.len(), st.escaped.len());
                    st.escape(&ty);
                    changed |= (st.boxes[DYN].contents.len(), st.escaped.len()) != before;
                } else {
                    let before = st.boxes[root].reach.len();
                    let (mut ls, mut bs, mut seen) = (Vec::new(), Vec::new(), HashSet::new());
                    st.deep(&ty, &mut ls, &mut bs, &mut seen);
                    for x in ls {
                        st.reach_add(root, x);
                    }
                    for nb in bs {
                        st.merge_nested(root, nb);
                    }
                    let now = st.bfind(root);
                    changed |= now != root || st.boxes[now].reach.len() != before;
                }
            }
        }
        if !changed {
            break;
        }
    }

    // Taint: direct writes, then box writes, then alias classes.
    let mut class_taint: HashMap<usize, Taint> = HashMap::new();
    let direct = std::mem::take(&mut st.direct);
    for (l, reason, site, via) in direct {
        let r = st.find(l);
        class_taint.entry(r).or_insert(Taint { reason, site, via });
    }
    for bi in 0..st.boxes.len() {
        if st.bfind(bi) != bi {
            continue;
        }
        let Some((reason, site)) = st.boxes[bi].written.clone() else { continue };
        let via = if bi == DYN { "held by AnyVal / a generic box".to_string() } else { format!("held by {}", st.boxes[bi].key) };
        let held: Vec<usize> = st.boxes[bi].contents.iter().copied().collect();
        for l in held {
            let r = st.find(l);
            class_taint.entry(r).or_insert(Taint { reason, site: site.clone(), via: via.clone() });
        }
    }
    // A record's static type does not fix the layout of the object behind it: a literal keeps its own narrower
    // layout in a wider slot, a recursive record is spelled by name or by body, and a sum's node is read and
    // written under its variant's record type. A write through one reaches every record layout and sum that
    // could describe the same object.
    let shapes: Vec<Vec<IndexMap<String, Type>>> = st
        .layouts
        .iter()
        .map(|l| match &l.ty {
            Type::Union(ms) if l.kind == Kind::Sum => ms.iter().filter_map(State::fields_of).collect(),
            ty => State::fields_of(ty).into_iter().collect(),
        })
        .collect();
    let mut work: Vec<usize> = (0..st.layouts.len()).filter(|l| class_taint.contains_key(&st.find(*l))).collect();
    while let Some(w) = work.pop() {
        let root = st.find(w);
        let t = class_taint[&root].clone();
        for l in 0..st.layouts.len() {
            let r = st.find(l);
            if class_taint.contains_key(&r) || !shapes[w].iter().any(|w| shapes[l].iter().any(|f| may_be_one_object(w, f))) {
                continue;
            }
            let via = "may be the object written under another type".to_string();
            class_taint.insert(r, Taint { via, ..t.clone() });
            work.extend((0..st.layouts.len()).filter(|x| st.find(*x) == r));
        }
    }
    let dyn_held: HashSet<usize> = st.boxes[DYN].contents.clone();
    let mut any_dyn_write = st.boxes[DYN].written.clone();
    for bi in 0..st.boxes.len() {
        if any_dyn_write.is_none() && st.boxes[bi].dynamic && st.bfind(bi) == bi {
            any_dyn_write = st.boxes[bi].written.clone();
        }
    }
    for l in 0..st.layouts.len() {
        let r = st.find(l);
        st.layouts[l].in_dyn = dyn_held.contains(&l);
        if let Some(t) = class_taint.get(&r) {
            let mut t = t.clone();
            if st.layouts[l].static_write.is_none() && t.via.is_empty() {
                t.via = "aliases a written layout".to_string();
            }
            st.layouts[l].taint = Some(t);
        }
    }
    Analysis { layouts: st.layouts, dyn_written: any_dyn_write }
}

fn intrinsic_flow(st: &mut State, intrinsic: &Intrinsic, a: &[TRef], d: &TRef, site: &Site) {
    use Intrinsic::*;
    let ret = &d.ty;
    let tys: Vec<&Type> = a.iter().map(|x| &x.ty).chain(std::iter::once(ret)).collect();
    let global = |st: &mut State| {
        for x in a {
            st.to_global(x);
        }
        st.to_global(d);
    };
    // `v` is stored into the container `c`
    let store = |st: &mut State, v: &TRef, c: &TRef| {
        if let Some(j) = st.tbox(c) {
            st.store_into(v, j);
        } else {
            let (es, dynamic) = elem_tys(&c.ty);
            for e in es {
                st.use_at(v, &e);
            }
            if dynamic {
                st.use_at(v, &ANY);
            }
        }
    };
    let load = |st: &mut State, c: &TRef, d: &TRef| {
        if st.tbox(c).is_some() {
            st.child(c, d);
        } else {
            let (es, dynamic) = elem_tys(&c.ty);
            for e in es {
                st.def_from(&e, d);
            }
            if dynamic {
                st.def_from(&ANY, d);
            }
        }
    };
    match intrinsic {
        Push | ArrayPush | ArraySetDyn => {
            if a.len() >= 2 {
                store(st, &a[a.len() - 1], &a[0]);
            }
        }
        ArrayAllocateFilled => {
            if let Some(v) = a.last() {
                store(st, v, d);
            }
        }
        ArrayGet | ObjectGet => {
            if let Some(c) = a.first() {
                load(st, c, d);
            }
        }
        Concat | ArrayConcat | ListCopy | ListReversed | ListWindows | MapOmit | ListJoined { .. } | ListView { .. } => {
            for x in a {
                st.mv(x, d, false);
            }
        }
        ArrayAppend | ArrayPrepend => {
            if let [list, item] = a {
                st.mv(list, d, false);
                store(st, item, d);
            }
        }
        ObjectSet | ObjectSetDyn => {
            if a.len() >= 2 {
                store(st, &a[a.len() - 1], &a[0]);
                if !matches!(a[0].ty, Type::Map { .. }) {
                    let ty = a[0].ty.clone();
                    st.write_at(&a[0], &ty, Reason::StdlibMutator, site);
                }
            }
        }
        BoxObject | BoxArray | BoxFunction | UnboxPtr | Freeze | FromJson { .. } => {
            if let Some(x) = a.first() {
                st.mv(x, d, true);
            }
        }
        DeepClone => {
            if let Some(x) = a.first() {
                st.def_from(&x.ty, d);
            }
        }
        SharedNew => match ret {
            Type::Shared(inner) if !a.is_empty() => st.use_at(&a[0], inner),
            _ => {
                global(st);
                st.parametric(&tys);
            }
        },
        SharedGet => match a.first().map(|x| x.ty.clone()) {
            Some(Type::Shared(inner)) => st.def_from(&inner, d),
            _ => {
                global(st);
                st.parametric(&tys);
            }
        },
        SharedSet => match (a.first().map(|x| x.ty.clone()), a.get(1)) {
            (Some(Type::Shared(inner)), Some(v)) => st.use_at(v, &inner),
            _ => {
                global(st);
                st.parametric(&tys);
            }
        },
        SharedWithLock => match (a.first().map(|x| x.ty.clone()), a.get(1).map(|x| x.ty.clone())) {
            (Some(Type::Shared(inner)), Some(Type::Function { params, ret: fr, .. })) if !a[1].ty.is_opaque_function() => {
                if let Some(p) = params.first() {
                    st.flow(&inner, p, false);
                }
                st.def_from(&fr, d);
            }
            _ => {
                global(st);
                st.parametric(&tys);
            }
        },
        Await | AwaitLast => match a.first().map(|x| x.ty.clone()) {
            Some(Type::Promise(inner)) => st.def_from(&inner, d),
            _ => {
                global(st);
                st.parametric(&tys);
            }
        },
        _ => {
            let borrows = crate::ownership_verify::intrinsic_conventions(intrinsic)
                .is_some_and(|c| c.params.iter().all(|p| *p == Convention::Borrow) && c.vararg.is_none_or(|v| v == Convention::Borrow));
            if !(borrows && st.borrow_call(a, d)) {
                global(st);
                st.parametric(&tys);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Type {
        Type::Object { fields: IndexMap::from([("x".to_string(), Type::Int64)]).into(), sealed: true, name: None }
    }

    fn key(fields: &IndexMap<String, Type>) -> String {
        fields.keys().cloned().collect::<Vec<_>>().join(",")
    }

    fn func(id: u32, name: &str, instructions: Vec<Instruction>, temps: Vec<(u32, Type)>) -> LinFunction {
        LinFunction {
            id: FuncId(id),
            name: Some(name.into()),
            params: Vec::new(),
            is_closure: false,
            ret_ty: Type::Null,
            boxed_return: false,
            param_conventions: Vec::new(),
            ret_convention: Convention::Own,
            blocks: vec![BasicBlock { id: BlockId(0), label: None, instructions, terminator: Terminator::Return(None), span: None, instr_spans: Vec::new() }],
            temp_count: temps.len() as u32,
            temp_types: temps.into_iter().map(|(t, ty)| (Temp(t), ty)).collect(),
            intrinsic_slots: HashMap::new(),
            repr: Vec::new(),
            coverage_origin: None,
            substr_fuse: HashMap::new(),
            getset_fuse: Default::default(),
            rc_inserted: false,
            read_parent: HashMap::new(),
            tco_exact_slots: Vec::new(),
            consumed_global_slots: Vec::new(),
            alias_boxes: Default::default(),
            borrowed_record_lists: Default::default(),
            ret_may_alias: false,
            rc_taken: Default::default(),
            never_frozen: Default::default(),
            checked_writes: Default::default(),
            interleaved_loops: Default::default(),
        }
    }

    /// A function that writes a field of a dynamic value it got from code the analysis cannot see.
    fn dynamic_writer() -> LinFunction {
        func(
            1,
            "writer",
            vec![
                Instruction::Call { dst: Temp(0), callee: CallTarget::Named("somewhere".into()), args: vec![], ret_ty: ANY },
                Instruction::Const { dst: Temp(1), val: Const::Str("x".into()) },
                Instruction::Const { dst: Temp(2), val: Const::Int(1, Type::Int64) },
                Instruction::IndexSet { object: Temp(0), key: Temp(1), value: Temp(2), obj_ty: ANY, key_ty: Type::Str, val_ty: Type::Int64, nonneg: false, proven_inbounds: false },
            ],
            vec![(0, ANY), (1, Type::Str), (2, Type::Int64)],
        )
    }

    fn immutable_with(holder: Vec<Instruction>, temps: Vec<(u32, Type)>) -> bool {
        let module = LinModule {
            functions: vec![func(0, "holder", holder, temps), dynamic_writer()],
            global_fn_slots: HashMap::new(),
            intrinsics: HashMap::new(),
            default_descriptors: HashMap::new(),
            heap_facts: None,
            imported: false, initialises: Default::default(),
            reading_params: Default::default(),
            immutable: None, foreign_symbols: Default::default()
        };
        let analysis = analyze(&[ModuleInput { path: "t", module: &module }], &Options { record_key: key, user_foreign: HashSet::new(), debug: false });
        analysis.facts(key).immutable_value(&record())
    }

    fn literal() -> Instruction {
        Instruction::MakeObject { dst: Temp(1), fields: vec![("x".into(), Temp(0))], spreads: vec![], computed_fields: vec![], order: vec![], ty: record(), stack: false }
    }

    fn x() -> Instruction {
        Instruction::Const { dst: Temp(0), val: Const::Int(7, Type::Int64) }
    }

    #[test]
    fn a_record_nothing_hands_on_is_immutable() {
        assert!(immutable_with(vec![x(), literal()], vec![(0, Type::Int64), (1, record())]));
    }

    #[test]
    fn a_direct_call_of_an_unknown_function_is_opaque() {
        let call = Instruction::Call { dst: Temp(2), callee: CallTarget::Direct(FuncId(99)), args: vec![Temp(1)], ret_ty: Type::Null };
        assert!(!immutable_with(vec![x(), literal(), call], vec![(0, Type::Int64), (1, record()), (2, Type::Null)]));
    }

    #[test]
    fn a_closure_over_an_unknown_function_lets_its_captures_escape() {
        let ty = Type::func(vec![], Type::Null);
        let closure = Instruction::MakeClosure { dst: Temp(2), func: FuncId(99), captures: vec![Temp(1)], capture_kinds: vec![], ret_ty: ty.clone(), thread_bound: false };
        assert!(!immutable_with(vec![x(), literal(), closure], vec![(0, Type::Int64), (1, record()), (2, ty)]));
    }
}
