//! A record element read only for its fields is read in place: `Index` of a packed record array
//! followed by `FieldGet`s becomes `SealedArrayFieldGet`s, so the element takes no reference (and an
//! inline element is not copied out into a fresh record).
//!
//! Runs before ownership insertion, which then treats each field as a view of the array: it takes a
//! reference of its own only where a call or store that may change the array lies ahead.

use std::collections::{HashMap, HashSet};

use lin_check::types::Type;

use crate::ir::{BasicBlock, Instruction, LinFunction, LinModule, Temp};
use crate::liveness::{instr_use_def, terminator_uses};

pub fn run(module: &mut LinModule) {
    for func in &mut module.functions {
        run_fn(func);
    }
}

/// What an `Index` rewrite needs once its `FieldGet`s are known.
struct Element {
    array: Temp,
    index: Temp,
    arr_ty: Type,
}

fn run_fn(func: &mut LinFunction) {
    let mut uses: HashMap<Temp, usize> = HashMap::new();
    for b in &func.blocks {
        for i in &b.instructions {
            for u in instr_use_def(i).0 {
                *uses.entry(u).or_insert(0) += 1;
            }
        }
        for u in terminator_uses(&b.terminator) {
            *uses.entry(u).or_insert(0) += 1;
        }
    }
    for bi in 0..func.blocks.len() {
        let mut at = 0;
        while at < func.blocks[bi].instructions.len() {
            if let Some(fusion) = fusable(func, &func.blocks[bi], at, &uses) {
                apply(&mut func.blocks[bi], fusion);
            }
            at += 1;
        }
    }
}

struct Fusion {
    element: Element,
    /// The `Index` and the aliases of its result, which the rewrite removes.
    dropped: Vec<usize>,
    reads: Vec<usize>,
}

/// The fusion of the `Index` at `at`, if every use of its result (and of its `Copy` / `Bind` aliases)
/// is a field read that follows it with nothing in between that could fault or change the array.
fn fusable(func: &LinFunction, block: &BasicBlock, at: usize, uses: &HashMap<Temp, usize>) -> Option<Fusion> {
    let Instruction::Index { dst, object, key, obj_ty, key_ty, result_ty, .. } = &block.instructions[at] else {
        return None;
    };
    if !matches!(obj_ty, Type::Array(_)) || !key_ty.is_integer() || Type::sealed_fields(result_ty).is_none() {
        return None;
    }
    let repr = func.repr_of(*object);
    let fields = repr.packed_sealed_array_layout()?;
    let mut aliases: HashSet<Temp> = HashSet::from([*dst]);
    let mut pending = uses.get(dst).copied().unwrap_or(0);
    let mut dropped = vec![at];
    let mut reads = Vec::new();
    for (k, instr) in block.instructions.iter().enumerate().skip(at + 1) {
        if pending == 0 {
            break;
        }
        match instr {
            Instruction::FieldGet { object, field, result_ty, .. } if aliases.contains(object) => {
                if !readable_in_place(fields.get(field)?, result_ty) {
                    return None;
                }
                reads.push(k);
                pending -= 1;
            }
            Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } if aliases.contains(src) => {
                aliases.insert(*dst);
                dropped.push(k);
                pending = pending - 1 + uses.get(dst).copied().unwrap_or(0);
            }
            Instruction::Const { .. } | Instruction::Copy { .. } | Instruction::Bind { .. } => {}
            _ => return None,
        }
    }
    if pending != 0 || reads.is_empty() {
        return None;
    }
    Some(Fusion { element: Element { array: *object, index: *key, arr_ty: obj_ty.clone() }, dropped, reads })
}

/// Whether `SealedArrayFieldGet` can read a field of type `field` as `result`: a scalar or a pointer
/// held in the record, or a closure held in a tagged slot, each at its own type.
fn readable_in_place(field: &Type, result: &Type) -> bool {
    field == result
        && (field.is_flat_scalar() || matches!(field, Type::Bool | Type::Function { .. }) || field.is_sealed_heap_field())
}

fn apply(block: &mut BasicBlock, fusion: Fusion) {
    let Fusion { element, dropped, reads } = fusion;
    for k in reads {
        if let Instruction::FieldGet { dst, field, result_ty, .. } = &block.instructions[k] {
            block.instructions[k] = Instruction::SealedArrayFieldGet {
                dst: *dst,
                array: element.array,
                index: element.index,
                field: field.clone(),
                arr_ty: element.arr_ty.clone(),
                result_ty: result_ty.clone(),
            };
        }
    }
    for k in dropped.into_iter().rev() {
        block.instructions.remove(k);
        if k < block.instr_spans.len() {
            block.instr_spans.remove(k);
        }
    }
}
