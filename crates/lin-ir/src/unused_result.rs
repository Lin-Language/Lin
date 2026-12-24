//! Calls whose result is never read call a copy of the function that does not build it, on the lowered
//! IR before any ownership pass.
//!
//! The copy returns nothing and drops the instructions that only fed the returned value: reads and
//! boxing that cannot fault and change nothing. A function is copied only when that saves an
//! allocation.

use std::collections::{HashMap, HashSet};

use lin_check::types::Type;

use crate::ir::*;
use crate::liveness::{instr_use_def, terminator_uses};

pub fn run(module: &mut LinModule) {
    let unread = unread_calls(module);
    if unread.is_empty() {
        return;
    }
    let mut next = module.functions.iter().map(|f| f.id.0 + 1).max().unwrap_or(0);
    let mut copies: HashMap<FuncId, FuncId> = HashMap::new();
    let mut made = Vec::new();
    let wanted: HashSet<FuncId> = unread.iter().map(|&(_, _, _, callee)| callee).collect();
    for func in &module.functions {
        if !wanted.contains(&func.id) {
            continue;
        }
        if let Some(mut copy) = without_result(func) {
            copy.id = FuncId(next);
            next += 1;
            copies.insert(func.id, copy.id);
            made.push(copy);
        }
    }
    for (f, b, i, callee) in unread {
        let Some(&copy) = copies.get(&callee) else { continue };
        let func = &mut module.functions[f];
        if let Instruction::Call { dst, callee, ret_ty, .. } = &mut func.blocks[b].instructions[i] {
            *callee = CallTarget::Direct(copy);
            *ret_ty = Type::Null;
            func.temp_types.insert(*dst, Type::Null);
        }
    }
    module.functions.extend(made);
}

/// The direct calls whose result nothing reads, as (function, block, instruction, callee).
fn unread_calls(module: &LinModule) -> Vec<(usize, usize, usize, FuncId)> {
    let mut found = Vec::new();
    for (f, func) in module.functions.iter().enumerate() {
        let mut read: HashSet<Temp> = HashSet::new();
        for block in &func.blocks {
            for instr in &block.instructions {
                read.extend(instr_use_def(instr).0);
                if let Instruction::DebugDeclare { temp, .. } = instr {
                    read.insert(*temp);
                }
            }
            read.extend(terminator_uses(&block.terminator));
        }
        for (b, block) in func.blocks.iter().enumerate() {
            for (i, instr) in block.instructions.iter().enumerate() {
                if let Instruction::Call { dst, callee: CallTarget::Direct(callee), .. } = instr {
                    if !read.contains(dst) {
                        found.push((f, b, i, *callee));
                    }
                }
            }
        }
    }
    found
}

/// The value `instr` defines, when leaving the instruction out changes nothing but that value.
fn droppable(instr: &Instruction) -> Option<Temp> {
    match instr {
        Instruction::Const { dst, .. }
        | Instruction::Copy { dst, .. }
        | Instruction::Phi { dst, .. }
        | Instruction::CallIntrinsic { dst, intrinsic: Intrinsic::Length, .. } => Some(*dst),
        Instruction::Call { dst, callee: CallTarget::Named(name), .. } if name == "lin_array_at" => Some(*dst),
        Instruction::Coerce { dst, from_ty, to_ty, .. } if widens(from_ty, to_ty) => Some(*dst),
        _ => None,
    }
}

/// Converting into a union from a type that is not one cannot fail.
fn boxes(from: &Type, to: &Type) -> bool {
    crate::lower::is_union_ty(to) && !crate::lower::is_union_ty(from)
}

/// A conversion that cannot fail, into a box or into a union held as a bare pointer (`T | Null`).
/// The pointer one must go with the value it fed: kept with its result unread, it would be read
/// after its source's release.
fn widens(from: &Type, to: &Type) -> bool {
    boxes(from, to) || (matches!(to, Type::Union(_)) && !crate::lower::is_union_ty(from))
}

fn allocates(instr: &Instruction) -> bool {
    match instr {
        Instruction::Call { .. } => true,
        Instruction::Coerce { from_ty, to_ty, .. } => boxes(from_ty, to_ty),
        _ => false,
    }
}

fn without_result(func: &LinFunction) -> Option<LinFunction> {
    // A reference count written by hand may be for the value being left out.
    let counted = func.blocks.iter().flat_map(|b| &b.instructions).any(|i| {
        matches!(i, Instruction::Retain { .. } | Instruction::Release { .. })
    });
    if counted {
        return None;
    }
    let mut dead: HashSet<Temp> = HashSet::new();
    loop {
        let mut read: HashSet<Temp> = HashSet::new();
        for block in &func.blocks {
            for instr in &block.instructions {
                if droppable(instr).is_none_or(|d| !dead.contains(&d)) {
                    read.extend(instr_use_def(instr).0);
                }
            }
            if !matches!(block.terminator, Terminator::Return(_)) {
                read.extend(terminator_uses(&block.terminator));
            }
        }
        let before = dead.len();
        dead.extend(func.blocks.iter().flat_map(|b| &b.instructions).filter_map(droppable).filter(|d| !read.contains(d)));
        if dead.len() == before {
            break;
        }
    }
    let gone = |i: &Instruction| match i {
        Instruction::DebugDeclare { temp, .. } => dead.contains(temp),
        i => droppable(i).is_some_and(|d| dead.contains(&d)),
    };
    if !func.blocks.iter().flat_map(|b| &b.instructions).any(|i| gone(i) && allocates(i)) {
        return None;
    }

    let mut copy = func.clone();
    copy.name = copy.name.map(|n| format!("{n}$unused"));
    copy.ret_ty = Type::Null;
    for block in &mut copy.blocks {
        let spanned = block.instr_spans.len() == block.instructions.len();
        let keep: Vec<bool> = block.instructions.iter().map(|i| !gone(i)).collect();
        let mut kept = keep.iter();
        block.instructions.retain(|_| *kept.next().unwrap_or(&true));
        if spanned {
            let mut kept = keep.iter();
            block.instr_spans.retain(|_| *kept.next().unwrap_or(&true));
        }
        if matches!(block.terminator, Terminator::Return(_)) {
            block.terminator = Terminator::Return(None);
        }
    }
    Some(copy)
}
