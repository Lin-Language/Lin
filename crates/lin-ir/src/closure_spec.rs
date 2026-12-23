//! Specialisation of functions for the lambdas passed to them (PERFORMANCE.md § Callback specialisation).
//!
//! At a direct call whose function-typed argument is a lambda literal, and whose callee only ever calls that
//! parameter (or forwards it to a function that only does), the callee is cloned with the lambda known: each call
//! through the parameter becomes a direct call of the lambda's body, and the values the lambda captured become
//! parameters of the clone. No closure is allocated and LLVM can inline the body into the callee's loop.
//!
//! A captured `var` is passed as its cell pointer, so it stays the one shared variable. A callee that does anything
//! else with the parameter (stores it, returns it, captures it, compares it, passes it to the runtime) is left
//! alone and receives a real closure.
//!
//! Runs on the lowered IR before every ownership pass, which then sees ordinary borrowed parameters.

use std::collections::{BTreeMap, HashMap, HashSet};

use lin_check::types::Type;

use crate::ir::*;
use crate::liveness::{instr_use_def, terminator_uses};

/// Callees with more instructions than this are not cloned.
const CALLEE_INSTRUCTION_CAP: usize = 600;
/// Clones of one callee per module.
const PER_CALLEE_CAP: usize = 8;
/// Clones per module.
const MODULE_CAP: usize = 256;

/// Specialisable functions of already-lowered modules, by symbol: the function first, then every function of
/// its module that it refers to by id.
#[derive(Default)]
pub struct Library {
    functions: HashMap<String, (String, Vec<LinFunction>)>,
}

/// The functions of a module copied from another one, with the path of the module whose source their spans index.
pub type Origins = HashMap<FuncId, String>;

/// Records the functions of `module` (imported from `origin`) that importers may specialise. Only self-contained
/// ones: nothing reachable from them reads a module global or needs a default-argument descriptor.
pub fn export(module: &LinModule, origin: &str, library: &mut Library) {
    if !enabled() {
        return;
    }
    let index: HashMap<FuncId, usize> = module.functions.iter().enumerate().map(|(i, f)| (f.id, i)).collect();
    let mut spec = Specialiser::new(module, library);
    for f in &module.functions {
        let Some(name) = &f.name else { continue };
        if f.is_closure || !(0..f.params.len()).any(|i| spec.call_only(f.id, i)) {
            continue;
        }
        let mut seen: HashSet<FuncId> = HashSet::from([f.id]);
        let mut queue = vec![f.id];
        let mut at = 0;
        let mut ok = true;
        while at < queue.len() && ok {
            let g = &spec.functions[index[&queue[at]]];
            at += 1;
            ok = !module.default_descriptors.contains_key(&g.id);
            for ins in g.blocks.iter().flat_map(|b| &b.instructions) {
                let referred = match ins {
                    Instruction::Call { callee: CallTarget::Direct(id), .. } => Some(*id),
                    Instruction::MakeClosure { func, .. } => Some(*func),
                    Instruction::GlobalValGet { .. } | Instruction::GlobalValSet { .. } => {
                        ok = false;
                        None
                    }
                    _ => None,
                };
                if let Some(id) = referred {
                    ok &= index.contains_key(&id);
                    if ok && seen.insert(id) {
                        queue.push(id);
                    }
                }
            }
        }
        if ok {
            let group: Vec<LinFunction> = queue.iter().map(|id| module.functions[index[id]].clone()).collect();
            spec.exports.push((name.clone(), (origin.to_string(), group)));
        }
    }
    let exports = std::mem::take(&mut spec.exports);
    library.functions.extend(exports);
}

fn enabled() -> bool {
    std::env::var_os("LIN_NO_CLOSURE_SPEC").is_none()
}

