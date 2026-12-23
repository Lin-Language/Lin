//! `T.fromJson(readJson(path))` as one call.
//!
//! When the parsed tree has no other use, the pair becomes `FromJson { from_file: true }`, which
//! parses the file straight into `T` (`lin_read_json_typed`) and gives the two-step form's result
//! for every input. The read moves down to the decode, so only instructions that can neither
//! observe nor change anything may stand between them.
//!
//! A target that holds no record or list is left alone: it has no storage to parse into.
//!
//! Gates: `PassSet::json_source_fuse` (off when `readJson` is mocked by `replace`) and
//! `LIN_NO_JSON_SOURCE_FUSE=1`.

use crate::ir::*;
use lin_check::types::Type;
use std::collections::HashMap;

const READ_JSON: &str = "std_fs_readJson";

pub fn run(module: &mut LinModule) {
    if std::env::var("LIN_NO_JSON_SOURCE_FUSE").is_ok() {
        return;
    }
    for func in &mut module.functions {
        run_fn(func);
    }
}

fn parsed_directly(target: &Type) -> bool {
    matches!(target, Type::Array(_) | Type::Object { .. } | Type::Named(_))
}

/// Whether moving a file read below `instr` cannot be told apart.
fn inert(instr: &Instruction) -> bool {
    matches!(
        instr,
        Instruction::Const { .. } | Instruction::Copy { .. } | Instruction::DebugDeclare { .. }
    )
}

fn run_fn(func: &mut LinFunction) {
    let mut uses: HashMap<Temp, usize> = HashMap::new();
    let mut releases: HashMap<Temp, usize> = HashMap::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            for t in crate::liveness::instr_use_def(instr).0 {
                *uses.entry(t).or_insert(0) += 1;
            }
            if let Instruction::Release { val, .. } = instr {
                *releases.entry(*val).or_insert(0) += 1;
            }
        }
        for t in crate::liveness::terminator_uses(&block.terminator) {
            *uses.entry(t).or_insert(0) += 1;
        }
    }

    let mut fused: Vec<Temp> = Vec::new();
    for block in &mut func.blocks {
        let mut i = 0;
        while i < block.instructions.len() {
            if let Some((read, path, tree)) = read_before(&block.instructions, i) {
                if uses.get(&tree).copied().unwrap_or(0) == 1 + releases.get(&tree).copied().unwrap_or(0) {
                    if let Instruction::CallIntrinsic { intrinsic: Intrinsic::FromJson { from_file, .. }, args, .. } =
                        &mut block.instructions[i]
                    {
                        *from_file = true;
                        args[0] = path;
                    }
                    block.instructions.remove(read);
                    fused.push(tree);
                    continue;
                }
            }
            i += 1;
        }
    }
    if fused.is_empty() {
        return;
    }
    for block in &mut func.blocks {
        block.instructions.retain(|instr| {
            !matches!(instr, Instruction::Release { val, .. } | Instruction::DebugDeclare { temp: val, .. } if fused.contains(val))
        });
    }
}

/// For a decode at `at`, the index of the `readJson` call that feeds it, its path and its result.
fn read_before(instructions: &[Instruction], at: usize) -> Option<(usize, Temp, Temp)> {
    let Instruction::CallIntrinsic { intrinsic: Intrinsic::FromJson { target, view: false, from_file: false, .. }, args, .. } =
        &instructions[at]
    else {
        return None;
    };
    if !parsed_directly(target) {
        return None;
    }
    let tree = *args.first()?;
    for read in (0..at).rev() {
        match &instructions[read] {
            Instruction::Call { dst, callee: CallTarget::Named(name), args, .. } if *dst == tree => {
                return (name == READ_JSON && args.len() == 1).then(|| (read, args[0], tree));
            }
            other if inert(other) => {}
            _ => return None,
        }
    }
    None
}
