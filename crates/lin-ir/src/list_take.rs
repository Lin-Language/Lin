//! A list element read and then removed from the same position is moved out of the list, on the
//! lowered IR before any ownership pass.

use std::collections::HashMap;

use lin_check::types::Type;

use crate::ir::*;

pub fn run(module: &mut LinModule) {
    for func in &mut module.functions {
        run_function(func);
    }
}

#[derive(PartialEq)]
enum Position {
    Constant(i64),
    Held(Temp),
}

fn position(mut t: Temp, defs: &HashMap<Temp, Instruction>) -> Position {
    loop {
        match defs.get(&t) {
            Some(Instruction::Const { val: Const::Int(v, _), .. }) => return Position::Constant(*v),
            Some(Instruction::Copy { src, .. } | Instruction::Coerce { src, from_ty: Type::Int32, to_ty: Type::Int64, .. }) => t = *src,
            _ => return Position::Held(t),
        }
    }
}

fn run_function(func: &mut LinFunction) {
    let defs: HashMap<Temp, Instruction> = func
        .blocks
        .iter()
        .flat_map(|b| &b.instructions)
        .filter(|i| matches!(i, Instruction::Const { .. } | Instruction::Copy { .. } | Instruction::Coerce { .. }))
        .flat_map(|i| crate::liveness::instr_use_def(i).1.into_iter().map(|d| (d, i.clone())))
        .collect();
    for block in &mut func.blocks {
        let mut i = 0;
        while i < block.instructions.len() {
            let Instruction::Call { callee: CallTarget::Named(name), args, .. } = &block.instructions[i] else {
                i += 1;
                continue;
            };
            let [list, index] = args[..] else {
                i += 1;
                continue;
            };
            if name != "lin_array_at" {
                i += 1;
                continue;
            }
            // Nothing between the two may touch the list.
            let removal = block.instructions[i + 1..]
                .iter()
                .position(|n| !matches!(n, Instruction::Const { .. } | Instruction::Coerce { from_ty: Type::Int32, to_ty: Type::Int64, .. } | Instruction::DebugDeclare { .. }))
                .map(|k| i + 1 + k);
            if let Some(j) = removal {
                if let Instruction::CallIntrinsic { dst, intrinsic: Intrinsic::ListRemoveAt, args, .. } = &block.instructions[j] {
                    // The removal's index may be a constant defined after the read.
                    if args[0] == list && position(args[1], &defs) == position(index, &defs) {
                        block.instructions[j] = Instruction::Const { dst: *dst, val: Const::Null };
                        if let Instruction::Call { callee, .. } = &mut block.instructions[i] {
                            *callee = CallTarget::Named("lin_list_take".to_string());
                        }
                    }
                }
            }
            i += 1;
        }
    }
}