/// Specialise the calls of `module` that pass a lambda literal.
/// `prefix` is the module's symbol prefix, which keeps the names of its clones distinct from other modules'.
pub fn run(module: &mut LinModule, library: &Library, prefix: &str) -> Origins {
    if !enabled() {
        return Origins::new();
    }
    let mut spec = Specialiser::new(module, library);
    spec.prefix = prefix.to_string();
    let mut at = 0;
    while at < spec.functions.len() {
        spec.rewrite_lambda_calls(at);
        at += 1;
    }
    spec.drop_unreferenced_lambdas();
    module.functions = std::mem::take(&mut spec.functions);
    spec.origins
}

/// What a specialised parameter position is bound to: the lambda's function.
type Bindings = BTreeMap<usize, FuncId>;

/// A lambda as a plain function: its captured values are the leading parameters.
#[derive(Clone)]
struct Direct {
    id: FuncId,
    /// Type of each captured value, and the content type when it is a `var` cell.
    captures: Vec<(Type, Option<Type>)>,
}

struct Specialiser<'a> {
    functions: Vec<LinFunction>,
    index: HashMap<FuncId, usize>,
    by_name: HashMap<String, FuncId>,
    descriptors: HashSet<FuncId>,
    library: &'a Library,
    imported: HashMap<String, Option<FuncId>>,
    next_id: u32,
    directs: HashMap<FuncId, Direct>,
    clones: HashMap<(FuncId, Vec<(usize, FuncId)>), FuncId>,
    clones_of: HashMap<FuncId, usize>,
    call_only: HashMap<(FuncId, usize), bool>,
    exports: Vec<(String, (String, Vec<LinFunction>))>,
    origins: Origins,
    prefix: String,
}

/// The temps holding parameter `i`'s value: itself and every copy of it.
fn aliases(f: &LinFunction, i: usize) -> HashSet<Temp> {
    let mut set = HashSet::from([f.params[i].0]);
    loop {
        let before = set.len();
        for ins in f.blocks.iter().flat_map(|b| &b.instructions) {
            if let Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } = ins {
                if set.contains(src) {
                    set.insert(*dst);
                }
            }
        }
        if set.len() == before {
            return set;
        }
    }
}

fn definition_counts(f: &LinFunction) -> HashMap<Temp, usize> {
    let mut defs: HashMap<Temp, usize> = f.params.iter().map(|(t, _)| (*t, 1)).collect();
    for ins in f.blocks.iter().flat_map(|b| &b.instructions) {
        for d in instr_use_def(ins).1 {
            *defs.entry(d).or_insert(0) += 1;
        }
    }
    defs
}

fn same_type(a: &Type, b: &Type) -> bool {
    a.erase_lambda_sets() == b.erase_lambda_sets()
}

fn fresh(f: &mut LinFunction, ty: Type) -> Temp {
    let t = Temp(f.temp_count);
    f.temp_count += 1;
    f.temp_types.insert(t, ty);
    t
}

/// Keeps `cell` recognisable as a cell pointer to the passes that find cells by the instructions reading them.
fn mark_cell(f: &mut LinFunction, cell: Temp, content: Type) {
    let reads = f.blocks.iter().flat_map(|b| &b.instructions).any(|i| {
        matches!(i, Instruction::CellGet { cell: c, .. } | Instruction::CellSet { cell: c, .. } if *c == cell)
    });
    if reads {
        return;
    }
    let dst = fresh(f, content.clone());
    let entry = &mut f.blocks[0];
    entry.instructions.insert(0, Instruction::CellGet { dst, cell, ty: content });
    if !entry.instr_spans.is_empty() {
        entry.instr_spans.insert(0, None);
    }
}

fn retain_instructions(block: &mut BasicBlock, mut keep: impl FnMut(&Instruction) -> bool) {
    let spans = std::mem::take(&mut block.instr_spans);
    let mut spans = spans.into_iter();
    let mut kept_spans = Vec::new();
    block.instructions.retain(|i| {
        let span = spans.next().flatten();
        let k = keep(i);
        if k {
            kept_spans.push(span);
        }
        k
    });
    block.instr_spans = kept_spans;
}

