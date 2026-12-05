//! Return aliasing of Lin functions, and the shell frees it lets the lowerer's guards drop.
//!
//! A caller that boxes a concrete value into a union / `AnyVal` parameter owns the 16-byte shell: the callee
//! only borrows it. The lowerer frees that shell with `FreeBoxShellIfDistinct { val: shell, other: result }`
//! because a callee that returns its borrowed parameter could hand back the very same shell, which the
//! caller then owns as the result. Lin callees already return an OWNED value (a returned union parameter is
//! `CloneBox`ed), so for most callees the guard is dead weight and hides the real convention.
//!
//! This pass computes, per function, whether any `Return` operand may be (an alias of) one of its
//! parameters ([`ret_may_alias_param`]), to a fixpoint over the module's direct calls, and rewrites the
//! guarded free into a plain `FreeBoxShell` when the result is that of a direct call to a function that
//! provably does not. It is the callee-owned-return convention made checkable: an unresolved callee (an
//! import, an indirect call) keeps the guard.

use std::collections::{HashMap, HashSet};

use crate::ir::*;
use crate::ownership_verify::intrinsic_conventions;

/// Per function: may a `Return` operand alias one of its parameters (or the result of a call that may hand
/// one back)? Conservative: anything unknown says yes.
pub fn ret_may_alias_param(module: &LinModule, imported: &HashMap<String, bool>) -> HashMap<FuncId, bool> {
    let by_name: HashMap<&str, FuncId> = module.functions.iter().filter_map(|f| f.name.as_deref().map(|n| (n, f.id))).collect();
    let mut ret: HashMap<FuncId, bool> = module.functions.iter().map(|f| (f.id, false)).collect();
    loop {
        let mut changed = false;
        for f in &module.functions {
            if ret[&f.id] {
                continue;
            }
            if returns_alias(f, &ret, &by_name, imported) {
                ret.insert(f.id, true);
                changed = true;
            }
        }
        if !changed {
            return ret;
        }
    }
}

fn returns_alias(f: &LinFunction, ret: &HashMap<FuncId, bool>, by_name: &HashMap<&str, FuncId>, imported: &HashMap<String, bool>) -> bool {
    let mut set: HashSet<Temp> = f.params.iter().map(|(t, _)| *t).collect();
    loop {
        let before = set.len();
        for i in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
            match i {
                Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } | Instruction::Coerce { dst, src, .. } => {
                    if set.contains(src) {
                        set.insert(*dst);
                    }
                }
                Instruction::Phi { dst, incomings, .. } => {
                    if incomings.iter().any(|(t, _)| set.contains(t)) {
                        set.insert(*dst);
                    }
                }
                Instruction::Call { dst, callee, args, .. } => {
                    let known_fresh = match callee {
                        CallTarget::Direct(g) => !ret.get(g).copied().unwrap_or(true),
                        CallTarget::Named(n) => match by_name.get(n.as_str()) {
                            Some(g) => !ret.get(g).copied().unwrap_or(true),
                            None => imported.get(n.as_str()).is_some_and(|r| !*r),
                        },
                        CallTarget::Indirect(_) => false,
                    };
                    if !known_fresh && args.iter().any(|a| set.contains(a)) {
                        set.insert(*dst);
                    }
                }
                Instruction::CallIntrinsic { dst, intrinsic, args, .. } => {
                    let fresh = intrinsic_conventions(intrinsic).is_some_and(|c| c.ret == Convention::Own);
                    if !fresh && args.iter().any(|a| set.contains(a)) {
                        set.insert(*dst);
                    }
                }
                _ => {}
            }
        }
        if set.len() == before {
            break;
        }
    }
    f.blocks.iter().any(|b| matches!(&b.terminator, Terminator::Return(Some(t)) if set.contains(t)))
}

/// Rewrite `FreeBoxShellIfDistinct { val, other }` to `FreeBoxShell { val }` when `other` is the result of a
/// call that cannot return an alias of its arguments. Returns how many were rewritten.
pub fn resolve_guarded_shell_frees(module: &mut LinModule, imported: &HashMap<String, bool>) -> usize {
    let ret = ret_may_alias_param(module, imported);
    let by_name: HashMap<String, FuncId> = module.functions.iter().filter_map(|f| f.name.clone().map(|n| (n, f.id))).collect();
    let mut n = 0;
    for f in &mut module.functions {
        // temps defined exactly once, by a call to a callee that does not return an argument
        let mut def_count: HashMap<Temp, usize> = HashMap::new();
        let mut owned_result: HashSet<Temp> = HashSet::new();
        for i in f.blocks.iter().flat_map(|b| b.instructions.iter()) {
            for d in crate::liveness::instr_use_def(i).1 {
                *def_count.entry(d).or_insert(0) += 1;
            }
            if let Instruction::Call { dst, callee, .. } = i {
                let fresh = match callee {
                    CallTarget::Direct(g) => ret.get(g).is_some_and(|r| !*r),
                    CallTarget::Named(name) => match by_name.get(name) {
                        Some(g) => ret.get(g).is_some_and(|r| !*r),
                        None => imported.get(name.as_str()).is_some_and(|r| !*r),
                    },
                    CallTarget::Indirect(_) => false,
                };
                if fresh {
                    owned_result.insert(*dst);
                }
            }
        }
        for b in &mut f.blocks {
            for i in &mut b.instructions {
                if let Instruction::FreeBoxShellIfDistinct { val, other } = i {
                    if owned_result.contains(other) && def_count.get(other) == Some(&1) {
                        *i = Instruction::FreeBoxShell { val: *val };
                        n += 1;
                    }
                }
            }
        }
    }
    n
}

