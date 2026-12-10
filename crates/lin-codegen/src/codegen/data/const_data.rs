use super::super::Codegen;
use lin_check::types::Type;
use lin_ir::ir as lir;
use std::collections::HashSet;

impl<'ctx> Codegen<'ctx> {
    /// `MakeArray` temps that build an empty array nothing can write to: no elements, no spreads,
    /// and every use of the value (followed through `Copy`/`Phi`) is a retain, a release or a
    /// `length`. Such an array is one immortal read-only global instead of an allocation per
    /// evaluation (retain/release are no-ops on an immortal refcount).
    pub(crate) fn const_empty_array_temps(func: &lir::LinFunction) -> HashSet<lir::Temp> {
        let mut candidates: Vec<lir::Temp> = Vec::new();
        for blk in &func.blocks {
            for ins in &blk.instructions {
                if let lir::Instruction::MakeArray { dst, elements, spreads, elem_ty } = ins {
                    if elements.is_empty()
                        && spreads.is_empty()
                        && func.repr_of(*dst).packed_sealed_array_layout().is_none()
                        && (Self::is_flat_scalar(elem_ty) || !matches!(elem_ty, Type::Object { .. } | Type::Named(_)))
                    {
                        candidates.push(*dst);
                    }
                }
            }
        }
        let mut result = HashSet::new();
        'cand: for cand in candidates {
            let mut class: HashSet<lir::Temp> = HashSet::from([cand]);
            loop {
                let before = class.len();
                for blk in &func.blocks {
                    for ins in &blk.instructions {
                        match ins {
                            lir::Instruction::Copy { dst, src } if class.contains(src) => {
                                class.insert(*dst);
                            }
                            lir::Instruction::Phi { dst, incomings, .. }
                                if incomings.iter().any(|(t, _)| class.contains(t)) =>
                            {
                                class.insert(*dst);
                            }
                            _ => {}
                        }
                    }
                }
                if class.len() == before {
                    break;
                }
            }
            for blk in &func.blocks {
                let term_uses: Vec<lir::Temp> = match &blk.terminator {
                    lir::Terminator::Return(Some(t)) => vec![*t],
                    lir::Terminator::CondJump { cond, .. } => vec![*cond],
                    lir::Terminator::Switch { val, .. } => vec![*val],
                    lir::Terminator::TailCall { args, .. } => args.clone(),
                    _ => vec![],
                };
                if term_uses.iter().any(|t| class.contains(t)) {
                    continue 'cand;
                }
                for ins in &blk.instructions {
                    let read_only = match ins {
                        lir::Instruction::Retain { .. }
                        | lir::Instruction::Release { .. }
                        | lir::Instruction::Copy { .. }
                        | lir::Instruction::Phi { .. } => true,
                        lir::Instruction::CallIntrinsic { intrinsic: lir::Intrinsic::Length, args, .. } => args.len() == 1,
                        _ => false,
                    };
                    if !read_only && lin_ir::liveness::instr_use_def(ins).0.iter().any(|t| class.contains(t)) {
                        continue 'cand;
                    }
                }
            }
            result.insert(cand);
        }
        result
    }

    /// The shared immortal empty array for an element kind: a constant `LinArray` header
    /// (`IMMORTAL_RC`, `elem_tag`, len 0, cap 0, null data) in rodata. Layout mirrors
    /// `lin_runtime::array::LinArray`.
    pub(crate) fn const_empty_array_global(&self, elem_tag: u8) -> inkwell::values::PointerValue<'ctx> {
        let name = format!("__imm_empty_arr_{elem_tag}");
        if let Some(g) = self.module.get_global(&name) {
            return g.as_pointer_value();
        }
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let init = self.context.const_struct(
            &[
                i32_ty.const_int(0x8000_0000, false).into(),
                i8_ty.const_int(elem_tag as u64, false).into(),
                i8_ty.array_type(3).const_zero().into(),
                i64_ty.const_zero().into(),
                i64_ty.const_zero().into(),
                ptr_ty.const_null().into(),
                i64_ty.const_zero().into(),
                ptr_ty.const_null().into(),
                ptr_ty.const_null().into(),
            ],
            false,
        );
        let global = self.module.add_global(init.get_type(), None, &name);
        global.set_constant(true);
        global.set_initializer(&init);
        global.set_linkage(inkwell::module::Linkage::Internal);
        global.set_unnamed_addr(true);
        global.set_alignment(8);
        global.as_pointer_value()
    }
}
