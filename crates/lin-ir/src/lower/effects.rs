//! What a callback does that another step of a combinator chain could tell apart (spec, combinator
//! order): input and output, and reads and writes of bindings and containers visible outside it.
//!
//! Two steps may run interleaved only when [`Effects::conflicts`] is false. Everything not understood
//! is taken to do everything.

use std::cell::OnceCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use lin_check::typed_ir::*;
use lin_check::types::Type;

use crate::container_safety::for_each_child;

const LIST: u8 = 1;
const RECORD: u8 = 2;
const MAP: u8 = 4;
const ALL: u8 = LIST | RECORD | MAP;

/// Library modules whose functions neither perform input or output nor hold state.
const PLAIN_MODULES: &[&str] = &[
    "std/array", "std/encoding", "std/iter", "std/json", "std/math", "std/number", "std/object",
    "std/path", "std/string",
];

/// A `var` binding: the module that declares it and its slot.
type Var = (usize, usize);

#[derive(Clone, Default, PartialEq)]
pub(crate) struct Effects {
    /// Input or output.
    io: bool,
    /// The kinds of container written and read.
    writes: u8,
    reads: u8,
    var_writes: BTreeSet<Var>,
    var_reads: BTreeSet<Var>,
    /// Runs code that cannot be seen, which may read or write any `var`.
    opaque: bool,
    /// Writes a list that may hold records, or a `var` holding one: a list slot read in place may
    /// then hold another record, or have moved.
    moves_records: bool,
}

impl Effects {
    fn everything() -> Effects {
        Effects { io: true, writes: ALL, reads: ALL, opaque: true, moves_records: true, ..Effects::default() }
    }

    pub(crate) fn union(&mut self, other: &Effects) {
        self.io |= other.io;
        self.writes |= other.writes;
        self.reads |= other.reads;
        self.opaque |= other.opaque;
        self.moves_records |= other.moves_records;
        self.var_writes.extend(other.var_writes.iter().copied());
        self.var_reads.extend(other.var_reads.iter().copied());
    }

    pub(crate) fn has_side_effects(&self) -> bool {
        self.io || self.writes != 0 || self.opaque || !self.var_writes.is_empty()
    }

    /// True when running the two interleaved could be told apart from running one after the other.
    pub(crate) fn conflicts(&self, other: &Effects) -> bool {
        let sees = |w: &Effects, r: &Effects| {
            w.writes & r.reads != 0
                || w.var_writes.iter().any(|v| r.var_reads.contains(v))
                || (w.opaque && !r.var_reads.is_empty())
                || (r.opaque && !w.var_writes.is_empty())
        };
        (self.has_side_effects() && other.has_side_effects()) || sees(self, other) || sees(other, self)
    }

    pub(crate) fn may_assign_vars(&self) -> bool {
        self.opaque || !self.var_writes.is_empty()
    }

    pub(crate) fn writes_lists(&self) -> bool {
        self.writes & LIST != 0
    }

    pub(crate) fn writes_maps(&self) -> bool {
        self.writes & MAP != 0
    }

    pub(crate) fn moves_records(&self) -> bool {
        self.moves_records
    }

    pub(crate) fn also_reads_lists(&mut self) {
        self.reads |= LIST;
    }
}

fn may_be_function(ty: &Type) -> bool {
    match ty {
        Type::Function { .. } => true,
        Type::Union(ts) => ts.iter().any(may_be_function),
        _ => false,
    }
}

/// Whether a value of type `ty` can be a list with a record in one of its slots.
fn may_hold_records(ty: &Type, depth: u8) -> bool {
    match ty {
        Type::Array(e) => !(e.is_numeric() || matches!(**e, Type::Bool | Type::Str | Type::StrLit(_) | Type::Null)),
        Type::Union(ts) => depth > 6 || ts.iter().any(|t| may_hold_records(t, depth + 1)),
        _ => kinds(ty, false, 0) & LIST != 0,
    }
}

/// The containers a value of type `ty` refers to, itself or (when `deep`) through what it holds.
fn kinds(ty: &Type, deep: bool, depth: u8) -> u8 {
    if depth > 6 {
        return ALL;
    }
    let inner = |t: &Type| if deep { kinds(t, deep, depth + 1) } else { 0 };
    match ty {
        Type::Array(e) => LIST | inner(e),
        Type::FixedArray(es) => es.iter().fold(LIST, |k, t| k | inner(t)),
        Type::Object { fields, .. } => fields.values().fold(RECORD, |k, t| k | inner(t)),
        Type::Map { value, .. } => MAP | inner(value),
        Type::Union(ts) => ts.iter().fold(0, |k, t| k | kinds(t, deep, depth + 1)),
        Type::Named(_) | Type::TypeVar(_) | Type::Iterator(_) | Type::Stream(_) | Type::Shared(_) | Type::Promise(_) | Type::Opaque(..) => ALL,
        _ => 0,
    }
}

