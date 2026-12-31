//! Which lists and records can never be frozen, so that writes to them need not look for the mark.
//!
//! A whole-program, flow-insensitive points-to analysis over the lowered IR. An object is a place in
//! the program which makes a value; a temp, field, global or element holds a set of them, and every
//! assignment, call, store and load adds to such sets. An object is frozen if it reaches an argument of
//! `frozen`, directly or inside something which does.
//!
//! The answer must err towards frozen: [`UNKNOWN`] stands for any value from code the analysis does not
//! model, and whatever is handed to such code counts as frozen. Every instruction which can produce or
//! move a heap value has an arm in `Flow::instruction`; a producer without one would leave a set
//! short and drop a check that is needed. `LIN_VERIFY_FROZEN=1` keeps the dropped checks as traps.
//!
//! A conversion which copies is read as the value itself, which only adds to sets. A small function is
//! analysed afresh for each call of it, so that two lists from one allocating helper stay apart.

use crate::ir::*;
use lin_check::types::Type;
use std::collections::{HashMap, HashSet, VecDeque};

/// A function of up to this many instructions gets its own sets for each call site.
const CLONE_SIZE: usize = 80;
const CLONE_DEPTH: u32 = 3;

type Node = u32;
type Obj = u32;

const UNKNOWN: Obj = 0;

#[derive(Clone)]
enum Constraint {
    /// `dst` takes what the field (any element where `None`) of each object here holds.
    Load(Option<u32>, Node),
    /// The field (an element where `None`) of each object here takes what `src` holds.
    Store(Option<u32>, Node),
    /// Each closure here is called with `args`, giving `dst`.
    Call(std::rc::Rc<[Node]>, Node),
    /// Everything here, and all it holds, is handed to code the analysis does not see.
    Escape,
    /// Everything here, and all it holds, is frozen.
    Freeze,
}

#[derive(Default)]
struct Object {
    fields: HashMap<u32, Node>,
    /// Elements and entries stored under keys not known here.
    elem: Option<Node>,
    /// Everything the object holds.
    any: Option<Node>,
    /// The function of a closure.
    function: Option<usize>,
}

struct Instance {
    function: usize,
    temps: Vec<Node>,
    ret: Node,
    /// Whether anything calls it. A function made into a value but only ever called by name has an
    /// instance for the value which nothing runs.
    called: bool,
    context: u32,
    depth: u32,
}

struct Flow<'a> {
    functions: Vec<(usize, &'a LinFunction)>,
    by_name: HashMap<&'a str, Vec<usize>>,
    by_id: HashMap<(usize, FuncId), usize>,
    /// Every name some module declares with `import foreign`.
    foreign: HashSet<&'a str>,
    size: Vec<usize>,

    sets: Vec<HashSet<Obj>>,
    delta: Vec<Vec<Obj>>,
    edges: Vec<HashSet<Node>>,
    constraints: Vec<Vec<Constraint>>,
    queue: VecDeque<Node>,
    objects: Vec<Object>,
    names: HashMap<String, u32>,
    globals: HashMap<(usize, usize), Node>,
    set_globals: HashSet<(usize, usize)>,
    /// `(base, dst)` of every load, for those which turn out to have nothing to load from.
    loads: Vec<(Node, Node)>,

    instances: Vec<Instance>,
    instance_of: HashMap<(usize, u32), usize>,
    contexts: HashMap<(u32, usize, usize, usize), u32>,
    pending: Vec<usize>,
    escape: Node,
    freeze: Node,
    /// For a function with default arguments, the adapters which fill them in, by how many arguments
    /// a call passes beyond the required ones.
    adapters: HashMap<usize, (usize, Vec<usize>)>,
}

impl<'a> Flow<'a> {
    fn node(&mut self) -> Node {
        self.sets.push(HashSet::new());
        self.delta.push(Vec::new());
        self.edges.push(HashSet::new());
        self.constraints.push(Vec::new());
        (self.sets.len() - 1) as Node
    }

    fn object(&mut self) -> Obj {
        self.objects.push(Object::default());
        (self.objects.len() - 1) as Obj
    }

    fn add(&mut self, node: Node, object: Obj) {
        let n = node as usize;
        if self.sets[n].insert(object) {
            if self.delta[n].is_empty() {
                self.queue.push_back(node);
            }
            self.delta[n].push(object);
        }
    }

    fn edge(&mut self, from: Node, to: Node) {
        if from != to && self.edges[from as usize].insert(to) {
            let held: Vec<Obj> = self.sets[from as usize].iter().copied().collect();
            for o in held {
                self.add(to, o);
            }
        }
    }

