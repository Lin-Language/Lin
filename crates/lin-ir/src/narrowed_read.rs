//! A field read through a boxed union narrowed to one of its records converts the value and reads the
//! copy. When that one read is all the conversion is for, the field is read from the boxed value itself,
//! which codegen does for a record or a map without building anything.

use crate::ir::{Instruction, LinModule, Temp};
use crate::liveness::{instr_use_def, terminator_uses};
use lin_check::types::Type;
use std::collections::HashMap;

pub fn run(module: &mut LinModule) {
    for func in &mut module.functions {
        let mut uses: HashMap<Temp, usize> = HashMap::new();
        for block in &func.blocks {
            for instr in &block.instructions {
                for t in instr_use_def(instr).0 {
                    *uses.entry(t).or_default() += 1;
                }
            }
            for t in terminator_uses(&block.terminator) {
                *uses.entry(t).or_default() += 1;
            }
        }
        for block in &mut func.blocks {
            let mut i = 0;
            while i + 1 < block.instructions.len() {
                let boxed = match &block.instructions[i] {
                    Instruction::Coerce { dst, src, from_ty, to_ty }
                        if stays_boxed(from_ty) && uses.get(dst) == Some(&1) =>
                    {
                        Some((*dst, *src, to_ty.clone()))
                    }
                    _ => None,
                };
                if let Some((converted, src, record)) = boxed {
                    if let Instruction::FieldGet { object, field, obj_ty, result_ty, .. } =
                        &mut block.instructions[i + 1]
                    {
                        if *object == converted
                            && *obj_ty == record
                            && Type::sealed_fields(&record)
                                .and_then(|f| f.get(field.as_str()))
                                .is_some_and(|f| f.is_read_from_boxed_record(result_ty))
                        {
                            *object = src;
                            block.remove_instruction(i);
                        }
                    }
                }
                i += 1;
            }
        }
    }
}

/// Whether a value of the union `ty` is held as a box, not as a pointer to a record or a sum node.
fn stays_boxed(ty: &Type) -> bool {
    matches!(ty, Type::Union(_))
        && !Type::sum_type_eligible(ty)
        && Type::nullable_sum(ty).is_none()
        && Type::nullable_sealed_record(ty).is_none()
        && !crate::repr::is_named_nullable_union(ty)
}