impl<'a> Specialiser<'a> {
    fn new(module: &LinModule, library: &'a Library) -> Self {
        let functions = module.functions.clone();
        let index = functions.iter().enumerate().map(|(i, f)| (f.id, i)).collect();
        let by_name = functions.iter().filter_map(|f| f.name.clone().map(|n| (n, f.id))).collect();
        let next_id = functions.iter().map(|f| f.id.0 + 1).max().unwrap_or(0);
        Specialiser {
            functions,
            index,
            by_name,
            descriptors: module.default_descriptors.keys().copied().collect(),
            library,
            imported: HashMap::new(),
            next_id,
            directs: HashMap::new(),
            clones: HashMap::new(),
            clones_of: HashMap::new(),
            call_only: HashMap::new(),
            exports: Vec::new(),
            origins: Origins::new(),
            prefix: String::new(),
        }
    }

    fn get(&self, id: FuncId) -> &LinFunction {
        &self.functions[self.index[&id]]
    }

    fn alloc_id(&mut self) -> FuncId {
        self.next_id += 1;
        FuncId(self.next_id - 1)
    }

    fn push(&mut self, f: LinFunction) {
        self.index.insert(f.id, self.functions.len());
        self.functions.push(f);
    }

    fn inherit_origin(&mut self, from: FuncId, to: FuncId) {
        if let Some(origin) = self.origins.get(&from) {
            self.origins.insert(to, origin.clone());
        }
    }

    /// The function a call target names, copying it in from the library when it belongs to another module.
    fn resolve(&mut self, target: &CallTarget) -> Option<FuncId> {
        match target {
            CallTarget::Direct(id) => self.index.contains_key(id).then_some(*id),
            CallTarget::Named(name) => {
                if let Some(id) = self.by_name.get(name) {
                    return Some(*id);
                }
                if let Some(known) = self.imported.get(name) {
                    return *known;
                }
                let library = self.library;
                let id = library.functions.get(name).map(|(origin, group)| {
                    let ids: HashMap<FuncId, FuncId> = group.iter().map(|f| (f.id, self.alloc_id())).collect();
                    for f in group {
                        let mut f = f.clone();
                        f.id = ids[&f.id];
                        f.name = None;
                        for ins in f.blocks.iter_mut().flat_map(|b| &mut b.instructions) {
                            match ins {
                                Instruction::Call { callee: CallTarget::Direct(id), .. } => *id = ids[id],
                                Instruction::MakeClosure { func, .. } => *func = ids[func],
                                _ => {}
                            }
                        }
                        self.origins.insert(f.id, origin.clone());
                        self.push(f);
                    }
                    ids[&group[0].id]
                });
                self.imported.insert(name.clone(), id);
                id
            }
            CallTarget::Indirect(_) => None,
        }
    }

    /// Whether parameter `i` of `func` is only ever called, here and in every function it is forwarded to.
    fn call_only(&mut self, func: FuncId, i: usize) -> bool {
        if let Some(&known) = self.call_only.get(&(func, i)) {
            return known;
        }
        let mut seen = HashSet::from([(func, i)]);
        let mut queue = vec![(func, i)];
        let mut ok = true;
        while let Some((f, i)) = queue.pop() {
            match self.local_uses(f, i) {
                Some(forwards) => {
                    for next in forwards {
                        match self.call_only.get(&next) {
                            Some(true) => {}
                            Some(false) => ok = false,
                            None => {
                                if seen.insert(next) {
                                    queue.push(next);
                                }
                            }
                        }
                    }
                }
                None => {
                    self.call_only.insert((f, i), false);
                    ok = false;
                }
            }
            if !ok {
                break;
            }
        }
        if ok {
            for pair in seen {
                self.call_only.insert(pair, true);
            }
        } else {
            self.call_only.insert((func, i), false);
        }
        ok
    }

