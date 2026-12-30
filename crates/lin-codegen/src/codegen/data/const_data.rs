use super::super::builder_ext::BuilderExt;
use super::super::rc::IMMORTAL_RC;
use super::super::Codegen;
use lin_check::types::Type;
use lin_common::tags::{TAG_ARRAY, TAG_STR};
use lin_ir::ir as lir;
use std::collections::{HashMap, HashSet};

/// The contents of a list literal held as static data.
#[derive(Clone)]
pub(crate) enum ConstList {
    /// Scalars as their bytes, or an empty list of any element type.
    Flat { elem_ty: Type, bytes: Vec<u8> },
    /// Strings or lists, held in tagged slots.
    Tagged(Vec<ConstList>),
    /// An element of a `Tagged` list.
    Str(String),
}

/// The `MakeArray` temps of a function whose contents are all constants.
#[derive(Default)]
pub(crate) struct ConstLists {
    /// Lists nothing can write to: each is one immortal read-only global.
    pub(crate) shared: HashMap<lir::Temp, ConstList>,
    /// Large literals that may be written: each evaluation copies static data.
    pub(crate) copied: HashMap<lir::Temp, ConstList>,
    /// The lists held inside a `copied` one, which are made by copying it.
    pub(crate) inside_copied: HashSet<lir::Temp>,
}

/// The values a literal must hold, counted through its lists, to be copied from static data.
const COPY_MIN_VALUES: usize = 64;

/// The instructions using each temp of a function, and the temps its terminators let go.
#[derive(Default)]
struct Uses<'m> {
    of: HashMap<lir::Temp, Vec<&'m lir::Instruction>>,
    escaping: HashSet<lir::Temp>,
}

/// The loop property [`Codegen::mark_loop_short`] sets.
const SHORT_LOOP: &str = "lin.loop.short";

impl<'m> Uses<'m> {
    fn new(func: &'m lir::LinFunction) -> Self {
        let mut uses = Uses::default();
        for blk in &func.blocks {
            for ins in &blk.instructions {
                for used in lin_ir::liveness::instr_use_def(ins).0 {
                    uses.of.entry(used).or_default().push(ins);
                }
            }
            match &blk.terminator {
                lir::Terminator::Return(Some(t)) => uses.escaping.extend([*t]),
                lir::Terminator::CondJump { cond, .. } => uses.escaping.extend([*cond]),
                lir::Terminator::Switch { val, .. } => uses.escaping.extend([*val]),
                lir::Terminator::TailCall { args, .. } => uses.escaping.extend(args.iter().copied()),
                _ => {}
            }
        }
        uses
    }
}

struct ReadScan<'m> {
    module: &'m lir::LinModule,
    functions: HashMap<lir::FuncId, &'m lir::LinFunction>,
    uses: HashMap<lir::FuncId, std::rc::Rc<Uses<'m>>>,
}

impl ConstList {
    /// The values it holds, counted through its lists.
    fn values(&self) -> usize {
        match self {
            ConstList::Tagged(elements) => elements.iter().map(|e| 1 + e.values()).sum(),
            ConstList::Flat { elem_ty, bytes } if Codegen::is_flat_scalar(elem_ty) => bytes.len() / Codegen::flat_elem_bytes(elem_ty),
            _ => 0,
        }
    }

    /// The levels of lists held inside this one.
    fn depth(&self) -> u32 {
        match self {
            ConstList::Tagged(elements) => {
                elements.iter().filter(|e| !matches!(e, ConstList::Str(_))).map(|e| 1 + e.depth()).max().unwrap_or(0)
            }
            _ => 0,
        }
    }
}

