//! Narrow-then-rebox cancellation, run on the lowered IR before any ownership pass.
//!
//! `match v is Error => v` narrows the boxed union `v` to its object member and then boxes that member
//! straight back into a boxed union. Narrowing an unsealed object materialises a map out of the box and
//! re-boxing allocates a new shell, although the original box already is the result. When the narrowed
//! temp has no other use, the pair is one same-representation `Coerce` between the two unions, which the
//! ownership passes treat as an alias of the source.

use std::collections::HashMap;

use lin_check::types::Type;

use crate::ir::*;

pub fn run(module: &mut LinModule) {
    for func in &mut module.functions {
        run_function(func);
    }
    crate::dead_union_result::run(module);
}

fn run_function(func: &mut LinFunction) {
    let mut uses: HashMap<Temp, usize> = HashMap::new();
    for block in &func.blocks {
        for instr in &block.instructions {
            for t in crate::liveness::instr_use_def(instr).0 {
                *uses.entry(t).or_default() += 1;
            }
        }
        for t in crate::liveness::terminator_uses(&block.terminator) {
            *uses.entry(t).or_default() += 1;
        }
    }
    for block in &mut func.blocks {
        let mut drop_at: Vec<usize> = Vec::new();
        let mut rewrites: Vec<(usize, Instruction)> = Vec::new();
        for (i, instr) in block.instructions.iter().enumerate() {
            let Instruction::Coerce { dst: b, src: a, from_ty: obj_ty, to_ty: to_union } = instr else { continue };
            if !matches!(obj_ty, Type::Object { .. }) || uses.get(a).copied() != Some(1) {
                continue;
            }
            let Some(j) = block.instructions[..i].iter().rposition(|p| {
                matches!(p, Instruction::Coerce { dst, .. } if dst == a)
            }) else {
                continue;
            };
            let Instruction::Coerce { src: s, from_ty: from_union, to_ty, .. } = &block.instructions[j] else { continue };
            if to_ty != obj_ty || !is_plain_boxed_union(from_union) || !is_plain_boxed_union(to_union) {
                continue;
            }
            if !is_subset(from_union, to_union, obj_ty) || !crate::lower::aliases_source(from_union, to_union) {
                continue;
            }
            drop_at.push(j);
            rewrites.push((i, Instruction::Coerce { dst: *b, src: *s, from_ty: from_union.clone(), to_ty: to_union.clone() }));
        }
        for (i, instr) in rewrites {
            block.instructions[i] = instr;
        }
        drop_at.sort_unstable();
        for j in drop_at.into_iter().rev() {
            block.instructions.remove(j);
        }
    }
}

/// Every member of `from` is a member of `to`, `obj` is one of them, and every member is a scalar, a string or an
/// unsealed object, whose boxes pass between the two unions unchanged.
fn is_subset(from: &Type, to: &Type, obj: &Type) -> bool {
    let (Type::Union(f), Type::Union(t)) = (from, to) else { return false };
    let plain = |m: &Type| {
        m.is_flat_scalar() || matches!(m, Type::Bool | Type::Null | Type::Str | Type::Object { sealed: false, .. })
    };
    f.iter().all(|m| plain(m) && t.contains(m)) && t.iter().all(plain) && f.contains(obj)
}

fn is_plain_boxed_union(ty: &Type) -> bool {
    matches!(ty, Type::Union(_))
        && crate::lower::is_union_ty(ty)
        && !crate::repr::sum_type_eligible(ty)
        && crate::repr::flat_nullable_scalar(ty).is_none()
}