    /// The parameters `func` forwards parameter `i` to, or `None` if it does more with it than call it.
    fn local_uses(&mut self, func: FuncId, i: usize) -> Option<Vec<(FuncId, usize)>> {
        let f = self.get(func);
        if f.is_closure || !matches!(f.params.get(i), Some((_, Type::Function { .. }))) {
            return None;
        }
        if f.blocks.iter().map(|b| b.instructions.len()).sum::<usize>() > CALLEE_INSTRUCTION_CAP {
            return None;
        }
        let set = aliases(f, i);
        let defs = definition_counts(f);
        if set.iter().any(|t| defs.get(t) != Some(&1)) {
            return None;
        }
        let mut calls: Vec<(CallTarget, usize, usize)> = Vec::new();
        for block in &f.blocks {
            for ins in &block.instructions {
                if !instr_use_def(ins).0.iter().any(|t| set.contains(t)) {
                    continue;
                }
                match ins {
                    Instruction::Copy { .. } | Instruction::Bind { .. } => {}
                    Instruction::Call { callee: CallTarget::Indirect(t), args, .. } if set.contains(t) => {
                        if args.iter().any(|a| set.contains(a)) {
                            return None;
                        }
                    }
                    Instruction::Call { callee: CallTarget::Indirect(_), .. } => return None,
                    Instruction::Call { callee, args, .. } => {
                        for (j, a) in args.iter().enumerate() {
                            if set.contains(a) {
                                calls.push((callee.clone(), j, args.len()));
                            }
                        }
                    }
                    _ => return None,
                }
            }
            match &block.terminator {
                // A self tail call must hand the callback back unchanged: a jump cannot change clone.
                Terminator::TailCall { args, .. } => {
                    let unchanged = args.iter().enumerate().all(|(j, a)| set.contains(a) == (j == i));
                    if !unchanged {
                        return None;
                    }
                }
                t => {
                    if terminator_uses(t).iter().any(|t| set.contains(t)) {
                        return None;
                    }
                }
            }
        }
        let mut forwards = Vec::new();
        for (callee, j, arity) in calls {
            let g = self.resolve(&callee)?;
            if self.get(g).params.len() != arity {
                return None;
            }
            forwards.push((g, j));
        }
        Some(forwards)
    }

