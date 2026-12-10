use super::super::rc::IMMORTAL_RC;
use super::super::Codegen;
use lin_check::types::Type;
use lin_ir::ir as lir;
use std::collections::{HashMap, HashSet};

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
                        && !matches!(elem_ty, Type::Object { .. } | Type::Named(_))
                    {
                        candidates.push(*dst);
                    }
                }
            }
        }
        if candidates.is_empty() {
            return HashSet::new();
        }

        // `forwarded[t]`: temps that take `t`'s value unchanged (`Copy`/`Phi` results).
        // `blocked`: temps with a use other than retain/release/length/forwarding.
        let mut forwarded: HashMap<lir::Temp, Vec<lir::Temp>> = HashMap::new();
        let mut blocked: HashSet<lir::Temp> = HashSet::new();
        for blk in &func.blocks {
            for ins in &blk.instructions {
                match ins {
                    lir::Instruction::Copy { dst, src } => forwarded.entry(*src).or_default().push(*dst),
                    lir::Instruction::Phi { dst, incomings, .. } => {
                        for (t, _) in incomings {
                            forwarded.entry(*t).or_default().push(*dst);
                        }
                    }
                    lir::Instruction::Retain { .. } | lir::Instruction::Release { .. } => {}
                    lir::Instruction::CallIntrinsic { intrinsic: lir::Intrinsic::Length, args, .. } if args.len() == 1 => {}
                    _ => blocked.extend(lin_ir::liveness::instr_use_def(ins).0),
                }
            }
            match &blk.terminator {
                lir::Terminator::Return(Some(t)) => {
                    blocked.insert(*t);
                }
                lir::Terminator::CondJump { cond, .. } => {
                    blocked.insert(*cond);
                }
                lir::Terminator::Switch { val, .. } => {
                    blocked.insert(*val);
                }
                lir::Terminator::TailCall { args, .. } => blocked.extend(args.iter().copied()),
                _ => {}
            }
        }

        candidates
            .into_iter()
            .filter(|&cand| {
                let mut seen: HashSet<lir::Temp> = HashSet::from([cand]);
                let mut work = vec![cand];
                while let Some(t) = work.pop() {
                    if blocked.contains(&t) {
                        return false;
                    }
                    for &next in forwarded.get(&t).into_iter().flatten() {
                        if seen.insert(next) {
                            work.push(next);
                        }
                    }
                }
                true
            })
            .collect()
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
                i32_ty.const_int(IMMORTAL_RC as u64, false).into(),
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

#[cfg(test)]
mod tests {
    /// `const_empty_array_global` builds the header field by field; these offsets are pinned to
    /// the same literals as the runtime's `LinArray` layout test.
    #[test]
    fn empty_array_header_layout_matches_runtime() {
        let ctx = inkwell::context::Context::create();
        let i8_ty = ctx.i8_type();
        let i32_ty = ctx.i32_type();
        let i64_ty = ctx.i64_type();
        let ptr_ty = ctx.ptr_type(inkwell::AddressSpace::default());
        let fields: [inkwell::types::BasicTypeEnum; 9] = [
            i32_ty.into(), i8_ty.into(), i8_ty.array_type(3).into(), i64_ty.into(), i64_ty.into(),
            ptr_ty.into(), i64_ty.into(), ptr_ty.into(), ptr_ty.into(),
        ];
        let st = ctx.struct_type(&fields, false);
        let td = inkwell::targets::TargetData::create("e-m:e-i64:64-n8:16:32:64-S128");
        let offs: Vec<u64> = (0..9).map(|i| td.offset_of_element(&st, i).unwrap()).collect();
        assert_eq!(offs, [0, 4, 5, 8, 16, 24, 32, 40, 48]);
        assert_eq!(td.get_abi_size(&st), 56);
    }
}