    fn constrain(&mut self, node: Node, constraint: Constraint) {
        let held: Vec<Obj> = self.sets[node as usize].iter().copied().collect();
        self.constraints[node as usize].push(constraint.clone());
        for o in held {
            self.apply(&constraint, o);
        }
    }

    fn name(&mut self, name: &str) -> u32 {
        let next = self.names.len() as u32;
        *self.names.entry(name.to_string()).or_insert(next)
    }

    fn any_of(&mut self, o: Obj) -> Node {
        if let Some(n) = self.objects[o as usize].any {
            return n;
        }
        let n = self.node();
        self.objects[o as usize].any = Some(n);
        n
    }

    fn elem_of(&mut self, o: Obj) -> Node {
        if let Some(n) = self.objects[o as usize].elem {
            return n;
        }
        let n = self.node();
        self.objects[o as usize].elem = Some(n);
        let any = self.any_of(o);
        self.edge(n, any);
        n
    }

    fn field_of(&mut self, o: Obj, field: u32) -> Node {
        if let Some(&n) = self.objects[o as usize].fields.get(&field) {
            return n;
        }
        let n = self.node();
        self.objects[o as usize].fields.insert(field, n);
        let any = self.any_of(o);
        self.edge(n, any);
        n
    }

    fn apply(&mut self, constraint: &Constraint, o: Obj) {
        match constraint {
            Constraint::Load(field, dst) => {
                if o == UNKNOWN {
                    self.add(*dst, UNKNOWN);
                    return;
                }
                match field {
                    Some(f) => {
                        let (field, elem) = (self.field_of(o, *f), self.elem_of(o));
                        self.edge(field, *dst);
                        self.edge(elem, *dst);
                    }
                    None => {
                        let any = self.any_of(o);
                        self.edge(any, *dst);
                    }
                }
            }
            Constraint::Store(field, src) => {
                if o == UNKNOWN {
                    let escape = self.escape;
                    self.edge(*src, escape);
                    return;
                }
                let into = match field {
                    Some(f) => self.field_of(o, *f),
                    None => self.elem_of(o),
                };
                self.edge(*src, into);
            }
            Constraint::Call(args, dst) => {
                if o == UNKNOWN {
                    let escape = self.escape;
                    for &a in args.iter() {
                        self.edge(a, escape);
                    }
                    self.add(*dst, UNKNOWN);
                    return;
                }
                let Some(mut function) = self.objects[o as usize].function else { return };
                // A call with arguments left out runs the adapter which fills them in.
                if let Some((required, adapters)) = self.adapters.get(&function) {
                    if let Some(&adapter) = args.len().checked_sub(*required).and_then(|i| adapters.get(i)) {
                        function = adapter;
                        self.instance(function, 0, 0);
                    }
                }
                let instance = self.instance_of[&(function, 0)];
                self.instances[instance].called = true;
                let f = self.functions[function].1;
                let skip = usize::from(f.is_closure && !f.params.is_empty());
                if skip == 1 {
                    let env = self.temp(instance, f.params[0].0);
                    self.add(env, o);
                }
                for (i, (param, _)) in f.params.iter().skip(skip).enumerate() {
                    let p = self.temp(instance, *param);
                    match args.get(i) {
                        Some(&a) => self.edge(a, p),
                        None => self.add(p, UNKNOWN),
                    }
                }
                let ret = self.instances[instance].ret;
                self.edge(ret, *dst);
            }
            Constraint::Escape => {
                if o == UNKNOWN {
                    return;
                }
                let escape = self.escape;
                let (any, elem) = (self.any_of(o), self.elem_of(o));
                self.edge(any, escape);
                self.add(elem, UNKNOWN);
                let Some(function) = self.objects[o as usize].function else { return };
                let mut run = vec![function];
                run.extend(self.adapters.get(&function).into_iter().flat_map(|(_, a)| a.iter().copied()));
                for function in run {
                    let instance = self.instance(function, 0, 0);
                    self.instances[instance].called = true;
                    let f = self.functions[function].1;
                    let skip = usize::from(f.is_closure && !f.params.is_empty());
                    if skip == 1 {
                        let env = self.temp(instance, f.params[0].0);
                        self.add(env, o);
                    }
                    for (param, _) in f.params.iter().skip(skip) {
                        let p = self.temp(instance, *param);
                        self.add(p, UNKNOWN);
                    }
                    let ret = self.instances[instance].ret;
                    self.edge(ret, escape);
                }
            }
            Constraint::Freeze => {
                if o == UNKNOWN {
                    return;
                }
                let freeze = self.freeze;
                let any = self.any_of(o);
                self.edge(any, freeze);
            }
        }
    }