/// The bindings of one module that a call or a read may name.
#[derive(Default)]
struct Module {
    intrinsics: HashMap<usize, String>,
    spec_origins: HashMap<usize, String>,
    /// Per slot of a `val` bound to a function literal, or a top-level `val`: the literal's name when the
    /// value is a function, `None` for any other value.
    values: HashMap<usize, Option<Option<String>>>,
    names: HashMap<usize, String>,
    exports: HashMap<String, Vec<usize>>,
    imports: HashMap<usize, (String, String)>,
    foreign: HashSet<usize>,
    vars: HashSet<usize>,
}

impl Module {
    /// The module's index, and the bodies its `values` were read from.
    fn new(module: &TypedModule) -> (Module, HashMap<usize, &TypedExpr>) {
        let mut bodies = HashMap::new();
        let mut m = Module {
            intrinsics: module.intrinsics.clone(),
            spec_origins: module.spec_origins.clone(),
            values: HashMap::new(),
            names: HashMap::new(),
            exports: HashMap::new(),
            imports: HashMap::new(),
            foreign: HashSet::new(),
            vars: HashSet::new(),
        };
        for stmt in &module.statements {
            match stmt {
                TypedStmt::Val { slot, name, value, .. } => {
                    if let Some(name) = name {
                        m.exports.entry(name.clone()).or_default().push(*slot);
                        m.names.insert(*slot, name.clone());
                    }
                    bodies.insert(*slot, value);
                }
                TypedStmt::Var { slot, name: Some(name), .. } => {
                    m.exports.entry(name.clone()).or_default().push(*slot);
                }
                TypedStmt::Import { path, bindings, .. } => {
                    for b in bindings {
                        m.imports.insert(b.slot, (path.clone(), b.name.clone()));
                    }
                }
                TypedStmt::ForeignImport { bindings, .. } => m.foreign.extend(bindings.iter().map(|b| b.slot)),
                _ => {}
            }
            match stmt {
                TypedStmt::Val { value, .. }
                | TypedStmt::Var { value, .. }
                | TypedStmt::Destructure { value, .. }
                | TypedStmt::ArrayDestructure { value, .. }
                | TypedStmt::Expr(value) => m.collect(value, &mut bodies),
                _ => {}
            }
            if let TypedStmt::Var { slot, .. } = stmt {
                m.vars.insert(*slot);
            }
        }
        for (slot, body) in &bodies {
            let function = match body {
                TypedExpr::Function { name, .. } => Some(name.clone()),
                _ => None,
            };
            m.values.insert(*slot, function);
        }
        (m, bodies)
    }

    /// Record the `var`s and local functions declared anywhere inside `e`.
    fn collect<'a>(&mut self, e: &'a TypedExpr, bodies: &mut HashMap<usize, &'a TypedExpr>) {
        if let TypedExpr::Block { stmts, .. } = e {
            for stmt in stmts.iter() {
                match stmt {
                    TypedStmt::Var { slot, .. } => {
                        self.vars.insert(*slot);
                    }
                    TypedStmt::Val { slot, value: value @ TypedExpr::Function { .. }, .. } => {
                        bodies.insert(*slot, value);
                    }
                    _ => {}
                }
            }
        }
        for_each_child(e, &mut |child| self.collect(child, bodies));
    }
}

impl Module {
    /// Whether `e` is a call that always answers with a list made for it.
    fn allocates(&self, e: &TypedExpr) -> bool {
        match e {
            TypedExpr::Coerce { expr, .. } => self.allocates(expr),
            TypedExpr::FromJson { value, .. } => self.allocates(value),
            TypedExpr::Call { func, partial: false, .. } => {
                let TypedExpr::LocalGet { slot, .. } = func.as_ref() else { return false };
                let name = if let Some(intrinsic) = self.intrinsics.get(slot) {
                    match intrinsic.as_str() {
                        "lin_array_allocate" => Some("arrayAllocate"),
                        "lin_array_allocate_filled" => Some("arrayAllocateFilled"),
                        _ => None,
                    }
                } else if let Some((_, name)) = self.imports.get(slot).filter(|(path, _)| path == "std/array") {
                    Some(name.as_str())
                } else if self.spec_origins.get(slot).is_some_and(|path| path == "std/array") {
                    self.names.get(slot).map(|name| name.split('$').next().unwrap_or(name))
                } else {
                    None
                };
                matches!(name, Some("arrayAllocate" | "arrayAllocateFilled"))
            }
            _ => false,
        }
    }
}

/// The slots a body declares, and those of them bound only to a container it built itself.
#[derive(Default)]
struct Locals {
    declared: HashSet<usize>,
    fresh: HashSet<usize>,
    assigned: HashSet<usize>,
}