    /// The lambda `lambda` as a function taking its captures as parameters. `shape` is each capture's type at the
    /// creation site and, for a `var` cell, its content type.
    fn direct(&mut self, lambda: FuncId, shape: &[(Type, Option<Type>)]) -> Option<Direct> {
        if let Some(d) = self.directs.get(&lambda) {
            return Some(d.clone());
        }
        if self.descriptors.contains(&lambda) {
            return None;
        }
        let f = self.get(lambda);
        if !f.is_closure {
            if !shape.is_empty() {
                return None;
            }
            let d = Direct { id: lambda, captures: Vec::new() };
            self.directs.insert(lambda, d.clone());
            return Some(d);
        }
        let env = f.params[0].0;
        let mut loads: Vec<Option<(Temp, Type)>> = vec![None; shape.len()];
        for block in &f.blocks {
            for ins in &block.instructions {
                if let Instruction::EnvCapture { dst, env: e, index, ty } = ins {
                    if *e != env {
                        return None;
                    }
                    let slot = loads.get_mut(*index as usize)?;
                    slot.get_or_insert((*dst, ty.clone()));
                } else if instr_use_def(ins).0.contains(&env) {
                    return None;
                }
            }
            if terminator_uses(&block.terminator).contains(&env) {
                return None;
            }
        }
        for (load, (at_creation, cell)) in loads.iter().zip(shape) {
            if let (Some((_, ty)), None) = (load, cell) {
                if !same_type(ty, at_creation) {
                    return None;
                }
            }
        }

        let mut g = f.clone();
        g.id = self.alloc_id();
        g.name = None;
        g.is_closure = false;
        let mut params = Vec::new();
        let mut captures = Vec::new();
        for (load, (at_creation, cell)) in loads.iter().zip(shape) {
            let (t, ty) = match load {
                Some(l) => l.clone(),
                None => {
                    let ty = if cell.is_some() { Type::TypeVar(u32::MAX) } else { at_creation.clone() };
                    (fresh(&mut g, ty.clone()), ty)
                }
            };
            g.temp_types.insert(t, ty.clone());
            params.push((t, ty.clone()));
            captures.push((ty, cell.clone()));
        }
        for block in &mut g.blocks {
            for ins in &mut block.instructions {
                if let Instruction::EnvCapture { dst, index, .. } = ins {
                    let param = params[*index as usize].0;
                    if *dst != param {
                        *ins = Instruction::Copy { dst: *dst, src: param };
                    }
                }
            }
            retain_instructions(block, |i| !matches!(i, Instruction::EnvCapture { .. }));
            if let Terminator::TailCall { args, .. } = &mut block.terminator {
                let mut all: Vec<Temp> = params.iter().map(|p| p.0).collect();
                all.append(args);
                *args = all;
            }
        }
        g.temp_types.remove(&env);
        g.params = params.iter().cloned().chain(g.params.drain(1..)).collect();
        g.param_conventions = Vec::new();
        for ((t, _), (_, cell)) in params.iter().zip(&captures) {
            if let Some(content) = cell {
                mark_cell(&mut g, *t, content.clone());
            }
        }
        let d = Direct { id: g.id, captures };
        self.inherit_origin(lambda, d.id);
        self.push(g);
        self.directs.insert(lambda, d.clone());
        Some(d)
    }

    /// Whether every call through parameter `i` of `func`, and of the functions it forwards it to, matches the
    /// signature of the lambda, so a direct call passes and returns the representations the lambda expects.
    fn signatures_match(&mut self, func: FuncId, i: usize, lambda: &Direct) -> bool {
        let g = self.get(lambda.id);
        let want: Vec<Type> = g.params[lambda.captures.len()..].iter().map(|p| p.1.clone()).collect();
        let ret = g.ret_ty.clone();
        let mut seen = HashSet::from([(func, i)]);
        let mut queue = vec![(func, i)];
        while let Some((f, i)) = queue.pop() {
            let Some(forwards) = self.local_uses(f, i) else { return false };
            let f = self.get(f);
            let set = aliases(f, i);
            for ins in f.blocks.iter().flat_map(|b| &b.instructions) {
                if let Instruction::Call { callee: CallTarget::Indirect(t), args, ret_ty, .. } = ins {
                    if !set.contains(t) {
                        continue;
                    }
                    let fits = args.len() >= want.len()
                        && want.iter().zip(args).all(|(w, a)| f.temp_types.get(a).is_some_and(|ty| same_type(ty, w)))
                        && same_type(ret_ty, &ret);
                    if !fits {
                        return false;
                    }
                }
            }
            for next in forwards {
                if seen.insert(next) {
                    queue.push(next);
                }
            }
        }
        true
    }