    fn solve(&mut self) {
        while let Some(node) = self.queue.pop_front() {
            let n = node as usize;
            let new = std::mem::take(&mut self.delta[n]);
            let to: Vec<Node> = self.edges[n].iter().copied().collect();
            for t in to {
                for &o in &new {
                    self.add(t, o);
                }
            }
            let mut i = 0;
            while i < self.constraints[n].len() {
                let constraint = self.constraints[n][i].clone();
                for &o in &new {
                    self.apply(&constraint, o);
                }
                i += 1;
            }
        }
    }

    fn temp(&mut self, instance: usize, t: Temp) -> Node {
        let i = t.0 as usize;
        if self.instances[instance].temps.len() <= i {
            self.instances[instance].temps.resize(i + 1, u32::MAX);
        }
        if self.instances[instance].temps[i] == u32::MAX {
            let n = self.node();
            self.instances[instance].temps[i] = n;
        }
        self.instances[instance].temps[i]
    }

    fn instance(&mut self, function: usize, context: u32, depth: u32) -> usize {
        if let Some(&i) = self.instance_of.get(&(function, context)) {
            return i;
        }
        let ret = self.node();
        self.instances.push(Instance { function, temps: Vec::new(), ret, called: false, context, depth });
        let i = self.instances.len() - 1;
        self.instance_of.insert((function, context), i);
        self.pending.push(i);
        i
    }

    /// The instance a call at `site` of the instance `caller` runs `function` as.
    fn called(&mut self, caller: usize, site: (usize, usize), function: usize) -> usize {
        let (context, depth, from) = {
            let c = &self.instances[caller];
            (c.context, c.depth, c.function)
        };
        let instance = if self.size[function] > CLONE_SIZE || depth >= CLONE_DEPTH || function == from {
            self.instance(function, 0, 0)
        } else {
            let next = self.contexts.len() as u32 + 1;
            let context = *self.contexts.entry((context, from, site.0, site.1)).or_insert(next);
            self.instance(function, context, depth + 1)
        };
        self.instances[instance].called = true;
        instance
    }

    fn global(&mut self, module: usize, slot: usize) -> Node {
        if let Some(&n) = self.globals.get(&(module, slot)) {
            return n;
        }
        let n = self.node();
        self.globals.insert((module, slot), n);
        n
    }

    /// A new object in `dst`.
    fn make(&mut self, dst: Node) -> Obj {
        let o = self.object();
        self.add(dst, o);
        o
    }

    /// A new value in `dst` which may hold more of its own kind, as parsed data does.
    fn make_tree(&mut self, dst: Node) -> Obj {
        let o = self.make(dst);
        let elem = self.elem_of(o);
        self.add(elem, o);
        o
    }

    fn load(&mut self, base: Node, field: Option<u32>, dst: Node) {
        self.loads.push((base, dst));
        self.constrain(base, Constraint::Load(field, dst));
    }

    fn store(&mut self, base: Node, field: Option<u32>, src: Node) {
        self.constrain(base, Constraint::Store(field, src));
    }

    /// A new list in `dst` holding what each of `from` holds.
    fn derived(&mut self, dst: Node, from: &[Node]) -> Obj {
        let o = self.make(dst);
        let elem = self.elem_of(o);
        for &f in from {
            self.load(f, None, elem);
        }
        o
    }

    /// Hand `args` to code the analysis does not see, whose result `dst` may be anything.
    fn unknown(&mut self, args: &[Node], dst: Node) {
        let escape = self.escape;
        for &a in args {
            self.edge(a, escape);
        }
        self.add(dst, UNKNOWN);
    }

