use super::super::rc::IMMORTAL_RC;
use super::super::Codegen;
use lin_check::types::Type;
use lin_ir::ir as lir;
use std::collections::{HashMap, HashSet};

impl<'ctx> Codegen<'ctx> {
    /// `MakeArray` temps that build an array nothing can write to, mapped to the little-endian
    /// element bytes of the contents (empty for `[]`). Either no elements, or a flat scalar array
    /// whose every element is a literal constant of the element type. No spreads, and every use of
    /// the value (followed through `Copy`/`Phi`) is a retain, a release, a `length` or an index
    /// read. Such an array is one immortal read-only global instead of an allocation per
    /// evaluation (retain/release are no-ops on an immortal refcount).
    pub(crate) fn const_array_temps(func: &lir::LinFunction) -> HashMap<lir::Temp, Vec<u8>> {
        let mut consts: HashMap<lir::Temp, &lir::Const> = HashMap::new();
        let mut candidates: Vec<(lir::Temp, Vec<u8>)> = Vec::new();
        for blk in &func.blocks {
            for ins in &blk.instructions {
                if let lir::Instruction::Const { dst, val } = ins {
                    consts.insert(*dst, val);
                }
            }
        }
        for blk in &func.blocks {
            for ins in &blk.instructions {
                if let lir::Instruction::MakeArray { dst, elements, spreads, elem_ty } = ins {
                    if !spreads.is_empty()
                        || func.repr_of(*dst).packed_sealed_array_layout().is_some()
                        || matches!(elem_ty, Type::Object { .. } | Type::Named(_))
                    {
                        continue;
                    }
                    if elements.is_empty() {
                        candidates.push((*dst, Vec::new()));
                    } else if Self::is_flat_scalar(elem_ty) {
                        let mut bytes = Vec::new();
                        let all_const = elements.iter().all(|e| match consts.get(e) {
                            Some(lir::Const::Int(v, ty)) if ty == elem_ty && !matches!(elem_ty, Type::Float32 | Type::Float64) => {
                                match elem_ty {
                                    Type::Int8 => bytes.extend_from_slice(&(*v as i8).to_ne_bytes()),
                                    Type::UInt8 => bytes.extend_from_slice(&(*v as u8).to_ne_bytes()),
                                    Type::Int16 => bytes.extend_from_slice(&(*v as i16).to_ne_bytes()),
                                    Type::UInt16 => bytes.extend_from_slice(&(*v as u16).to_ne_bytes()),
                                    Type::Int32 => bytes.extend_from_slice(&(*v as i32).to_ne_bytes()),
                                    Type::UInt32 => bytes.extend_from_slice(&(*v as u32).to_ne_bytes()),
                                    _ => bytes.extend_from_slice(&v.to_ne_bytes()),
                                }
                                true
                            }
                            Some(lir::Const::Float(v, ty)) if ty == elem_ty => {
                                match elem_ty {
                                    Type::Float32 => bytes.extend_from_slice(&(*v as f32).to_ne_bytes()),
                                    _ => bytes.extend_from_slice(&v.to_ne_bytes()),
                                }
                                true
                            }
                            _ => false,
                        });
                        if all_const {
                            candidates.push((*dst, bytes));
                        }
                    }
                }
            }
        }
        if candidates.is_empty() {
            return HashMap::new();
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
                    lir::Instruction::Index { key, .. } => {
                        blocked.insert(*key);
                    }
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
            .filter(|(cand, _)| {
                let cand = *cand;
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

    /// The storage of the static numeric array in `slot` (`lin_ir::static_array`): a constant immortal
    /// `LinArray` header of the array's length and a private mutable element buffer, as
    /// `(header, data)`. The header never changes, so LLVM folds the length and data pointer of every
    /// access, and two static arrays are distinct objects.
    pub(crate) fn static_array_storage(&self, slot: usize) -> (inkwell::values::PointerValue<'ctx>, inkwell::values::PointerValue<'ctx>) {
        if let Some(&p) = self.static_array_headers.borrow().get(&slot) {
            return p;
        }
        let info = &self.static_arrays.slots[&slot];
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let len = info.len as u64;
        let elem_llvm = self.llvm_type(&info.elem_ty);
        let data_ty = inkwell::types::BasicType::array_type(&elem_llvm, info.len as u32);
        let data = self.module.add_global(data_ty, None, &format!("__static_arr_{slot}_data"));
        data.set_initializer(&data_ty.const_zero());
        data.set_linkage(inkwell::module::Linkage::Internal);
        data.set_unnamed_addr(true);
        data.set_alignment(16);
        let data_ptr = data.as_pointer_value();
        let init = self.context.const_struct(
            &[
                i32_ty.const_int(IMMORTAL_RC as u64, false).into(),
                i8_ty.const_int(self.flat_elem_tag(&info.elem_ty) as u64, false).into(),
                i8_ty.array_type(3).const_zero().into(),
                i64_ty.const_int(len, false).into(),
                i64_ty.const_int(len, false).into(),
                data_ptr.into(),
                i64_ty.const_zero().into(),
                ptr_ty.const_null().into(),
                ptr_ty.const_null().into(),
                ptr_ty.const_null().into(),
            ],
            false,
        );
        let hdr = self.module.add_global(init.get_type(), None, &format!("__static_arr_{slot}"));
        hdr.set_constant(true);
        hdr.set_initializer(&init);
        hdr.set_linkage(inkwell::module::Linkage::Internal);
        hdr.set_unnamed_addr(true);
        hdr.set_alignment(8);
        let pair = (hdr.as_pointer_value(), data_ptr);
        self.static_array_headers.borrow_mut().insert(slot, pair);
        pair
    }

    /// Mark the loop closed by back edge `br` for full unrolling (`llvm.loop.unroll.full`).
    pub(crate) fn mark_loop_unroll_full(&self, br: inkwell::values::InstructionValue<'ctx>) {
        use inkwell::values::AsValueRef;
        let full = self.context.metadata_node(&[self.context.metadata_string("llvm.loop.unroll.full").into()]);
        let id = self.context.metadata_node(&[self.context.metadata_string("loop").into(), full.into()]);
        unsafe {
            llvm_sys::core::LLVMReplaceMDNodeOperandWith(id.as_value_ref(), 0, llvm_sys::core::LLVMValueAsMetadata(id.as_value_ref()));
        }
        let _ = br.set_metadata(id, self.context.get_kind_id("llvm.loop"));
    }

    /// Ask LLVM to unroll the loop closed by `br` by `count`, whatever its trip count.
    pub(crate) fn mark_loop_unroll_count(&self, br: inkwell::values::InstructionValue<'ctx>, count: u32) {
        use inkwell::values::AsValueRef;
        let n = self.context.i32_type().const_int(count as u64, false);
        let hint = self.context.metadata_node(&[self.context.metadata_string("llvm.loop.unroll.count").into(), n.into()]);
        let id = self.context.metadata_node(&[self.context.metadata_string("loop").into(), hint.into()]);
        unsafe {
            llvm_sys::core::LLVMReplaceMDNodeOperandWith(id.as_value_ref(), 0, llvm_sys::core::LLVMValueAsMetadata(id.as_value_ref()));
        }
        let _ = br.set_metadata(id, self.context.get_kind_id("llvm.loop"));
    }

    /// Byte width of one flat scalar element.
    pub(crate) fn flat_elem_bytes(ty: &Type) -> usize {
        match ty {
            Type::Int8 | Type::UInt8 => 1,
            Type::Int16 | Type::UInt16 => 2,
            Type::Int32 | Type::UInt32 | Type::Float32 => 4,
            _ => 8,
        }
    }

    /// The shared immortal array for an element kind and contents: a constant `LinArray` header
    /// (`IMMORTAL_RC`, `elem_tag`, len, cap, data pointer) plus a constant data buffer in rodata.
    /// Layout mirrors `lin_runtime::array::LinArray`. The empty array has null data.
    pub(crate) fn const_array_global(&self, elem_tag: u8, elem_bytes: usize, data: &[u8]) -> inkwell::values::PointerValue<'ctx> {
        if let Some(&g) = self.const_array_globals.borrow().get(&(elem_tag, data.to_vec())) {
            return g;
        }
        let name = if data.is_empty() {
            format!("__imm_empty_arr_{elem_tag}")
        } else {
            format!("__imm_arr_{elem_tag}_{}", self.const_array_globals.borrow().len())
        };
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let len = (data.len() / elem_bytes.max(1)) as u64;
        let data_ptr = if data.is_empty() {
            ptr_ty.const_null()
        } else {
            let bytes: Vec<_> = data.iter().map(|&b| i8_ty.const_int(b as u64, false)).collect();
            let arr = i8_ty.const_array(&bytes);
            let g = self.module.add_global(arr.get_type(), None, &format!("{name}_data"));
            g.set_constant(true);
            g.set_initializer(&arr);
            g.set_linkage(inkwell::module::Linkage::Internal);
            g.set_unnamed_addr(true);
            g.set_alignment(8);
            g.as_pointer_value()
        };
        let init = self.context.const_struct(
            &[
                i32_ty.const_int(IMMORTAL_RC as u64, false).into(),
                i8_ty.const_int(elem_tag as u64, false).into(),
                i8_ty.array_type(3).const_zero().into(),
                i64_ty.const_int(len, false).into(),
                i64_ty.const_int(len, false).into(),
                data_ptr.into(),
                i64_ty.const_zero().into(),
                ptr_ty.const_null().into(),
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
        let ptr = global.as_pointer_value();
        self.const_array_globals.borrow_mut().insert((elem_tag, data.to_vec()), ptr);
        ptr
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
        let fields: [inkwell::types::BasicTypeEnum; 10] = [
            i32_ty.into(), i8_ty.into(), i8_ty.array_type(3).into(), i64_ty.into(), i64_ty.into(),
            ptr_ty.into(), i64_ty.into(), ptr_ty.into(), ptr_ty.into(), ptr_ty.into(),
        ];
        let st = ctx.struct_type(&fields, false);
        let td = inkwell::targets::TargetData::create("e-m:e-i64:64-n8:16:32:64-S128");
        let offs: Vec<u64> = (0..10).map(|i| td.offset_of_element(&st, i).unwrap()).collect();
        assert_eq!(offs, [0, 4, 5, 8, 16, 24, 32, 40, 48, 56]);
        assert_eq!(td.get_abi_size(&st), 64);
    }
}