/// The exported return-alias facts of a compiled module, by symbol name, for its importers.
pub fn export_ret_alias(module: &LinModule, imported: &HashMap<String, bool>) -> HashMap<String, bool> {
    let ret = ret_may_alias_param(module, imported);
    module.functions.iter().filter_map(|f| f.name.clone().map(|n| (n, ret[&f.id]))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lin_check::types::Type;

    fn func(id: u32, name: &str, params: Vec<(Temp, Type)>, instrs: Vec<Instruction>, term: Terminator, ret: Type) -> LinFunction {
        let mut temp_types: HashMap<Temp, Type> = params.iter().cloned().collect();
        for t in 0..8u32 {
            temp_types.entry(Temp(t)).or_insert_with(|| ret.clone());
        }
        let len = instrs.len();
        LinFunction {
            id: FuncId(id),
            name: Some(name.into()),
            params,
            is_closure: false,
            ret_ty: ret,
            param_conventions: Vec::new(),
            ret_convention: Convention::Own,
            blocks: vec![BasicBlock { id: BlockId(0), label: None, instructions: instrs, terminator: term, span: None, instr_spans: vec![None; len] }],
            temp_types,
            temp_count: 16,
            intrinsic_slots: HashMap::new(),
            repr: Vec::new(),
            coverage_origin: None,
            substr_fuse: HashMap::new(),
            getset_fuse: HashSet::new(),
            rc_inserted: false,
            read_parent: HashMap::new(),
            tco_exact_slots: Vec::new(),
        }
    }

    fn module(functions: Vec<LinFunction>) -> LinModule {
        LinModule { functions, global_fn_slots: HashMap::new(), intrinsics: HashMap::new(), default_descriptors: HashMap::new() }
    }

    fn caller(callee: CallTarget) -> LinFunction {
        let u = Type::TypeVar(u32::MAX);
        func(
            0,
            "caller",
            vec![],
            vec![
                Instruction::Const { dst: Temp(1), val: Const::Int(1, Type::Int32) },
                Instruction::Coerce { dst: Temp(2), src: Temp(1), from_ty: Type::Int32, to_ty: u.clone() },
                Instruction::Call { dst: Temp(3), callee, args: vec![Temp(2)], ret_ty: u.clone() },
                Instruction::FreeBoxShellIfDistinct { val: Temp(2), other: Temp(3) },
            ],
            Terminator::Return(Some(Temp(3))),
            u,
        )
    }

    fn guarded(m: &LinModule) -> usize {
        m.functions[0].blocks[0].instructions.iter().filter(|i| matches!(i, Instruction::FreeBoxShellIfDistinct { .. })).count()
    }

    /// A callee that returns a fresh clone of its union parameter does not hand the caller's shell back; one that
    /// returns the parameter itself, a copy of it, or the result of an unresolved call on it, does.
    #[test]
    fn the_guarded_shell_free_is_dropped_only_for_a_callee_that_returns_an_owned_value() {
        let u = Type::TypeVar(u32::MAX);
        let p = vec![(Temp(0), u.clone())];
        let clone = func(1, "clone", p.clone(), vec![Instruction::CloneBox { dst: Temp(1), src: Temp(0), ty: u.clone() }], Terminator::Return(Some(Temp(1))), u.clone());
        let ident = func(1, "ident", p.clone(), vec![], Terminator::Return(Some(Temp(0))), u.clone());
        let via_copy = func(1, "via_copy", p.clone(), vec![Instruction::Copy { dst: Temp(1), src: Temp(0) }], Terminator::Return(Some(Temp(1))), u.clone());
        let via_ext = func(
            1,
            "via_ext",
            p.clone(),
            vec![Instruction::Call { dst: Temp(1), callee: CallTarget::Named("ext".into()), args: vec![Temp(0)], ret_ty: u.clone() }],
            Terminator::Return(Some(Temp(1))),
            u.clone(),
        );
        for (callee, kept) in [(clone, 0), (ident, 1), (via_copy, 1), (via_ext, 1)] {
            let name = callee.name.clone().unwrap();
            let mut m = module(vec![caller(CallTarget::Direct(FuncId(1))), callee]);
            resolve_guarded_shell_frees(&mut m, &HashMap::new());
            assert_eq!(guarded(&m), kept, "{name}");
        }
        // an import known not to return an argument resolves the guard; an unknown one does not
        let mut m = module(vec![caller(CallTarget::Named("lib_f".into()))]);
        resolve_guarded_shell_frees(&mut m, &HashMap::new());
        assert_eq!(guarded(&m), 1);
        resolve_guarded_shell_frees(&mut m, &HashMap::from([("lib_f".to_string(), false)]));
        assert_eq!(guarded(&m), 0);
    }
}