    fn intrinsic(&mut self, intrinsic: &Intrinsic, args: &[Node], dst: Node) {
        use Intrinsic::*;
        match intrinsic {
            // Scalars and strings, from arguments which are only read.
            Print | ToString | Length | StringConcat | StringBuildN | StringLength | StringEq | StringRelease
            | ArrayRelease | ArrayLength | FlatArrayIsPacked(_) | ArrayIsRecords | ArrayHoldsRecordPointers
            | CheckIndex | FlatArrayGetChecked(_) | FlatArrayGet(_) | ObjectHas | ObjectEq | BoxNull | BoxBool
            | BoxInt32 | BoxInt64 | BoxFloat64 | GetTag | UnboxInt32 | UnboxInt64 | UnboxFloat64 | UnboxBool
            | TaggedToString | IntToString | FloatToString | BoolToString | NullToString | Panic | Exit
            | ValueKey | ToJson | SealedDesc { .. } | ListInsertIndex | FlatArraySetLen | MarkCallCopy { .. } => {}
            // The value itself, or a conversion of it.
            BoxStr | BoxObject | BoxArray | BoxFunction | UnboxPtr | ReturnRecord | BoxSum | Retag(_)
            | RetagList(_) | Narrow { .. } | ConvertContainer { .. } | CheckShape { .. } | JsonUnhold => {
                for &a in args {
                    self.edge(a, dst);
                }
            }
            ArrayAlloc | FlatArrayAlloc(_) | ObjectAlloc | Alloc | ArrayAllocate | Keys => {
                self.make(dst);
            }
            ArrayAllocateFilled => {
                let o = self.make(dst);
                let elem = self.elem_of(o);
                if let Some(&fill) = args.get(1) {
                    self.edge(fill, elem);
                }
            }
            Push | ArrayPush | FlatArrayPush(_) | FlatArrayWrite(_) | ArraySetDyn | ObjectSet | ObjectSetDyn => {
                if let (Some(&into), Some(&value)) = (args.first(), args.last()) {
                    self.store(into, None, value);
                    self.edge(into, dst);
                }
            }
            ArrayGet | ObjectGet | ListRemoveAt | ListMoveLast => {
                if let Some(&from) = args.first() {
                    self.load(from, None, dst);
                }
            }
            ListCopy | ListReversed => {
                self.derived(dst, &args[..args.len().min(1)]);
            }
            // A view is of its source's elements, and takes no write.
            ListView { .. } => {
                if let Some(&from) = args.first() {
                    self.derived(dst, &[from]);
                    self.edge(from, dst);
                }
            }
            ListJoined { .. } => {
                let lists: Vec<Node> = [0, 3].iter().filter_map(|&i| args.get(i).copied()).collect();
                self.derived(dst, &lists);
            }
            // May hand back the list it was given, when nothing else holds it.
            Concat | ArrayConcat | ArrayAppend | ArrayPrepend | MapOmit | ShallowClone => {
                let o = self.derived(dst, args);
                let elem = self.elem_of(o);
                if let (ArrayAppend | ArrayPrepend, Some(&value)) = (intrinsic, args.get(1)) {
                    self.edge(value, elem);
                }
                if !matches!(intrinsic, ShallowClone) {
                    if let Some(&first) = args.first() {
                        self.edge(first, dst);
                    }
                }
            }
            ListWindows => {
                let o = self.make(dst);
                let elem = self.elem_of(o);
                self.derived(elem, &args[..args.len().min(1)]);
            }
            DeepClone => {
                self.make_tree(dst);
                for &a in args {
                    self.edge(a, dst);
                }
            }
            Freeze => {
                if let Some(&value) = args.first() {
                    let freeze = self.freeze;
                    self.edge(value, freeze);
                    self.edge(value, dst);
                }
            }
            FromJson { .. } | JsonHold { .. } => {
                let o = self.make_tree(dst);
                let elem = self.elem_of(o);
                for &a in args {
                    self.edge(a, elem);
                    self.edge(a, dst);
                }
            }
            _ => self.unknown(args, dst),
        }
    }