impl<'m> ReadScan<'m> {
    fn uses(&mut self, func: &'m lir::LinFunction) -> std::rc::Rc<Uses<'m>> {
        self.uses.entry(func.id).or_insert_with(|| std::rc::Rc::new(Uses::new(func))).clone()
    }

    /// Whether the list in `list`, holding `depth` levels of lists, is only ever read in `func` and
    /// in the functions of this module it is passed to. `lists` are the literals of `func` still
    /// thought static, which may hold it; `seen` ends recursion.
    fn only_read(
        &mut self,
        func: &'m lir::LinFunction,
        list: lir::Temp,
        depth: u32,
        lists: &HashMap<lir::Temp, ConstList>,
        seen: &mut HashSet<(lir::FuncId, lir::Temp, u32)>,
    ) -> bool {
        if !seen.insert((func.id, list, depth)) {
            return true;
        }
        let uses = self.uses(func);
        !uses.escaping.contains(&list)
            && uses.of.get(&list).into_iter().flatten().all(|&ins| match ins {
                    lir::Instruction::Copy { dst, .. } | lir::Instruction::Bind { dst, .. } | lir::Instruction::Phi { dst, .. } => {
                        self.only_read(func, *dst, depth, lists, seen)
                    }
                    lir::Instruction::Retain { .. } | lir::Instruction::Release { .. } => true,
                    lir::Instruction::CallIntrinsic { intrinsic: lir::Intrinsic::Length, args, .. } => args.len() == 1,
                    lir::Instruction::Index { dst, object, key, .. } => {
                        *object == list && *key != list && (depth == 0 || self.only_read(func, *dst, depth - 1, lists, seen))
                    }
                    lir::Instruction::MakeArray { dst, spreads, .. } => spreads.is_empty() && lists.contains_key(dst),
                    lir::Instruction::Call { callee: lir::CallTarget::Direct(id), args, .. } => {
                        self.functions.get(id).copied().is_some_and(|callee| {
                            callee.params.len() == args.len()
                                && args.iter().zip(&callee.params).filter(|(a, _)| **a == list).all(|(_, (param, _))| {
                                    self.only_read(callee, *param, depth, &HashMap::new(), seen)
                                })
                        })
                    }
                    _ => false,
            })
    }
}

impl<'ctx> Codegen<'ctx> {
    /// The `MakeArray` temps of `func` that are empty, or hold literal constants of a flat scalar
    /// element type, string literals, or further such lists, with no spreads. One whose every use
    /// (followed through `Copy`/`Phi`, the lists read out of it, and the parameters it is passed to
    /// in this module) only reads is one immortal read-only global instead of an allocation per
    /// evaluation (retain/release are no-ops on an immortal refcount).
    pub(crate) fn const_list_temps<'m>(module: &'m lir::LinModule, func: &'m lir::LinFunction) -> ConstLists {
        let mut consts: HashMap<lir::Temp, &lir::Const> = HashMap::new();
        for ins in func.blocks.iter().flat_map(|b| &b.instructions) {
            if let lir::Instruction::Const { dst, val } = ins {
                consts.insert(*dst, val);
            }
        }
        let mut lists: HashMap<lir::Temp, ConstList> = HashMap::new();
        // The lists each candidate holds, which are static only if it is, and it only if they are.
        let mut children: Vec<(lir::Temp, Vec<lir::Temp>)> = Vec::new();
        for ins in func.blocks.iter().flat_map(|b| &b.instructions) {
            let lir::Instruction::MakeArray { dst, elements, spreads, elem_ty } = ins else { continue };
            if !spreads.is_empty()
                || func.repr_of(*dst).packed_sealed_array_layout().is_some()
                || matches!(elem_ty, Type::Object { .. } | Type::Named(_))
            {
                continue;
            }
            let mut held = Vec::new();
            let list = if elements.is_empty() {
                Some(ConstList::Flat { elem_ty: elem_ty.clone(), bytes: Vec::new() })
            } else if Self::is_flat_scalar(elem_ty) {
                Self::scalar_bytes(elem_ty, elements, &consts).map(|bytes| ConstList::Flat { elem_ty: elem_ty.clone(), bytes })
            } else if matches!(elem_ty, Type::Str | Type::StrLit(_)) {
                elements
                    .iter()
                    .map(|e| match consts.get(e) {
                        Some(lir::Const::Str(s)) => Some(ConstList::Str(s.clone())),
                        _ => None,
                    })
                    .collect::<Option<_>>()
                    .map(ConstList::Tagged)
            } else if matches!(elem_ty, Type::Array(_) | Type::FixedArray(_)) {
                held.clone_from(elements);
                elements.iter().map(|e| lists.get(e).cloned()).collect::<Option<_>>().map(ConstList::Tagged)
            } else {
                None
            };
            if let Some(list) = list {
                lists.insert(*dst, list);
                children.push((*dst, held));
            }
        }
        let candidates = lists.clone();
        let mut scan = ReadScan {
            module,
            functions: module.functions.iter().map(|f| (f.id, f)).collect(),
            uses: HashMap::new(),
        };
        loop {
            let refused: Vec<lir::Temp> = children
                .iter()
                .filter(|(t, held)| {
                    lists.contains_key(t)
                        && (held.iter().any(|h| !lists.contains_key(h))
                            || !scan.only_read(func, *t, lists[t].depth(), &lists, &mut HashSet::new()))
                })
                .map(|(t, _)| *t)
                .collect();
            if refused.is_empty() {
                break;
            }
            for t in refused {
                lists.remove(&t);
            }
        }
        let mut result = ConstLists { shared: lists, ..ConstLists::default() };
        if candidates.len() > result.shared.len() || candidates.values().any(|l| l.values() >= COPY_MIN_VALUES) {
            Self::copied_lists(func, &candidates, &children, &mut scan, &mut result);
        }
        result
    }

