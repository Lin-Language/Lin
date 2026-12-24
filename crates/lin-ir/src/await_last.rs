//! An await whose promise is released by the next instruction becomes `AwaitLast`, which lets the
//! runtime hand the value over instead of copying it. The release right after is what makes this
//! sound: when the runtime finds this to be the only reference, the promise is gone before anything
//! else could await it.
//!
//! The await is usually a call to a specialisation of `std/async`'s `await`, recognised by its body.

use crate::ir::*;
use std::collections::HashMap;

pub fn run(module: &mut LinModule) {
    let wrappers: HashMap<FuncId, usize> =
        module.functions.iter().enumerate().filter(|(_, f)| is_wrapper(f)).map(|(i, f)| (f.id, i)).collect();
    let mut next = module.functions.iter().map(|f| f.id.0 + 1).max().unwrap_or(0);
    // The wrapper that takes the value, made once per specialisation: the caller's call keeps its
    // signature.
    let mut taking: HashMap<FuncId, FuncId> = HashMap::new();
    let mut added: Vec<(usize, FuncId)> = Vec::new();
    for func in &mut module.functions {
        for block in &mut func.blocks {
            for i in 1..block.instructions.len() {
                let Instruction::Release { val, .. } = block.instructions[i] else { continue };
                match &mut block.instructions[i - 1] {
                    Instruction::CallIntrinsic { dst, intrinsic: intrinsic @ Intrinsic::Await, args, .. }
                        if args[..] == [val] && *dst != val =>
                    {
                        *intrinsic = Intrinsic::AwaitLast;
                    }
                    Instruction::Call { dst, callee: CallTarget::Direct(f), args, .. } if args[..] == [val] && *dst != val => {
                        let Some(&at) = wrappers.get(f) else { continue };
                        *f = *taking.entry(*f).or_insert_with(|| {
                            added.push((at, FuncId(next)));
                            next += 1;
                            FuncId(next - 1)
                        });
                    }
                    _ => {}
                }
            }
        }
    }
    for (at, id) in added {
        let mut copy = module.functions[at].clone();
        copy.id = id;
        copy.name = copy.name.map(|n| format!("{n}$last"));
        for instr in copy.blocks.iter_mut().flat_map(|b| &mut b.instructions) {
            if let Instruction::CallIntrinsic { intrinsic: intrinsic @ Intrinsic::Await, .. } = instr {
                *intrinsic = Intrinsic::AwaitLast;
            }
        }
        module.functions.push(copy);
    }
}

/// Whether a function only awaits its one parameter.
fn is_wrapper(func: &LinFunction) -> bool {
    let ([(param, _)], [block]) = (&func.params[..], &func.blocks[..]) else { return false };
    let mut body = block.instructions.iter().filter(|i| !matches!(i, Instruction::DebugDeclare { .. }));
    let (Some(Instruction::CallIntrinsic { dst, intrinsic: Intrinsic::Await, args, .. }), None) = (body.next(), body.next())
    else {
        return false;
    };
    args[..] == [*param] && matches!(block.terminator, Terminator::Return(Some(t)) if t == *dst)
}