    fn instruction(&mut self, instance: usize, at: (usize, usize), instruction: &Instruction) {
        let function = self.instances[instance].function;
        let module = self.functions[function].0;
        macro_rules! t {
            ($t:expr) => {
                self.temp(instance, *$t)
            };
        }
        match instruction {
            Instruction::Const { .. }
            | Instruction::Unary { .. }
            | Instruction::PrefetchElem { .. }
            | Instruction::RangeInBounds { .. }
            | Instruction::PrefetchChain { .. }
            | Instruction::ArrayLenCheck { .. }
            | Instruction::FreeCell { .. }
            | Instruction::Retain { .. }
            | Instruction::Release { .. }
            | Instruction::FreeBoxShell { .. }
            | Instruction::FreeBoxShellIfDistinct { .. }
            | Instruction::ReleaseIfDistinct { .. }
            | Instruction::ReleaseRawIfDistinct { .. }
            | Instruction::IsType { .. }
            | Instruction::SumTagEq { .. }
            | Instruction::HasPattern { .. }
            | Instruction::MatchesSchema { .. }
            | Instruction::Panic { .. }
            | Instruction::DebugDeclare { .. } => {}
            // Scalars and strings, except that two lists joined by `+` make a third.
            Instruction::Binary { ty, .. } if ty.is_flat_scalar() || matches!(ty, Type::Bool | Type::Str | Type::Null) => {}
            Instruction::Binary { dst, lhs, rhs, .. } => {
                let (d, l, r) = (t!(dst), t!(lhs), t!(rhs));
                let o = self.make(d);
                let elem = self.elem_of(o);
                self.load(l, None, elem);
                self.load(r, None, elem);
                // Two lists joined may give back the first.
                self.edge(l, d);
            }
            Instruction::Copy { dst, src }
            | Instruction::Coerce { dst, src, .. }
            | Instruction::CloneBox { dst, src, .. }
            | Instruction::Box { dst, val: src, .. }
            | Instruction::Unbox { dst, val: src, .. }
            | Instruction::Bind { dst, src, .. }
            | Instruction::CopyOut { dst, src, .. }
            | Instruction::CopyInto { dest: dst, src, .. } => {
                let (s, d) = (t!(src), t!(dst));
                self.edge(s, d);
            }
            Instruction::Phi { dst, incomings, .. } => {
                let d = t!(dst);
                for (incoming, _) in incomings {
                    let s = t!(incoming);
                    self.edge(s, d);
                }
            }
            Instruction::Call { dst, callee, args, .. } => {
                let d = t!(dst);
                let args: Vec<Node> = args.iter().map(|a| t!(a)).collect();
                let targets: Vec<usize> = match callee {
                    CallTarget::Direct(id) => self.by_id.get(&(module, *id)).map(|&f| vec![f]).unwrap_or_default(),
                    CallTarget::Named(name) => self.by_name.get(name.as_str()).cloned().unwrap_or_default(),
                    CallTarget::Indirect(callee) => {
                        let c = t!(callee);
                        self.constrain(c, Constraint::Call(args.into(), d));
                        return;
                    }
                };
                if targets.is_empty() {
                    match callee {
                        CallTarget::Named(name) => self.runtime(name, &args, d),
                        _ => self.unknown(&args, d),
                    }
                    return;
                }
                // The name is a foreign symbol's too, so the call may be of that.
                if matches!(callee, CallTarget::Named(name) if self.foreign.contains(name.as_str())) {
                    self.unknown(&args, d);
                }
                for target in targets {
                    let callee = self.called(instance, at, target);
                    let f = self.functions[target].1;
                    // A direct call of a closure passes its env as the first argument.
                    let params = if args.len() == f.params.len() { &f.params[..] } else { f.user_params() };
                    for (i, (param, _)) in params.iter().enumerate() {
                        let p = self.temp(callee, *param);
                        match args.get(i) {
                            Some(&a) => self.edge(a, p),
                            None => self.add(p, UNKNOWN),
                        }
                    }
                    let ret = self.instances[callee].ret;
                    self.edge(ret, d);
                }
            }
            Instruction::CallIntrinsic { dst, intrinsic, args, .. } => {
                let d = t!(dst);
                let args: Vec<Node> = args.iter().map(|a| t!(a)).collect();
                self.intrinsic(intrinsic, &args, d);
            }
            Instruction::MakeClosure { dst, func, captures, .. } => {
                let d = t!(dst);
                let o = self.make(d);
                if let Some(&target) = self.by_id.get(&(module, *func)) {
                    self.objects[o as usize].function = Some(target);
                    self.instance(target, 0, 0);
                } else {
                    let elem = self.elem_of(o);
                    self.add(elem, UNKNOWN);
                }
                for (i, capture) in captures.iter().enumerate() {
                    let c = t!(capture);
                    let name = self.name(&format!("\0{i}"));
                    let field = self.field_of(o, name);
                    self.edge(c, field);
                }
            }
            Instruction::MakeNamedClosure { dst, sym, .. } => {
                let d = t!(dst);
                if self.foreign.contains(sym.as_str()) {
                    self.add(d, UNKNOWN);
                }
                match self.by_name.get(sym.as_str()).cloned() {
                    Some(targets) => {
                        for target in targets {
                            let o = self.make(d);
                            self.objects[o as usize].function = Some(target);
                            self.instance(target, 0, 0);
                        }
                    }
                    None => self.add(d, UNKNOWN),
                }
            }
            Instruction::MakeObject { dst, fields, spreads, computed_fields, .. } => {
                let d = t!(dst);
                let o = self.make(d);
                for (field, value) in fields {
                    let v = t!(value);
                    let name = self.name(field);
                    let into = self.field_of(o, name);
                    self.edge(v, into);
                }
                let elem = self.elem_of(o);
                for spread in spreads {
                    let s = t!(spread);
                    self.load(s, None, elem);
                }
                for (key, value) in computed_fields {
                    let (k, v) = (t!(key), t!(value));
                    self.edge(k, elem);
                    self.edge(v, elem);
                }
            }
            Instruction::MakeArray { dst, elements, spreads, .. } => {
                let d = t!(dst);
                let o = self.make(d);
                let elem = self.elem_of(o);
                for element in elements {
                    let e = t!(element);
                    self.edge(e, elem);
                }
                for (_, spread) in spreads {
                    let s = t!(spread);
                    self.load(s, None, elem);
                }
            }
            Instruction::Index { dst, object, .. } => {
                let (o, d) = (t!(object), t!(dst));
                self.load(o, None, d);
            }
            Instruction::IndexSet { object, key, value, .. } => {
                let (o, k, v) = (t!(object), t!(key), t!(value));
                self.store(o, None, v);
                self.store(o, None, k);
            }
            Instruction::FieldGet { dst, object, field, .. } => {
                let (o, d) = (t!(object), t!(dst));
                let name = self.name(field);
                self.load(o, Some(name), d);
            }
            Instruction::FieldSet { object, field, value, .. } => {
                let (o, v) = (t!(object), t!(value));
                let name = self.name(field);
                self.store(o, Some(name), v);
            }
            Instruction::SealedElemBase { dst, array, .. } => {
                let (a, d) = (t!(array), t!(dst));
                self.load(a, None, d);
            }
            Instruction::SealedArrayFieldGet { dst, array, field, .. }
            | Instruction::BoxedArrayFieldGet { dst, array, field, .. } => {
                let (a, d) = (t!(array), t!(dst));
                let element = self.node();
                self.load(a, None, element);
                let name = self.name(field);
                self.load(element, Some(name), d);
            }
            Instruction::EnvCapture { dst, env, index, .. } => {
                let (e, d) = (t!(env), t!(dst));
                let name = self.name(&format!("\0{index}"));
                self.load(e, Some(name), d);
            }
            Instruction::ObjectRest { dst, src, .. } => {
                let (s, d) = (t!(src), t!(dst));
                self.derived(d, &[s]);
            }
            Instruction::GlobalValSet { slot, value, .. } => {
                let v = t!(value);
                let g = self.global(module, *slot);
                self.set_globals.insert((module, *slot));
                self.edge(v, g);
            }
            Instruction::GlobalValGet { dst, slot, .. } => {
                let d = t!(dst);
                let g = self.global(module, *slot);
                self.edge(g, d);
            }
            // A cell is an object whose one element is what it holds.
            Instruction::MakeCell { dst, init, .. } => {
                let (d, i) = (t!(dst), t!(init));
                let o = self.make(d);
                let elem = self.elem_of(o);
                self.edge(i, elem);
            }
            Instruction::CellGet { dst, cell, .. } => {
                let (c, d) = (t!(cell), t!(dst));
                self.load(c, None, d);
            }
            Instruction::CellSet { cell, value, .. } => {
                let (c, v) = (t!(cell), t!(value));
                self.store(c, None, v);
            }
        }
    }