    /// The clone of `func` with the lambdas in `bindings` known. Its parameters are `func`'s without the bound
    /// ones, followed by each lambda's captures in position order.
    /// `capped` bounds what starts a chain of clones; the clones a clone needs to complete it are always made.
    fn clone_of(&mut self, func: FuncId, bindings: &Bindings, capped: bool) -> Option<FuncId> {
        let key = (func, bindings.iter().map(|(i, l)| (*i, *l)).collect::<Vec<_>>());
        if let Some(&id) = self.clones.get(&key) {
            return Some(id);
        }
        if capped && (self.clones.len() >= MODULE_CAP || self.clones_of.get(&func).copied().unwrap_or(0) >= PER_CALLEE_CAP) {
            return None;
        }
        let mut g = self.get(func).clone();
        g.id = self.alloc_id();
        // Named where the original is, so the passes that treat only named functions still do.
        g.name = g.name.map(|n| format!("{}{n}$cl{}", self.prefix, g.id.0));
        g.param_conventions = Vec::new();
        let id = g.id;
        self.clones.insert(key, id);
        *self.clones_of.entry(func).or_insert(0) += 1;

        // Alias temp of a bound parameter -> (lambda, this clone's parameters holding its captures).
        let mut known: HashMap<Temp, (FuncId, Vec<Temp>)> = HashMap::new();
        let mut added: Vec<(Temp, Type)> = Vec::new();
        let mut cells: Vec<(Temp, Type)> = Vec::new();
        for (&i, &lambda) in bindings {
            let d = self.directs[&lambda].clone();
            let mut temps = Vec::new();
            for (ty, cell) in &d.captures {
                let t = fresh(&mut g, ty.clone());
                added.push((t, ty.clone()));
                if let Some(content) = cell {
                    cells.push((t, content.clone()));
                }
                temps.push(t);
            }
            for alias in aliases(&g, i) {
                known.insert(alias, (lambda, temps.clone()));
            }
        }

        for b in 0..g.blocks.len() {
            for n in 0..g.blocks[b].instructions.len() {
                let Instruction::Call { callee, args, .. } = &g.blocks[b].instructions[n] else { continue };
                if let CallTarget::Indirect(t) = callee {
                    let Some((lambda, temps)) = known.get(t) else { continue };
                    let d = &self.directs[lambda];
                    let arity = self.get(d.id).params.len() - d.captures.len();
                    let all: Vec<Temp> = temps.iter().copied().chain(args.iter().copied().take(arity)).collect();
                    let target = d.id;
                    let Instruction::Call { callee, args, .. } = &mut g.blocks[b].instructions[n] else { unreachable!() };
                    *callee = CallTarget::Direct(target);
                    *args = all;
                } else if args.iter().any(|a| known.contains_key(a)) {
                    let callee = callee.clone();
                    let args = args.clone();
                    let next: Bindings =
                        args.iter().enumerate().filter_map(|(j, a)| known.get(a).map(|k| (j, k.0))).collect();
                    let target = self.resolve(&callee).expect("forwarded callee resolves");
                    let target = self.clone_of(target, &next, false).expect("uncapped");
                    let mut all: Vec<Temp> = args.iter().copied().filter(|a| !known.contains_key(a)).collect();
                    for a in &args {
                        if let Some((_, temps)) = known.get(a) {
                            all.extend(temps.iter().copied());
                        }
                    }
                    let Instruction::Call { callee, args, .. } = &mut g.blocks[b].instructions[n] else { unreachable!() };
                    *callee = CallTarget::Direct(target);
                    *args = all;
                }
            }
            if let Terminator::TailCall { args, .. } = &mut g.blocks[b].terminator {
                args.retain(|a| !known.contains_key(a));
                args.extend(added.iter().map(|p| p.0));
            }
        }

        for block in &mut g.blocks {
            retain_instructions(block, |i| match i {
                Instruction::Copy { src, .. } | Instruction::Bind { src, .. } => !known.contains_key(src),
                Instruction::DebugDeclare { temp, .. } => !known.contains_key(temp),
                _ => true,
            });
        }
        let kept: Vec<(Temp, Type)> = g
            .params
            .iter()
            .enumerate()
            .filter(|(i, _)| !bindings.contains_key(i))
            .map(|(_, p)| p.clone())
            .collect();
        g.params = kept.into_iter().chain(added).collect();
        for t in known.keys() {
            g.temp_types.remove(t);
        }
        for (t, content) in cells {
            mark_cell(&mut g, t, content);
        }
        self.inherit_origin(func, id);
        self.push(g);
        Some(id)
    }