impl Locals {
    fn of(e: &TypedExpr, module: &Module) -> Locals {
        let mut locals = Locals::default();
        locals.visit(e, module);
        for slot in &locals.assigned {
            locals.fresh.remove(slot);
        }
        locals
    }

    fn visit(&mut self, e: &TypedExpr, module: &Module) {
        match e {
            TypedExpr::Function { params, .. } => self.declared.extend(params.iter().map(|p| p.slot)),
            TypedExpr::LocalSet { slot, .. } => {
                self.assigned.insert(*slot);
            }
            TypedExpr::Block { stmts, .. } => {
                for stmt in stmts.iter() {
                    match stmt {
                        TypedStmt::Val { slot, value, .. } | TypedStmt::Var { slot, value, .. } => {
                            self.declared.insert(*slot);
                            if matches!(value, TypedExpr::MakeArray { .. } | TypedExpr::MakeObject { .. }) || module.allocates(value) {
                                self.fresh.insert(*slot);
                            }
                        }
                        TypedStmt::Destructure { obj_slot, fields, .. } => {
                            self.declared.insert(*obj_slot);
                            self.declared.extend(fields.iter().map(|f| f.1));
                        }
                        TypedStmt::ArrayDestructure { elements, .. } => self.declared.extend(elements.iter().map(|x| x.1)),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        for_each_child(e, &mut |child| self.visit(child, module));
    }
}

/// Effects of one body, and the bindings it calls whose effects are to be added.
struct Walk<'m> {
    modules: &'m [Rc<Module>],
    paths: &'m HashMap<String, usize>,
    module: usize,
    locals: Locals,
    effects: Effects,
    calls: Vec<Var>,
}

impl Walk<'_> {
    fn fresh(&self, e: &TypedExpr) -> bool {
        match e {
            TypedExpr::LocalGet { slot, .. } => self.locals.fresh.contains(slot),
            TypedExpr::Coerce { expr, .. } => self.fresh(expr),
            _ => false,
        }
    }

    fn read(&mut self, e: &TypedExpr, deep: bool) {
        if !self.fresh(e) {
            self.effects.reads |= kinds(&e.ty_ref(), deep, 0);
        }
    }

    fn write(&mut self, target: &TypedExpr, ty: &Type) {
        if !self.fresh(target) {
            self.effects.writes |= kinds(ty, false, 0);
            self.effects.moves_records |= may_hold_records(ty, 0);
        }
    }

    fn visit(&mut self, e: &TypedExpr) {
        match e {
            TypedExpr::LocalGet { slot, .. } => {
                let m = &self.modules[self.module];
                if m.vars.contains(slot) && !self.locals.declared.contains(slot) {
                    self.effects.var_reads.insert((self.module, *slot));
                }
            }
            TypedExpr::LocalSet { slot, value, .. } => {
                if !self.locals.declared.contains(slot) {
                    self.effects.var_writes.insert((self.module, *slot));
                    self.effects.moves_records |= kinds(&value.ty_ref(), true, 0) & LIST != 0;
                }
            }
            TypedExpr::Index { object, .. } | TypedExpr::FieldGet { object, .. } => self.read(object, false),
            TypedExpr::IndexSet { object, obj_ty, .. } => self.write(object, obj_ty),
            TypedExpr::BinaryOp { left, right, .. } => {
                self.read(left, true);
                self.read(right, true);
            }
            TypedExpr::StringInterp { parts, .. } => {
                for part in parts.iter() {
                    if let TypedStringPart::Expr(e) = part {
                        self.read(e, true);
                    }
                }
            }
            TypedExpr::MakeObject { spreads, .. } => {
                for spread in spreads.iter() {
                    self.read(spread, false);
                }
            }
            TypedExpr::MakeArray { spreads, .. } => {
                for (_, spread) in spreads.iter() {
                    self.read(spread, false);
                }
            }
            TypedExpr::Match { scrutinee, .. } => self.read(scrutinee, true),
            TypedExpr::Is { expr, .. } => self.read(expr, true),
            TypedExpr::FromJson { value, .. } => self.read(value, true),
            TypedExpr::Block { stmts, .. } => {
                for stmt in stmts.iter() {
                    match stmt {
                        TypedStmt::Destructure { value, .. } | TypedStmt::ArrayDestructure { value, .. } => self.read(value, false),
                        _ => {}
                    }
                }
            }
            TypedExpr::Call { func, args, .. } => {
                self.call(func, args);
                for arg in args.iter() {
                    self.visit(arg);
                }
                return;
            }
            _ => {}
        }
        for_each_child(e, &mut |child| self.visit(child));
    }

    fn everything(&mut self) {
        self.effects.union(&Effects::everything());
    }

    fn call(&mut self, func: &TypedExpr, args: &[TypedExpr]) {
        let m = &self.modules[self.module];
        let slot = match func {
            TypedExpr::LocalGet { slot, .. } => *slot,
            TypedExpr::Function { .. } => return self.visit(func),
            TypedExpr::Coerce { expr, .. } => return self.call(expr, args),
            _ => {
                self.visit(func);
                return self.everything();
            }
        };
        if let Some(name) = m.intrinsics.get(&slot) {
            return self.intrinsic(name, args);
        }
        if let Some((path, name)) = m.imports.get(&slot) {
            if path.starts_with("std/") {
                return self.library(path, name, args);
            }
            match self.paths.get(path).map(|&i| (i, self.modules[i].exports.get(name))) {
                Some((i, Some(slots))) if slots.iter().all(|s| matches!(self.modules[i].values.get(s), Some(Some(_)))) => {
                    self.calls.extend(slots.iter().map(|s| (i, *s)));
                }
                _ => self.everything(),
            }
            return;
        }
        match m.values.get(&slot) {
            Some(Some(name)) => {
                let spec = name.as_deref().or(m.names.get(&slot).map(String::as_str)).unwrap_or("");
                match m.spec_origins.get(&slot) {
                    Some(path) if path.starts_with("std/") && !spec.contains("__cblam") => {
                        self.library(path, spec.split('$').next().unwrap_or(spec), args)
                    }
                    _ => self.calls.push((self.module, slot)),
                }
            }
            _ => self.everything(),
        }
    }

    /// A callback handed to a library function, which calls it.
    fn argument_function(&mut self, arg: &TypedExpr) {
        match arg {
            TypedExpr::Function { .. } => {}
            TypedExpr::Coerce { expr, .. } => self.argument_function(expr),
            TypedExpr::LocalGet { slot, .. } => {
                let m = &self.modules[self.module];
                match (m.intrinsics.get(slot), m.imports.get(slot)) {
                    (None, None) => self.call(arg, &[]),
                    (None, Some((path, _))) if !path.starts_with("std/") => self.call(arg, &[]),
                    // A library function used as a value: its arguments are not known here.
                    (_, Some((path, name))) if path == "std/io" && matches!(name.as_str(), "print" | "printErr") => {
                        self.effects.io = true;
                    }
                    (_, Some((path, _))) if matches!(path.as_str(), "std/math" | "std/number") => {}
                    _ => self.everything(),
                }
            }
            _ => self.everything(),
        }
    }

    fn arguments(&mut self, args: &[TypedExpr], writes: &[usize]) {
        for (i, arg) in args.iter().enumerate() {
            let ty = arg.ty_ref();
            if may_be_function(&ty) {
                self.argument_function(arg);
            } else if matches!(*ty, Type::Stream(_)) {
                self.everything();
            } else if writes.contains(&i) {
                self.write(arg, &ty);
            } else {
                self.read(arg, true);
            }
        }
    }

    fn library(&mut self, path: &str, name: &str, args: &[TypedExpr]) {
        if path == "std/io" && matches!(name, "print" | "printErr") {
            self.effects.io = true;
            return self.arguments(args, &[]);
        }
        if !PLAIN_MODULES.contains(&path) {
            return self.everything();
        }
        match lin_common::stdlib_effects::lookup(path, name) {
            // `push` and `set` write their first argument and keep the value without reading it.
            Some((writes, _)) if path == "std/array" && matches!(name, "push" | "set") => {
                if let Some(target) = args.first() {
                    self.write(target, &target.ty_ref());
                }
                debug_assert_eq!(writes, [0]);
            }
            Some((writes, _)) => self.arguments(args, writes),
            // An unclassified function may write any container it is given.
            None if args.iter().all(|a| kinds(&a.ty_ref(), false, 0) == 0) => self.arguments(args, &[]),
            None => self.everything(),
        }
    }

    fn intrinsic(&mut self, name: &str, args: &[TypedExpr]) {
        match name {
            "lin_push" | "lin_array_set" | "lin_object_set" | "lin_list_remove_at" | "lin_list_move_last" => {
                if let Some(target) = args.first() {
                    self.write(target, &target.ty_ref());
                }
            }
            "lin_print" => {
                self.effects.io = true;
                self.arguments(args, &[]);
            }
            "lin_array_allocate" | "lin_array_allocate_filled" | "lin_every" | "lin_filter" | "lin_find" | "lin_for"
            | "lin_iter" | "lin_keys" | "lin_length" | "lin_map" | "lin_range" | "lin_reduce" | "lin_some" | "lin_to_json"
            | "lin_to_string" | "lin_value_key" | "lin_while" | "lin_map_entry_key" | "lin_map_entry_value"
            | "lin_list_insert_index" => {
                self.arguments(args, &[])
            }
            _ => self.everything(),
        }
    }
}

/// What is known of the user modules a program imports, the same whichever module is being lowered:
/// their bindings only ever name one another.
#[derive(Default)]
struct Imported {
    /// An empty place for the module being lowered, then each imported user module.
    modules: Vec<Rc<Module>>,
    paths: HashMap<String, usize>,
    functions: HashMap<Var, Effects>,
    /// The function parameters nothing reached through is kept or written.
    read_only: HashSet<super::read_only::Param>,
    /// The list parameters whose function keeps no hold of the list itself.
    list_only: HashSet<super::read_only::Param>,
    /// Per function that can return a new map, the functions that must return one for it to.
    new_maps: HashMap<Var, Vec<usize>>,
}

/// The functions that must all return a new map for this function body to return one, or `None`
/// where it may return something else whatever they do.
fn new_map_needs(body: &TypedExpr) -> Option<Vec<usize>> {
    fn value(e: &TypedExpr, calls: &mut Vec<usize>) -> bool {
        match e {
            TypedExpr::MakeObject { .. } => true,
            TypedExpr::Coerce { expr, .. } => value(expr, calls),
            TypedExpr::Block { expr, .. } => value(expr, calls),
            TypedExpr::Return { value: returned, .. } => value(returned, calls),
            TypedExpr::If { then_br, else_br, .. } => value(then_br, calls) && value(else_br, calls),
            TypedExpr::Call { func, partial: false, .. } => match func.as_ref() {
                TypedExpr::LocalGet { slot, .. } => {
                    calls.push(*slot);
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }
    let TypedExpr::Function { body, .. } = body else { return None };
    let mut calls = Vec::new();
    let mut all = value(body, &mut calls);
    returns_of(body, &mut |returned| all &= value(returned, &mut calls));
    all.then_some(calls)
}

struct MapNames<'a> {
    index: &'a EffectIndex,
    /// The bodies of the module being lowered.
    bodies: HashMap<usize, &'a TypedExpr>,
}

impl MapNames<'_> {
    fn new_map_from(&self, module: usize, slot: usize, depth: u8) -> bool {
        let targets = callees(&self.index.modules, &self.index.imported.paths, module, slot);
        depth < 4
            && !targets.is_empty()
            && targets.iter().all(|(m, s)| {
                let own;
                let needs = if *m == 0 {
                    own = self.bodies.get(s).and_then(|body| new_map_needs(body));
                    own.as_ref()
                } else {
                    self.index.imported.new_maps.get(&(*m, *s))
                };
                needs.is_some_and(|calls| calls.iter().all(|call| self.new_map_from(*m, *call, depth + 1)))
            })
    }
}

/// Every value a `return` of this function body hands back.
fn returns_of<'a>(e: &'a TypedExpr, f: &mut dyn FnMut(&'a TypedExpr)) {
    match e {
        TypedExpr::Function { .. } => {}
        TypedExpr::Return { value, .. } => f(value),
        _ => for_each_child(e, &mut |child| returns_of(child, f)),
    }
}

impl super::private_maps::Names for MapNames<'_> {
    fn reads_only(&self, func: &TypedExpr) -> bool {
        let TypedExpr::LocalGet { slot, .. } = func else { return false };
        let m = &self.index.modules[0];
        let std = |path: &str| matches!(path, "std/array" | "std/object" | "std/string");
        let name = if let Some(intrinsic) = m.intrinsics.get(slot) {
            intrinsic.strip_prefix("lin_")
        } else if let Some((_, name)) = m.imports.get(slot).filter(|(path, _)| std(path)) {
            Some(name.as_str())
        } else if m.spec_origins.get(slot).is_some_and(|path| std(path)) {
            m.names.get(slot).map(|name| name.split('$').next().unwrap_or(name))
        } else {
            None
        };
        matches!(name, Some("keys" | "values" | "entries" | "length"))
    }

    fn returns_new_map(&self, func: &TypedExpr) -> bool {
        matches!(func, TypedExpr::LocalGet { slot, .. } if self.new_map_from(0, *slot, 0))
    }
}

/// The analysis of a program's imports, made by the first module lowered and reused by the rest.
/// Every use has to be given the same imports.
#[derive(Default)]
pub struct SharedEffects(OnceCell<Rc<Imported>>);

/// The effects of the functions of the module being lowered and of the modules it imports.
#[derive(Default)]
pub(crate) struct EffectIndex {
    /// The module being lowered, then each imported user module.
    modules: Vec<Rc<Module>>,
    imported: Rc<Imported>,
    /// The functions of the module being lowered.
    functions: HashMap<Var, Effects>,
    /// Slots of containers the lowering makes and fills itself.
    hidden: HashSet<usize>,
    read_only: HashSet<super::read_only::Param>,
    list_only: HashSet<super::read_only::Param>,
    /// The slots of maps nothing else refers to ([`super::private_maps`]).
    private_maps: HashSet<usize>,
}

/// The effects of one body in module `module`, without those of the functions it calls, and those calls.
fn walk_body(
    modules: &[Rc<Module>],
    paths: &HashMap<String, usize>,
    module: usize,
    params: &[TypedParam],
    body: &TypedExpr,
    hidden: &HashSet<usize>,
) -> (Effects, Vec<Var>) {
    let mut locals = Locals::of(body, &modules[module]);
    locals.fresh.extend(hidden);
    locals.declared.extend(params.iter().map(|p| p.slot));
    let mut walk = Walk { modules, paths, module, locals, effects: Effects::default(), calls: Vec::new() };
    walk.visit(body);
    (walk.effects, walk.calls)
}

/// The user functions a call of `slot` in `module` runs; none where that is not known.
fn callees(modules: &[Rc<Module>], paths: &HashMap<String, usize>, module: usize, slot: usize) -> Vec<Var> {
    let m = &modules[module];
    if let Some((path, name)) = m.imports.get(&slot) {
        let found = paths.get(path).and_then(|&i| modules[i].exports.get(name).map(|slots| (i, slots)));
        return match found {
            Some((i, slots)) if slots.iter().all(|s| matches!(modules[i].values.get(s), Some(Some(_)))) => slots.iter().map(|s| (i, *s)).collect(),
            _ => Vec::new(),
        };
    }
    match m.values.get(&slot) {
        Some(Some(_)) if !m.intrinsics.contains_key(&slot) && !m.spec_origins.get(&slot).is_some_and(|p| p.starts_with("std/")) => vec![(module, slot)],
        _ => Vec::new(),
    }
}

/// What a call of `slot` in `module` does with a list given to it.
fn takes(modules: &[Rc<Module>], paths: &HashMap<String, usize>, module: usize, slot: usize) -> super::read_only::Takes {
    use super::read_only::Takes;
    let m = &modules[module];
    let std = |path: &str| matches!(path, "std/array" | "std/iter" | "std/string");
    let name = if let Some(intrinsic) = m.intrinsics.get(&slot) {
        intrinsic.strip_prefix("lin_")
    } else if let Some((_, name)) = m.imports.get(&slot).filter(|(path, _)| std(path)) {
        Some(name.as_str())
    } else if m.spec_origins.get(&slot).is_some_and(|path| std(path)) {
        m.names.get(&slot).map(|name| name.split('$').next().unwrap_or(name))
    } else {
        None
    };
    if let Some(reader) = name.and_then(super::slice_view::reader_name) {
        let runs_callbacks = matches!(reader, "for" | "map" | "filter" | "reduce" | "some" | "every" | "find" | "findMap" | "findIndex");
        return Takes::Reader { runs_callbacks };
    }
    if name == Some("while") {
        return Takes::Loop;
    }
    let functions = callees(modules, paths, module, slot);
    if functions.is_empty() { Takes::Unknown } else { Takes::Functions(functions) }
}

/// The effects of the `bodies` of some modules, each with those of everything it calls. `settled` has
/// the finished effects of the functions they call elsewhere.
fn solve(
    modules: &[Rc<Module>],
    paths: &HashMap<String, usize>,
    bodies: &[(Var, &TypedExpr)],
    settled: &HashMap<Var, Effects>,
) -> HashMap<Var, Effects> {
    // A function's effects are those of its body; a `val`'s, those of computing it.
    let mut nodes: HashMap<Var, (Effects, Vec<Var>)> = HashMap::new();
    for ((module, slot), body) in bodies {
        nodes.insert((*module, *slot), walk_body(modules, paths, *module, &[], body, &HashSet::new()));
    }
    let mut callers: HashMap<Var, Vec<Var>> = HashMap::new();
    for (key, (_, calls)) in &nodes {
        for callee in calls {
            callers.entry(*callee).or_default().push(*key);
        }
    }
    let mut functions: HashMap<Var, Effects> = nodes.into_iter().map(|(key, (effects, _))| (key, effects)).collect();
    let mut pending: Vec<Var> = callers.keys().copied().collect();
    while let Some(callee) = pending.pop() {
        let effects = functions.get(&callee).or_else(|| settled.get(&callee)).cloned().unwrap_or_else(Effects::everything);
        for caller in callers.get(&callee).into_iter().flatten() {
            let current = functions.get_mut(caller).expect("a caller has a body");
            let before = current.clone();
            current.union(&effects);
            if *current != before {
                pending.push(*caller);
            }
        }
    }
    functions
}

impl Imported {
    fn new(imports: &std::collections::BTreeMap<String, TypedModule>) -> Imported {
        let mut modules = vec![Rc::new(Module::default())];
        let mut bodies = Vec::new();
        let mut paths = HashMap::new();
        for (path, imported) in imports {
            if !path.starts_with("std/") {
                let index = modules.len();
                paths.insert(path.clone(), index);
                let (module, its_bodies) = Module::new(imported);
                modules.push(Rc::new(module));
                bodies.extend(its_bodies.into_iter().map(|(slot, body)| ((index, slot), body)));
            }
        }
        let functions = solve(&modules, &paths, &bodies, &HashMap::new());
        let none = HashSet::new();
        let read_only = super::read_only::read_only_params(&bodies, &|module, slot| callees(&modules, &paths, module, slot), &none);
        let list_only = super::read_only::list_only_params(&bodies, &|module, slot| takes(&modules, &paths, module, slot), &none);
        let new_maps = bodies.iter().filter_map(|(var, body)| Some((*var, new_map_needs(body)?))).collect();
        Imported { modules, paths, functions, read_only, list_only, new_maps }
    }
}

impl EffectIndex {
    pub(crate) fn new(
        module: &TypedModule,
        imports: &std::collections::BTreeMap<String, TypedModule>,
        shared: &SharedEffects,
    ) -> EffectIndex {
        let imported = shared.0.get_or_init(|| Rc::new(Imported::new(imports))).clone();
        let (entry, entry_bodies) = Module::new(module);
        let mut modules = imported.modules.clone();
        modules[0] = Rc::new(entry);
        let bodies: Vec<(Var, &TypedExpr)> = entry_bodies.into_iter().map(|(slot, body)| ((0, slot), body)).collect();
        let paths = &imported.paths;
        let functions = solve(&modules, paths, &bodies, &imported.functions);
        let read_only = super::read_only::read_only_params(&bodies, &|module, slot| callees(&modules, paths, module, slot), &imported.read_only);
        let list_only = super::read_only::list_only_params(&bodies, &|module, slot| takes(&modules, paths, module, slot), &imported.list_only);
        let mut index = EffectIndex { modules, imported, functions, hidden: HashSet::new(), read_only, list_only, private_maps: HashSet::new() };
        let names = MapNames { index: &index, bodies: bodies.into_iter().map(|((_, slot), body)| (slot, body)).collect() };
        index.private_maps = super::private_maps::private_maps(module, &names);
        index
    }

    /// The effects `run` sees when writes to maps nothing else refers to, other than the one in
    /// `except`, are left out.
    pub(crate) fn apart_from_private_maps<T>(ctx: &mut super::LowerCtx, except: Option<usize>, run: impl FnOnce(&mut super::LowerCtx) -> T) -> T {
        let added: Vec<usize> = ctx
            .effects
            .private_maps
            .iter()
            .filter(|slot| Some(**slot) != except && !ctx.effects.hidden.contains(slot))
            .copied()
            .collect();
        ctx.effects.hidden.extend(added.iter().copied());
        let result = run(ctx);
        for slot in &added {
            ctx.effects.hidden.remove(slot);
        }
        result
    }

    /// Whether every function `func` can name, in the module being lowered, only reads its argument
    /// `index`.
    pub(crate) fn only_reads(&self, func: &TypedExpr, index: usize) -> bool {
        let TypedExpr::LocalGet { slot, .. } = func else { return false };
        if self.modules.is_empty() {
            return false;
        }
        let targets = callees(&self.modules, &self.imported.paths, 0, *slot);
        !targets.is_empty() && targets.iter().all(|(m, s)| self.read_only.contains(&(*m, *s, index)) || self.imported.read_only.contains(&(*m, *s, index)))
    }

    /// Whether every function `func` can name keeps no hold of the list it is given as argument
    /// `index`.
    pub(crate) fn keeps_no_hold(&self, func: &TypedExpr, index: usize) -> bool {
        let TypedExpr::LocalGet { slot, .. } = func else { return false };
        if self.modules.is_empty() {
            return false;
        }
        let targets = callees(&self.modules, &self.imported.paths, 0, *slot);
        !targets.is_empty() && targets.iter().all(|(m, s)| self.list_only.contains(&(*m, *s, index)) || self.imported.list_only.contains(&(*m, *s, index)))
    }

    /// Leave reads and writes of the container in `slot`, which nothing else can reach, out of the
    /// effects of a body.
    pub(crate) fn hide_writes_to(&mut self, slot: usize) {
        self.hidden.insert(slot);
    }

    pub(crate) fn hides_writes_to(&self, target: &TypedExpr) -> bool {
        matches!(target, TypedExpr::LocalGet { slot, .. } if self.hidden.contains(slot))
    }

    /// The effects of running `body` with `params` bound, in the module being lowered.
    pub(crate) fn of_body(&self, params: &[TypedParam], body: &TypedExpr) -> Effects {
        if self.modules.is_empty() {
            return Effects::everything();
        }
        let (mut effects, calls) = walk_body(&self.modules, &self.imported.paths, 0, params, body, &self.hidden);
        for callee in calls {
            match self.functions.get(&callee).or_else(|| self.imported.functions.get(&callee)) {
                Some(other) => effects.union(other),
                None => effects.union(&Effects::everything()),
            }
        }
        effects
    }

    /// Whether a record bound to `slot` can be read from its list slot wherever `stmts` and then
    /// `expr` use it: nothing may replace or move that slot and be followed by a use.
    pub(crate) fn view_survives(&self, slot: usize, stmts: &[TypedStmt], expr: Option<&TypedExpr>) -> bool {
        let mut moved = false;
        for stmt in stmts {
            let value = match stmt {
                TypedStmt::Expr(value)
                | TypedStmt::Val { value, .. }
                | TypedStmt::Var { value, .. }
                | TypedStmt::Destructure { value, .. }
                | TypedStmt::ArrayDestructure { value, .. } => value,
                TypedStmt::Import { .. } | TypedStmt::ForeignImport { .. } => continue,
            };
            match self.after_view(slot, value, moved) {
                Some(now) => moved = now,
                None => return false,
            }
        }
        expr.is_none_or(|e| self.after_view(slot, e, moved).is_some())
    }

    /// Follow `e` in evaluation order: whether the list slot may have been replaced or moved
    /// afterwards, or `None` when `slot` is read after that.
    fn after_view(&self, slot: usize, e: &TypedExpr, moved: bool) -> Option<bool> {
        let moves = self.of_body(&[], e).moves_records;
        if !mentions(e, slot) {
            return Some(moved || moves);
        }
        if !moves {
            return (!moved).then_some(false);
        }
        match e {
            // It may run its body any number of times.
            TypedExpr::Function { .. } => None,
            TypedExpr::If { cond, then_br, else_br, .. } => {
                let moved = self.after_view(slot, cond, moved)?;
                let then = self.after_view(slot, then_br, moved)?;
                Some(self.after_view(slot, else_br, moved)? || then)
            }
            TypedExpr::Match { scrutinee, arms, .. } => {
                let moved = self.after_view(slot, scrutinee, moved)?;
                arms.iter().try_fold(moved, |out, arm| {
                    let moved = match &arm.guard {
                        Some(guard) => self.after_view(slot, guard, moved)?,
                        None => moved,
                    };
                    Some(self.after_view(slot, &arm.body, moved)? || out)
                })
            }
            _ => {
                // A callee may write before it runs a callback that reads the record.
                if let TypedExpr::Call { args, .. } = e {
                    if args.iter().any(|a| matches!(a, TypedExpr::Function { .. }) && mentions(a, slot)) {
                        return None;
                    }
                }
                let mut state = Some(moved);
                crate::monomorphize::for_each_child(e, &mut |child| {
                    state = state.and_then(|moved| self.after_view(slot, child, moved));
                });
                // Whatever the node does itself happens after its parts.
                state.map(|_| true)
            }
        }
    }
}

pub(crate) fn mentions(e: &TypedExpr, slot: usize) -> bool {
    if matches!(e, TypedExpr::LocalGet { slot: s, .. } if *s == slot) {
        return true;
    }
    let mut found = false;
    crate::monomorphize::for_each_child(e, &mut |child| found |= mentions(child, slot));
    found
}

/// Whether a function literal in `e`, which a loop may call again and again, reads `slot`.
pub(crate) fn read_in_function(e: &TypedExpr, slot: usize) -> bool {
    if let TypedExpr::Function { body, .. } = e {
        return mentions(body, slot);
    }
    let mut found = false;
    crate::monomorphize::for_each_child(e, &mut |child| found |= read_in_function(child, slot));
    found
}

/// Whether evaluating `body` may stop the program: anything but reads that are safe by default,
/// construction and arithmetic that cannot trap.
pub(crate) fn may_fail(body: &TypedExpr) -> bool {
    let own = match body {
        TypedExpr::Call { .. } | TypedExpr::FromJson { .. } | TypedExpr::IndexSet { .. } => true,
        TypedExpr::Index { object, .. } => !matches!(*object.ty_ref(), Type::Map { .. } | Type::Object { .. }),
        TypedExpr::Coerce { from, to, .. } => !(super::is_inline_scalar(from) && super::is_inline_scalar(to)),
        TypedExpr::BinaryOp { op: lin_parse::ast::BinOp::Div | lin_parse::ast::BinOp::Mod, right, .. } => {
            !matches!(**right, TypedExpr::IntLit(n, ..) if n > 0) && !matches!(**right, TypedExpr::FloatLit(..))
        }
        _ => false,
    };
    let mut fails = own;
    if !fails {
        crate::monomorphize::for_each_child(body, &mut |child| fails |= may_fail(child));
    }
    fails
}