    /// A call of a runtime routine by name.
    fn runtime(&mut self, name: &str, args: &[Node], dst: Node) {
        match name {
            // Each does what the code beside it does: the loop of pushes, and the converted `concat`.
            "lin_list_append_range" | "lin_record_list_concat" => {}
            "lin_array_fix_length" | "lin_type_fault" | "lin_iterable_length" | "lin_map_raw_len" => {
                for &a in args {
                    self.edge(a, dst);
                }
            }
            _ => self.unknown(args, dst),
        }
    }

    fn generate(&mut self) {
        while let Some(instance) = self.pending.pop() {
            let function = self.instances[instance].function;
            let f = self.functions[function].1;
            for (b, block) in f.blocks.iter().enumerate() {
                for (i, instruction) in block.instructions.iter().enumerate() {
                    self.instruction(instance, (b, i), instruction);
                }
                match &block.terminator {
                    Terminator::Return(Some(t)) => {
                        let t = self.temp(instance, *t);
                        let ret = self.instances[instance].ret;
                        self.edge(t, ret);
                    }
                    Terminator::TailCall { args, .. } => {
                        let skip = if args.len() == f.params.len() { 0 } else { f.params.len() - f.user_params().len() };
                        for (a, (param, _)) in args.iter().zip(f.params.iter().skip(skip)) {
                            let (a, p) = (self.temp(instance, *a), self.temp(instance, *param));
                            self.edge(a, p);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Fill in [`LinFunction::never_frozen`] for every function of the program.
pub fn mark_never_frozen(modules: &mut [&mut LinModule]) {
    let found = {
        let shared: Vec<&LinModule> = modules.iter().map(|m| &**m).collect();
        analyse(&shared)
    };
    let mut found = found.into_iter();
    for function in modules.iter_mut().flat_map(|m| &mut m.functions) {
        function.never_frozen = found.next().unwrap_or_default();
    }
}

/// The temps of each function, in module then function order, which never hold a frozen value.
fn analyse(modules: &[&LinModule]) -> Vec<HashSet<Temp>> {
    let functions: Vec<(usize, &LinFunction)> =
        modules.iter().enumerate().flat_map(|(m, module)| module.functions.iter().map(move |f| (m, f))).collect();
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut by_id = HashMap::new();
    let mut referenced: HashSet<usize> = HashSet::new();
    for (i, (m, f)) in functions.iter().enumerate() {
        if let Some(name) = &f.name {
            by_name.entry(name.as_str()).or_default().push(i);
        }
        by_id.insert((*m, f.id), i);
    }
    for (m, f) in &functions {
        for instruction in f.blocks.iter().flat_map(|b| &b.instructions) {
            match instruction {
                Instruction::Call { callee: CallTarget::Direct(id), .. } | Instruction::MakeClosure { func: id, .. } => {
                    referenced.extend(by_id.get(&(*m, *id)));
                }
                Instruction::Call { callee: CallTarget::Named(name), .. }
                | Instruction::MakeNamedClosure { sym: name, .. } => {
                    referenced.extend(by_name.get(name.as_str()).into_iter().flatten());
                }
                _ => {}
            }
        }
    }
    let mut adapters: HashMap<usize, (usize, Vec<usize>)> = HashMap::new();
    for (m, module) in modules.iter().enumerate() {
        for (id, descriptor) in &module.default_descriptors {
            let Some(&function) = by_id.get(&(m, *id)) else { continue };
            let entries = descriptor.entries.iter().filter_map(|e| by_id.get(&(m, *e)).copied());
            adapters.insert(function, (descriptor.required, entries.collect()));
        }
    }
    let adapting: HashSet<usize> =
        adapters.iter().flat_map(|(&f, (_, a))| a.iter().copied().filter(move |&a| a != f)).collect();
    let size = functions.iter().map(|(_, f)| f.blocks.iter().map(|b| b.instructions.len()).sum()).collect();
    let mut flow = Flow {
        functions,
        by_name,
        by_id,
        foreign: modules.iter().flat_map(|m| m.foreign_symbols.iter().map(String::as_str)).collect(),
        size,
        sets: Vec::new(),
        delta: Vec::new(),
        edges: Vec::new(),
        constraints: Vec::new(),
        queue: VecDeque::new(),
        objects: Vec::new(),
        names: HashMap::new(),
        globals: HashMap::new(),
        set_globals: HashSet::new(),
        loads: Vec::new(),
        instances: Vec::new(),
        instance_of: HashMap::new(),
        contexts: HashMap::new(),
        pending: Vec::new(),
        escape: 0,
        freeze: 0,
        adapters,
    };
    let unknown = flow.object();
    let held = flow.node();
    flow.add(held, unknown);
    flow.escape = flow.node();
    flow.freeze = flow.node();
    let (escape, freeze) = (flow.escape, flow.freeze);
    flow.constrain(escape, Constraint::Escape);
    flow.constrain(freeze, Constraint::Freeze);

    // A function nothing in the program names is called by the runtime, or not at all.
    let mut roots: Vec<usize> = (0..flow.functions.len()).filter(|f| !referenced.contains(f)).collect();
    roots.retain(|f| !adapting.contains(f));
    loop {
        for function in std::mem::take(&mut roots) {
            let instance = flow.instance(function, 0, 0);
            flow.instances[instance].called = true;
            let f = flow.functions[function].1;
            for (param, _) in &f.params {
                let p = flow.temp(instance, *param);
                flow.add(p, UNKNOWN);
            }
            let ret = flow.instances[instance].ret;
            flow.edge(ret, escape);
        }
        flow.generate();
        let analysed: HashSet<usize> = flow.instances.iter().map(|i| i.function).collect();
        roots = (0..flow.functions.len()).filter(|f| !analysed.contains(f) && !adapting.contains(f)).collect();
        if roots.is_empty() {
            break;
        }
    }
    let unset: Vec<Node> = flow.globals.iter().filter(|(g, _)| !flow.set_globals.contains(g)).map(|(_, &n)| n).collect();
    for node in unset {
        flow.add(node, UNKNOWN);
    }
    loop {
        flow.solve();
        // A call found while solving may reach an adapter not yet analysed.
        if !flow.pending.is_empty() {
            flow.generate();
            continue;
        }
        let empty: Vec<Node> = flow
            .loads
            .iter()
            .filter(|(base, dst)| flow.sets[*base as usize].is_empty() && !flow.sets[*dst as usize].contains(&UNKNOWN))
            .map(|&(_, dst)| dst)
            .collect();
        if empty.is_empty() {
            break;
        }
        for dst in empty {
            flow.add(dst, UNKNOWN);
        }
    }

    let mut frozen: HashSet<Obj> = flow.sets[freeze as usize].clone();
    frozen.extend(flow.sets[escape as usize].iter().copied());
    frozen.insert(UNKNOWN);
    let mut safe: Vec<Option<HashSet<Temp>>> = flow.functions.iter().map(|_| None).collect();
    for instance in flow.instances.iter().filter(|i| i.called) {
        let here: HashSet<Temp> = instance
            .temps
            .iter()
            .enumerate()
            .filter(|(_, &node)| {
                node != u32::MAX && !flow.sets[node as usize].is_empty() && flow.sets[node as usize].is_disjoint(&frozen)
            })
            .map(|(t, _)| Temp(t as u32))
            .collect();
        match &mut safe[instance.function] {
            Some(all) => all.retain(|t| here.contains(t)),
            none => *none = Some(here),
        }
    }
    safe.into_iter().map(Option::unwrap_or_default).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rc_exact::tests::func;

    fn module(functions: Vec<LinFunction>, foreign: &[&str]) -> LinModule {
        LinModule {
            functions,
            global_fn_slots: Default::default(),
            intrinsics: Default::default(),
            default_descriptors: Default::default(),
            heap_facts: None,
            immutable: None,
            imported: false,
            initialises: Default::default(),
            reading_params: Default::default(),
            foreign_symbols: foreign.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn list() -> Type {
        Type::Array(Box::new(Type::Int32))
    }

    fn function(id: u32, name: &str, params: usize, instructions: Vec<Instruction>, ret: Option<Temp>) -> LinFunction {
        let params = (0..params as u32).map(|i| (Temp(i), list())).collect();
        let blocks = vec![BasicBlock {
            id: BlockId(0),
            label: None,
            instructions,
            terminator: Terminator::Return(ret),
            span: None,
            instr_spans: Vec::new(),
        }];
        LinFunction { id: FuncId(id), name: Some(name.to_string()), ..func(blocks, params, Vec::new(), list()) }
    }

    fn new_list(dst: Temp) -> Instruction {
        Instruction::MakeArray { dst, elements: vec![], spreads: vec![], elem_ty: Type::Int32 }
    }

    fn write(object: Temp) -> Instruction {
        Instruction::IndexSet {
            object,
            key: Temp(8),
            value: Temp(9),
            obj_ty: list(),
            key_ty: Type::Int32,
            val_ty: Type::Int32,
            nonneg: false,
            proven_inbounds: false,
        }
    }

    /// Whether the list handed to a call of `twin`, and the list it returns, are written without a
    /// check, where one module has a Lin function `twin` and the calling one declares `foreign`.
    fn unchecked(foreign: &[&str], as_value: bool) -> (bool, bool) {
        // Keeps its argument to itself and returns a list of its own.
        let mut lin = module(vec![function(0, "twin", 1, vec![new_list(Temp(1))], Some(Temp(1)))], &[]);
        let (handed, returned, value) = (Temp(0), Temp(1), Temp(2));
        let mut body = vec![new_list(handed)];
        let callee = if as_value {
            body.push(Instruction::MakeNamedClosure { dst: value, sym: "twin".into(), ty: list(), thread_bound: false });
            CallTarget::Indirect(value)
        } else {
            CallTarget::Named("twin".into())
        };
        body.push(Instruction::Call { dst: returned, callee, args: vec![handed], ret_ty: list() });
        body.extend([write(handed), write(returned)]);
        let mut main = module(vec![function(0, "main", 0, body, None)], foreign);
        mark_never_frozen(&mut [&mut lin, &mut main]);
        let free = &main.functions[0].never_frozen;
        (free.contains(&handed), free.contains(&returned))
    }

    #[test]
    fn a_call_which_may_be_foreign_keeps_the_checks() {
        for as_value in [false, true] {
            assert_eq!(unchecked(&[], as_value), (true, true), "{as_value}");
            assert_eq!(unchecked(&["twin"], as_value), (false, false), "{as_value}");
        }
    }
}