    fn rewrite_lambda_calls(&mut self, at: usize) {
        let f = &self.functions[at];
        let defs = definition_counts(f);
        let single = |t: &Temp| defs.get(t) == Some(&1);
        let mut lambdas: HashMap<Temp, (FuncId, Vec<Temp>, (usize, usize))> = HashMap::new();
        let mut cells: HashMap<Temp, Type> = HashMap::new();
        let mut calls = Vec::new();
        for (b, block) in f.blocks.iter().enumerate() {
            for (n, ins) in block.instructions.iter().enumerate() {
                match ins {
                    Instruction::MakeClosure { dst, func, captures, capture_kinds, .. }
                        if single(dst)
                            && captures.iter().all(|c| c != dst && single(c))
                            && !capture_kinds.contains(&CaptureRelease::Move) =>
                    {
                        lambdas.insert(*dst, (*func, captures.clone(), (b, n)));
                    }
                    Instruction::MakeCell { dst, ty, .. } => {
                        cells.insert(*dst, ty.clone());
                    }
                    Instruction::EnvCapture { .. } => {}
                    Instruction::Call { callee: CallTarget::Direct(_) | CallTarget::Named(_), .. } => calls.push((b, n)),
                    _ => {}
                }
            }
        }
        if lambdas.is_empty() {
            return;
        }
        // A cell this function itself received as a capture has no `MakeCell` here.
        let env_cells: HashMap<Temp, Type> = f
            .blocks
            .iter()
            .flat_map(|b| &b.instructions)
            .filter_map(|i| match i {
                Instruction::CellGet { cell, ty, .. } | Instruction::CellSet { cell, ty, .. } => Some((*cell, ty.clone())),
                _ => None,
            })
            .collect();
        for (t, ty) in env_cells {
            cells.entry(t).or_insert(ty);
        }

        let mut changed = false;
        for (b, n) in calls {
            let Instruction::Call { callee, args, .. } = &self.functions[at].blocks[b].instructions[n] else { continue };
            if !args.iter().any(|a| lambdas.contains_key(a)) {
                continue;
            }
            let (callee, args) = (callee.clone(), args.clone());
            let Some(target) = self.resolve(&callee) else { continue };
            if self.get(target).params.len() != args.len() {
                continue;
            }
            let mut bindings = Bindings::new();
            let mut extra = Vec::new();
            for (j, a) in args.iter().enumerate() {
                let Some((lambda, captures, made)) = lambdas.get(a).cloned() else { continue };
                let caller = &self.functions[at];
                let mut shape = Vec::new();
                for (c, kind) in captures.iter().zip(self.capture_kinds(at, made)) {
                    let cell = match kind {
                        CaptureRelease::Cell(_) => match cells.get(c) {
                            Some(ty) => Some(ty.clone()),
                            None => break,
                        },
                        _ => cells.get(c).cloned(),
                    };
                    let Some(ty) = caller.temp_types.get(c) else { break };
                    shape.push((ty.clone(), cell));
                }
                if shape.len() != captures.len() {
                    continue;
                }
                let freed: HashSet<Temp> =
                    captures.iter().zip(&shape).filter(|(_, s)| s.1.is_some()).map(|(c, _)| *c).collect();
                if freed_between(caller, made, (b, n), &freed) || !self.call_only(target, j) {
                    continue;
                }
                let Some(d) = self.direct(lambda, &shape) else { continue };
                if !self.signatures_match(target, j, &d) {
                    continue;
                }
                bindings.insert(j, lambda);
                extra.extend(captures);
            }
            if bindings.is_empty() {
                continue;
            }
            let Some(clone) = self.clone_of(target, &bindings, true) else { continue };
            let all: Vec<Temp> = args
                .iter()
                .enumerate()
                .filter(|(j, _)| !bindings.contains_key(j))
                .map(|(_, a)| *a)
                .chain(extra)
                .collect();
            let Instruction::Call { callee, args, .. } = &mut self.functions[at].blocks[b].instructions[n] else {
                unreachable!()
            };
            *callee = CallTarget::Direct(clone);
            *args = all;
            changed = true;
        }
        if changed {
            drop_unused_closures(&mut self.functions[at], lambdas.keys().copied().collect());
        }
    }

