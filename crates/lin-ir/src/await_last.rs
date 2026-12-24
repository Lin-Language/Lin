//! An await whose promise is released by the next instruction becomes `AwaitLast`, which lets the
//! runtime hand the value over instead of copying it. The release right after is what makes this
//! sound: when the runtime finds this to be the only reference, the promise is gone before anything
//! else could await it.
//!
//! The await is usually a call to a specialisation of `std/async`'s `await`, recognised by its body.

use crate::ir::*;
use lin_check::types::Type;
use std::collections::HashMap;

pub fn run(module: &mut LinModule) {
    let wrappers: HashMap<FuncId, Type> = module.functions.iter().filter_map(wrapper_ret).collect();
    for func in &mut module.functions {
        for block in &mut func.blocks {
            for i in 1..block.instructions.len() {
                let Instruction::Release { val, .. } = block.instructions[i] else { continue };
                let await_last = |dst, ret_ty| Instruction::CallIntrinsic {
                    dst,
                    intrinsic: Intrinsic::AwaitLast,
                    args: vec![val],
                    ret_ty,
                };
                let replaced = match &block.instructions[i - 1] {
                    Instruction::CallIntrinsic { dst, intrinsic: Intrinsic::Await, args, ret_ty }
                        if args[..] == [val] && *dst != val =>
                    {
                        await_last(*dst, ret_ty.clone())
                    }
                    Instruction::Call { dst, callee: CallTarget::Direct(f), args, ret_ty }
                        if args[..] == [val] && *dst != val && wrappers.get(f) == Some(ret_ty) =>
                    {
                        await_last(*dst, ret_ty.clone())
                    }
                    _ => continue,
                };
                block.instructions[i - 1] = replaced;
            }
        }
    }
}

/// The id and result type of a function that only awaits its one parameter.
fn wrapper_ret(func: &LinFunction) -> Option<(FuncId, Type)> {
    let ([(param, _)], [block]) = (&func.params[..], &func.blocks[..]) else { return None };
    let mut body = block.instructions.iter().filter(|i| !matches!(i, Instruction::DebugDeclare { .. }));
    let (Some(Instruction::CallIntrinsic { dst, intrinsic: Intrinsic::Await, args, ret_ty }), None) = (body.next(), body.next())
    else {
        return None;
    };
    let returned = matches!(block.terminator, Terminator::Return(Some(t)) if t == *dst);
    (args[..] == [*param] && returned).then(|| (func.id, ret_ty.clone()))
}