    /// Fill `result.copied` with the outermost large `candidates` whose inner lists have no other
    /// holder, so one copy of static data builds the whole literal.
    fn copied_lists<'m>(
        func: &'m lir::LinFunction,
        candidates: &HashMap<lir::Temp, ConstList>,
        children: &[(lir::Temp, Vec<lir::Temp>)],
        scan: &mut ReadScan<'m>,
        result: &mut ConstLists,
    ) {
        let uses = scan.uses(func);
        let held_once = |t: &lir::Temp| !uses.escaping.contains(t) && uses.of.get(t).is_some_and(|u| u.len() == 1);
        // Lists are built before the lists that hold them.
        let mut whole: HashSet<lir::Temp> = HashSet::new();
        for (t, held) in children {
            if held.iter().all(|h| whole.contains(h) && held_once(h)) {
                whole.insert(*t);
            }
        }
        for (t, held) in children.iter().rev() {
            if result.inside_copied.contains(t) {
                result.inside_copied.extend(held.iter().copied());
            } else if whole.contains(t) && !result.shared.contains_key(t) && candidates[t].values() >= COPY_MIN_VALUES {
                result.copied.insert(*t, candidates[t].clone());
                result.inside_copied.extend(held.iter().copied());
            }
        }
    }

    /// The little-endian bytes of `elements`, when each is a literal constant of `elem_ty`.
    fn scalar_bytes(elem_ty: &Type, elements: &[lir::Temp], consts: &HashMap<lir::Temp, &lir::Const>) -> Option<Vec<u8>> {
        let mut bytes = Vec::new();
        for e in elements {
            match consts.get(e) {
                Some(lir::Const::Int(v, ty)) if ty == elem_ty && !matches!(elem_ty, Type::Float32 | Type::Float64) => {
                    bytes.extend_from_slice(&v.to_le_bytes()[..Self::flat_elem_bytes(elem_ty)])
                }
                Some(lir::Const::Float(v, ty)) if ty == elem_ty => match elem_ty {
                    Type::Float32 => bytes.extend_from_slice(&(*v as f32).to_ne_bytes()),
                    _ => bytes.extend_from_slice(&v.to_ne_bytes()),
                },
                _ => return None,
            }
        }
        Some(bytes)
    }

    /// A new writable list of the contents of `list`.
    pub(crate) fn copy_const_list(&mut self, list: &ConstList) -> inkwell::values::BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let copy = self.get_or_declare_fn("lin_array_copy_static", ptr_ty.fn_type(&[ptr_ty.into()], false));
        let data = self.const_list_global(list);
        self.builder.call(copy, &[data.into()], "ir_copy").try_as_basic_value().unwrap_basic()
    }

    /// The immortal global holding `list`, and everything in it.
    pub(crate) fn const_list_global(&self, list: &ConstList) -> inkwell::values::PointerValue<'ctx> {
        match list {
            ConstList::Str(s) => self.compile_string_lit(s).into_pointer_value(),
            ConstList::Flat { elem_ty, bytes } => {
                let (tag, width) = if Self::is_flat_scalar(elem_ty) {
                    (self.flat_elem_tag(elem_ty), Self::flat_elem_bytes(elem_ty))
                } else {
                    (0xFF, 1)
                };
                self.const_array_global(tag, width, bytes)
            }
            ConstList::Tagged(elements) => {
                let i8_ty = self.context.i8_type();
                let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
                let slot_ty = self.context.struct_type(&[i8_ty.into(), i8_ty.array_type(7).into(), ptr_ty.into()], false);
                let slots: Vec<_> = elements
                    .iter()
                    .map(|element| {
                        let tag = if matches!(element, ConstList::Str(_)) { TAG_STR } else { TAG_ARRAY };
                        let value = self.const_list_global(element);
                        slot_ty.const_named_struct(&[
                            i8_ty.const_int(tag as u64, false).into(),
                            i8_ty.array_type(7).const_zero().into(),
                            value.into(),
                        ])
                    })
                    .collect();
                let data = slot_ty.const_array(&slots);
                let global = self.module.add_global(data.get_type(), None, "__imm_list_data");
                global.set_constant(!self.program_freezes());
                global.set_initializer(&data);
                global.set_linkage(inkwell::module::Linkage::Internal);
                global.set_unnamed_addr(true);
                global.set_alignment(8);
                self.const_list_header(0xFF, elements.len() as u64, global.as_pointer_value(), "__imm_list")
            }
        }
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
        hdr.set_constant(!self.program_freezes());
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

    /// Mark the loop closed by back edge `br` as one which usually runs a few times.
    pub(crate) fn mark_loop_short(&self, br: inkwell::values::InstructionValue<'ctx>) {
        use inkwell::values::AsValueRef;
        let hint = self.context.metadata_node(&[self.context.metadata_string(SHORT_LOOP).into()]);
        let id = self.context.metadata_node(&[self.context.metadata_string("loop").into(), hint.into()]);
        unsafe {
            llvm_sys::core::LLVMReplaceMDNodeOperandWith(id.as_value_ref(), 0, llvm_sys::core::LLVMValueAsMetadata(id.as_value_ref()));
        }
        let _ = br.set_metadata(id, self.context.get_kind_id("llvm.loop"));
    }

    /// Tell IRCE to leave the loops marked short alone, with the tag it puts on a loop it has
    /// already split. To be run between the pipeline and IRCE.
    pub(crate) fn exempt_short_loops_from_irce(&self) {
        let loop_kind = self.context.get_kind_id("llvm.loop");
        let split_kind = self.context.get_kind_id("loop_constrainer.loop.clone");
        for function in self.module.get_functions() {
            for block in function.get_basic_blocks() {
                let Some(terminator) = block.get_terminator() else { continue };
                let Some(id) = terminator.get_metadata(loop_kind) else { continue };
                let named = |property: &inkwell::values::BasicMetadataValueEnum<'ctx>| {
                    let inkwell::values::BasicMetadataValueEnum::MetadataValue(node) = property else { return false };
                    node.get_node_values().into_iter().flatten().next().is_some_and(|name| {
                        matches!(name, inkwell::values::BasicMetadataValueEnum::MetadataValue(name)
                            if name.get_string_value().is_some_and(|s| s == SHORT_LOOP.as_bytes()))
                    })
                };
                let short = id.get_node_values().into_iter().flatten().skip(1).any(|property| named(&property));
                if short {
                    let _ = terminator.set_metadata(self.context.metadata_node(&[]), split_kind);
                }
            }
        }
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

    /// Ask LLVM to run `count` vector iterations of the loop closed by `br` at a time.
    pub(crate) fn mark_loop_interleave(&self, br: inkwell::values::InstructionValue<'ctx>, count: u32) {
        use inkwell::values::AsValueRef;
        let n = self.context.i32_type().const_int(count as u64, false);
        let hint = self.context.metadata_node(&[self.context.metadata_string("llvm.loop.interleave.count").into(), n.into()]);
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

    /// A constant immortal `LinArray` header over `data`.
    fn const_list_header(&self, elem_tag: u8, len: u64, data: inkwell::values::PointerValue<'ctx>, name: &str) -> inkwell::values::PointerValue<'ctx> {
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let init = self.context.const_struct(
            &[
                i32_ty.const_int(IMMORTAL_RC as u64, false).into(),
                i8_ty.const_int(elem_tag as u64, false).into(),
                i8_ty.array_type(3).const_zero().into(),
                i64_ty.const_int(len, false).into(),
                i64_ty.const_int(len, false).into(),
                data.into(),
                i64_ty.const_zero().into(),
                ptr_ty.const_null().into(),
                ptr_ty.const_null().into(),
                ptr_ty.const_null().into(),
            ],
            false,
        );
        let global = self.module.add_global(init.get_type(), None, name);
        global.set_constant(!self.program_freezes());
        global.set_initializer(&init);
        global.set_linkage(inkwell::module::Linkage::Internal);
        global.set_unnamed_addr(true);
        global.set_alignment(8);
        global.as_pointer_value()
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
        let ptr = self.const_list_header(elem_tag, len, data_ptr, &name);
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