    /// Removes the closure form of each lambda that is now only called directly.
    fn drop_unreferenced_lambdas(&mut self) {
        let referred: HashSet<FuncId> = self
            .functions
            .iter()
            .flat_map(|f| f.blocks.iter().flat_map(|b| &b.instructions))
            .filter_map(|i| match i {
                Instruction::MakeClosure { func, .. } | Instruction::Call { callee: CallTarget::Direct(func), .. } => {
                    Some(*func)
                }
                _ => None,
            })
            .collect();
        let directs = &self.directs;
        self.functions.retain(|f| referred.contains(&f.id) || directs.get(&f.id).is_none_or(|d| d.id == f.id));
    }

    fn capture_kinds(&self, at: usize, (b, n): (usize, usize)) -> Vec<CaptureRelease> {
        match &self.functions[at].blocks[b].instructions[n] {
            Instruction::MakeClosure { capture_kinds, .. } => capture_kinds.clone(),
            _ => Vec::new(),
        }
    }
}

/// Whether some path from the closure's creation frees one of `cells` and then still reaches the call.
fn freed_between(f: &LinFunction, made: (usize, usize), call: (usize, usize), cells: &HashSet<Temp>) -> bool {
    if cells.is_empty() {
        return false;
    }
    let index: HashMap<BlockId, usize> = f.blocks.iter().enumerate().map(|(i, b)| (b.id, i)).collect();
    let successors = |b: usize| -> Vec<usize> {
        match &f.blocks[b].terminator {
            Terminator::Jump(t) => vec![index[t]],
            Terminator::CondJump { then_block, else_block, .. } => vec![index[then_block], index[else_block]],
            Terminator::Switch { cases, default, .. } => {
                cases.iter().map(|c| index[&c.1]).chain([index[default]]).collect()
            }
            Terminator::Return(_) | Terminator::TailCall { .. } | Terminator::Unreachable => Vec::new(),
        }
    };
    let mut seen = HashSet::new();
    let mut stack = vec![(made.0, made.1 + 1, false)];
    while let Some((b, from, mut freed)) = stack.pop() {
        let mut stopped = false;
        for (n, ins) in f.blocks[b].instructions.iter().enumerate().skip(from) {
            if (b, n) == call {
                if freed {
                    return true;
                }
                stopped = true;
                break;
            }
            // Reaching the creation again starts over with a new closure and its own cells.
            if (b, n) == made {
                stopped = true;
                break;
            }
            freed |= matches!(ins, Instruction::FreeCell { cell, .. } if cells.contains(cell));
        }
        if !stopped {
            for s in successors(b) {
                if seen.insert((s, freed)) {
                    stack.push((s, 0, freed));
                }
            }
        }
    }
    false
}

fn drop_unused_closures(f: &mut LinFunction, candidates: HashSet<Temp>) {
    let mut used: HashSet<Temp> = HashSet::new();
    for block in &f.blocks {
        for ins in &block.instructions {
            if !matches!(ins, Instruction::Release { .. }) {
                used.extend(instr_use_def(ins).0);
            }
        }
        used.extend(terminator_uses(&block.terminator));
    }
    let dead: HashSet<Temp> = candidates.into_iter().filter(|t| !used.contains(t)).collect();
    for block in &mut f.blocks {
        retain_instructions(block, |i| match i {
            Instruction::MakeClosure { dst, .. } => !dead.contains(dst),
            Instruction::Release { val, .. } => !dead.contains(val),
            Instruction::DebugDeclare { temp, .. } => !dead.contains(temp),
            _ => true,
        });
    }
    for t in dead {
        f.temp_types.remove(&t);
    }
}
