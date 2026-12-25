//! Raw scalar return for closure bodies.
//!
//! The lowerer gives every anonymous or capturing local function the uniform boxed (`TypeVar`) return, so a closure
//! declared `(Int64) => Int64` returns a heap `TaggedVal*` that its typed entry then unboxes and
//! frees. When every return of such a function is a `Coerce` of one plain scalar into the box,
//! and the function is only ever reached through the closure value `MakeClosure` builds (never by a
//! call that names it), the box carries no information:
//! this pass returns the scalar itself and retypes the function, so its typed entry is the body.
//! The boxed wrapper reads the new return type and boxes the scalar on the uniform ABI path.

use std::collections::{HashMap, HashSet};
use crate::ir::*;
use crate::liveness::instr_use_def;
use lin_check::types::Type;

fn is_plain_scalar(t: &Type) -> bool {
    t.is_numeric() || matches!(t, Type::Bool)
}

pub fn run(module: &mut LinModule) {
    if std::env::var("LIN_NO_UNBOX_CLOSURE_RET").is_ok() {
        return;
    }
    let mut pinned: HashSet<FuncId> = HashSet::new();
    pinned.extend(module.global_fn_slots.values().copied());
    for (id, d) in &module.default_descriptors {
        pinned.insert(*id);
        pinned.extend(d.entries.iter().copied());
    }
    let mut made: HashSet<FuncId> = HashSet::new();
    let mut named_calls: HashSet<String> = HashSet::new();
    for f in &module.functions {
        for b in &f.blocks {
            for i in &b.instructions {
                match i {
                    Instruction::Call { callee: CallTarget::Direct(id), .. } => {
                        pinned.insert(*id);
                    }
                    Instruction::Call { callee: CallTarget::Named(name), .. } => {
                        named_calls.insert(name.clone());
                    }
                    Instruction::MakeClosure { func, .. } => {
                        made.insert(*func);
                    }
                    _ => {}
                }
            }
        }
    }
    for f in &mut module.functions {
        // A named function with no environment can be called by its symbol, from this module or another.
        let called_by_name = f.name.as_ref().is_some_and(|n| !f.is_closure || named_calls.contains(n));
        if called_by_name || pinned.contains(&f.id) || !made.contains(&f.id) {
            continue;
        }
        if matches!(f.ret_ty, Type::TypeVar(u32::MAX)) {
            retype(f);
        }
    }
}

fn retype(f: &mut LinFunction) {
    let mut rets: Vec<Temp> = Vec::new();
    for b in &f.blocks {
        match &b.terminator {
            Terminator::Return(Some(t)) => rets.push(*t),
            Terminator::Return(None) | Terminator::TailCall { .. } => return,
            _ => {}
        }
    }
    if rets.is_empty() {
        return;
    }
    let mut defs: HashMap<Temp, (Temp, Type)> = HashMap::new();
    let mut def_count: HashMap<Temp, usize> = HashMap::new();
    let mut use_count: HashMap<Temp, usize> = HashMap::new();
    for b in &f.blocks {
        for i in &b.instructions {
            let (uses, ds) = instr_use_def(i);
            for u in uses {
                *use_count.entry(u).or_default() += 1;
            }
            for d in ds {
                *def_count.entry(d).or_default() += 1;
            }
            if let Instruction::Coerce { dst, src, from_ty, to_ty: Type::TypeVar(u32::MAX) } = i {
                defs.insert(*dst, (*src, from_ty.clone()));
            }
        }
    }
    let mut scalar: Option<Type> = None;
    for t in &rets {
        let Some((_, from)) = defs.get(t) else { return };
        if !is_plain_scalar(from) || def_count.get(t) != Some(&1) || use_count.contains_key(t) {
            return;
        }
        match &scalar {
            None => scalar = Some(from.clone()),
            Some(s) if s == from => {}
            _ => return,
        }
    }
    let Some(scalar) = scalar else { return };
    let ret_set: HashSet<Temp> = rets.iter().copied().collect();
    for b in &mut f.blocks {
        for i in &mut b.instructions {
            if let Instruction::Coerce { dst, src, .. } = i {
                if ret_set.contains(dst) {
                    *i = Instruction::Copy { dst: *dst, src: *src };
                }
            }
        }
    }
    for t in &ret_set {
        f.temp_types.insert(*t, scalar.clone());
        if let Some((src, _)) = defs.get(t) {
            if !f.repr.is_empty() {
                let r = f.repr_of(*src);
                let idx = t.0 as usize;
                if f.repr.len() <= idx {
                    f.repr.resize(idx + 1, crate::repr::Repr::boxed_opaque());
                }
                f.repr[idx] = r;
            }
        }
    }
    f.ret_ty = scalar;
}
