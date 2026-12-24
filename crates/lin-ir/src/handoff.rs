//! An `await`, `async`, `request` or `message` whose promise, thunk or message is released by the
//! next instruction becomes its `Last` form, which lets the runtime hand a value to the other thread
//! instead of copying it. The release right after is what makes this sound: when the runtime finds this to be
//! the only reference, the promise or the thunk is gone before anything else could read it.
//!
//! The intrinsic is usually inside a specialisation of a `std/async` function, recognised by its body.

use crate::ir::*;
use std::collections::HashMap;

pub fn run(module: &mut LinModule) {
    let wrappers: HashMap<FuncId, usize> =
        module.functions.iter().enumerate().filter(|(_, f)| is_wrapper(f)).map(|(i, f)| (f.id, i)).collect();
    let mut next = module.functions.iter().map(|f| f.id.0 + 1).max().unwrap_or(0);
    // The wrapper that hands over, made once per specialisation: the caller's call keeps its
    // signature.
    let mut handing: HashMap<FuncId, FuncId> = HashMap::new();
    let mut added: Vec<(usize, FuncId)> = Vec::new();
    for func in &mut module.functions {
        for block in &mut func.blocks {
            for i in 1..block.instructions.len() {
                let Instruction::Release { val, .. } = block.instructions[i] else { continue };
                match &mut block.instructions[i - 1] {
                    Instruction::CallIntrinsic { dst, intrinsic, args, .. } if args.last() == Some(&val) && *dst != val => {
                        if let Some(last) = last_of(intrinsic) {
                            *intrinsic = last;
                        }
                    }
                    Instruction::Call { dst, callee: CallTarget::Direct(f), args, .. } if args.last() == Some(&val) && *dst != val => {
                        let Some(&at) = wrappers.get(f) else { continue };
                        *f = *handing.entry(*f).or_insert_with(|| {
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
            if let Instruction::CallIntrinsic { intrinsic, .. } = instr {
                if let Some(last) = last_of(intrinsic) {
                    *intrinsic = last;
                }
            }
        }
        module.functions.push(copy);
    }
}

/// The form of `intrinsic` for a last argument that is released straight afterwards.
fn last_of(intrinsic: &Intrinsic) -> Option<Intrinsic> {
    match intrinsic {
        Intrinsic::Await => Some(Intrinsic::AwaitLast),
        Intrinsic::Async => Some(Intrinsic::AsyncLast),
        Intrinsic::Request => Some(Intrinsic::RequestLast),
        Intrinsic::Message => Some(Intrinsic::MessageLast),
        _ => None,
    }
}

/// Whether a function only passes its parameters on to one of the intrinsics above.
fn is_wrapper(func: &LinFunction) -> bool {
    let [block] = &func.blocks[..] else { return false };
    let mut body = block.instructions.iter().filter(|i| !matches!(i, Instruction::DebugDeclare { .. }));
    let (Some(Instruction::CallIntrinsic { dst, intrinsic, args, .. }), None) = (body.next(), body.next()) else {
        return false;
    };
    last_of(intrinsic).is_some()
        && !args.is_empty()
        && args.iter().eq(func.params.iter().map(|(p, _)| p))
        && matches!(block.terminator, Terminator::Return(Some(t)) if t == *dst)
}
