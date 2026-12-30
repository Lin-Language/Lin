//! Code for [`lin_ir::ir::Instruction::PrefetchChain`]: compute the address a later turn of a loop
//! will read and fetch it. The computation is separate from the loop's own: it has wrapping
//! arithmetic, checks every index against its list, and on a failed check goes on without the hint.

use super::builder_ext::BuilderExt;
use super::Codegen;
use inkwell::values::{BasicValueEnum, InstructionValue, IntValue, PointerValue};
use inkwell::{AddressSpace, IntPredicate};
use lin_check::types::Type;
use lin_ir::ir::{BlockId, HintNode, LinFunction, Temp};
use lin_parse::ast::BinOp;
use std::collections::HashMap;

/// A list read by a hint takes at least this many bytes: a smaller one stays in cache, where the
/// hint only costs time.
const MIN_BYTES: u64 = 256 * 1024;

/// What a hint needs of a list's header, one of each kind for each loop.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum HintUse {
    /// The list a hint fetches from: one too small to hint counts as empty.
    Target,
    /// A list of integers read on the way: one stored otherwise than its type says counts as empty.
    Read,
    /// A list of record pointers: one repacked inline counts as empty.
    Records,
}

/// The loop a hint is in: the block it is entered from, and that block's end.
pub(crate) type HintLoop<'ctx> = (BlockId, InstructionValue<'ctx>);

/// The data pointer and usable length of lists whose headers were read on the way into a loop.
pub(crate) type HintLists<'ctx> = HashMap<(BlockId, Temp, HintUse), (PointerValue<'ctx>, IntValue<'ctx>)>;

impl<'ctx> Codegen<'ctx> {
    /// Emit the hint for element `nodes[index]` of the list `nodes[list]`. `value` gives the LLVM
    /// value of a temp, `global` that of a module global.
    pub(crate) fn compile_ir_prefetch_chain(
        &mut self,
        nodes: &[HintNode],
        list: usize,
        index: usize,
        func: &LinFunction,
        entry: Option<HintLoop<'ctx>>,
        lists: &mut HintLists<'ctx>,
        value: &dyn Fn(Temp) -> Option<BasicValueEnum<'ctx>>,
        global: &mut dyn FnMut(&mut Self, usize, &Type) -> BasicValueEnum<'ctx>,
    ) {
        let Some(start) = self.builder.get_insert_block() else { return };
        let done = self.context.append_basic_block(start.get_parent().unwrap(), "hint_done");
        let mut hint = Hint { nodes, func, entry, lists, built: HashMap::new(), value, global, done };
        // The list comes first, so that a small one is left out before anything is computed for it.
        if let Some((data, elem_ty)) = self.hint_elements(&mut hint, list, true) {
            if let Some(at) = self.hint_index(&mut hint, index) {
                let elem = self.llvm_type(&elem_ty);
                let address = unsafe { self.builder.gep(elem, data.0, &[at], "hint_p") };
                self.hint_in_range(&hint, at, data.1);
                self.emit_prefetch(address);
            }
        }
        self.builder.unconditional_branch(done);
        self.builder.position_at_end(done);
    }

    fn emit_prefetch(&mut self, address: PointerValue<'ctx>) {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i32_ty = self.context.i32_type();
        let prefetch = inkwell::intrinsics::Intrinsic::find("llvm.prefetch")
            .and_then(|i| i.get_declaration(&self.module, &[ptr_ty.into()]))
            .expect("llvm.prefetch");
        // read, keep in all cache levels, data cache
        let args = [address.into(), i32_ty.const_zero().into(), i32_ty.const_int(3, false).into(), i32_ty.const_int(1, false).into()];
        self.builder.call(prefetch, &args, "");
    }

    /// Go on only if `holds`; otherwise drop the hint.
    fn hint_require(&mut self, hint: &Hint<'_, 'ctx>, holds: IntValue<'ctx>) {
        let function = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let next = self.context.append_basic_block(function, "hint_next");
        self.builder.conditional_branch(holds, next, hint.done);
        self.builder.position_at_end(next);
    }

    fn hint_in_range(&mut self, hint: &Hint<'_, 'ctx>, at: IntValue<'ctx>, len: IntValue<'ctx>) {
        let inside = self.builder.int_compare(IntPredicate::ULT, at, len, "hint_in");
        self.hint_require(hint, inside);
    }

    /// The data pointer and usable length of `nodes[list]`, read once on the way into the loop.
    /// `None` when the list is not one from outside the loop, or the loop may change headers.
    fn hint_fixed(&mut self, hint: &mut Hint<'_, 'ctx>, list: usize, kind: HintUse) -> Option<(PointerValue<'ctx>, IntValue<'ctx>)> {
        let (block, end) = hint.entry?;
        let HintNode::Value(t) = hint.nodes[list] else { return None };
        if let Some(&found) = hint.lists.get(&(block, t, kind)) {
            return Some(found);
        }
        let Type::Array(elem) = hint.func.temp_types.get(&t)? else { return None };
        let BasicValueEnum::PointerValue(header) = (hint.value)(t)? else { return None };
        let size = match kind {
            HintUse::Target => Some(Self::hint_size(elem)?),
            _ => None,
        };
        let inside = self.builder.get_insert_block()?;
        self.builder.position_before(&end);
        let (i8_ty, i64_ty) = (self.context.i8_type(), self.context.i64_type());
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        // A null list, a module `val` not yet initialised, is read as one of no elements.
        let null = self.builder.build_is_null(header, "hint_null").unwrap();
        let empty = self.empty_list_header();
        let header = self.builder.build_select(null, empty, header, "hint_header").unwrap().into_pointer_value();
        let at = |s: &mut Self, off: u64| unsafe { s.builder.gep(i8_ty, header, &[i64_ty.const_int(off, false)], "hint_hdr") };
        let len_p = at(self, 8);
        let len = self.builder.load(i64_ty, len_p, "hint_once_len").into_int_value();
        let usable = match size {
            Some(size) => self.builder.int_compare(IntPredicate::UGE, len, i64_ty.const_int(MIN_BYTES / size, false), "hint_long"),
            None => {
                let wanted = if kind == HintUse::Records { 0xFD } else { u64::from(self.flat_elem_tag(elem)) };
                let tag_p = at(self, 4);
                let tag = self.builder.load(i8_ty, tag_p, "hint_tag").into_int_value();
                self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(wanted, false), "hint_packed")
            }
        };
        let limit = self.builder.build_select(usable, len, i64_ty.const_zero(), "hint_limit").unwrap().into_int_value();
        let data_p = at(self, 24);
        let data = self.builder.load(ptr_ty, data_p, "hint_data").into_pointer_value();
        self.builder.position_at_end(inside);
        // Positioning before an instruction takes its location.
        match self.current_dbg_loc.get() {
            Some(location) => self.builder.set_current_debug_location(location),
            None => self.builder.unset_current_debug_location(),
        }
        hint.lists.insert((block, t, kind), (data, limit));
        Some((data, limit))
    }

    /// The data pointer and length of the list `nodes[list]`, and its element type.
    fn hint_elements(
        &mut self,
        hint: &mut Hint<'_, 'ctx>,
        list: usize,
        only_large: bool,
    ) -> Option<((PointerValue<'ctx>, IntValue<'ctx>), Type)> {
        let kind = if only_large { HintUse::Target } else { HintUse::Read };
        if let Some(found) = self.hint_fixed(hint, list, kind) {
            let Type::Array(elem) = self.hint_type(hint, list)? else { return None };
            return Some((found, *elem));
        }
        let BasicValueEnum::PointerValue(header) = self.hint_value(hint, list)? else { return None };
        let elem_ty = match self.hint_type(hint, list)? {
            Type::Array(elem) => *elem,
            _ => return None,
        };
        let i64_ty = self.context.i64_type();
        let i8_ty = self.context.i8_type();
        let there = self.builder.build_is_not_null(header, "hint_list").unwrap();
        self.hint_require(hint, there);
        let at = |s: &mut Self, off: u64| unsafe { s.builder.gep(i8_ty, header, &[i64_ty.const_int(off, false)], "hint_hdr") };
        let len_p = at(self, 8);
        let len = self.builder.load(i64_ty, len_p, "hint_len").into_int_value();
        if only_large {
            let size = Self::hint_size(&elem_ty)?;
            let long = self.builder.int_compare(IntPredicate::UGE, len, i64_ty.const_int(MIN_BYTES / size, false), "hint_long");
            self.hint_require(hint, long);
        }
        if !only_large {
            // The loop may never read this list, so its storage is not taken on trust: elements
            // narrower than the type says would be read past the end.
            let tag_p = at(self, 4);
            let tag = self.builder.load(i8_ty, tag_p, "hint_tag").into_int_value();
            let wanted = i8_ty.const_int(u64::from(self.flat_elem_tag(&elem_ty)), false);
            let same = self.builder.int_compare(IntPredicate::EQ, tag, wanted, "hint_packed");
            self.hint_require(hint, same);
        }
        let data_p = at(self, 24);
        let data = self.builder.load(self.context.ptr_type(AddressSpace::default()), data_p, "hint_data").into_pointer_value();
        Some(((data, len), elem_ty))
    }

    /// Read a list or integer field of the packed record at `record`.
    fn hint_field(
        &mut self,
        record: PointerValue<'ctx>,
        fields: &indexmap::IndexMap<String, Type>,
        field: &str,
    ) -> Option<BasicValueEnum<'ctx>> {
        let ty = fields.get(field)?;
        if !matches!(ty, Type::Array(_)) && !ty.is_integer() {
            return None;
        }
        let offset = self.context.i64_type().const_int(Self::sealed_field_layout(fields, field).0, false);
        let address = unsafe { self.builder.gep(self.context.i8_type(), record, &[offset], "hint_fp") };
        let ty = self.llvm_type(ty);
        Some(self.builder.load(ty, address, "hint_field"))
    }

    fn hint_size(elem: &Type) -> Option<u64> {
        Some(match elem {
            Type::Int8 | Type::UInt8 => 1,
            Type::Int16 | Type::UInt16 => 2,
            Type::Int32 | Type::UInt32 | Type::Float32 => 4,
            Type::Int64 | Type::UInt64 | Type::Float64 => 8,
            _ => return None,
        })
    }

    fn hint_type(&self, hint: &Hint<'_, 'ctx>, node: usize) -> Option<Type> {
        Some(match &hint.nodes[node] {
            HintNode::Value(t) => hint.func.temp_types.get(t)?.clone(),
            HintNode::Int(_, ty) | HintNode::Global(_, ty) | HintNode::Cell(_, ty) | HintNode::Binary { ty, .. } => ty.clone(),
            HintNode::Coerce { to, .. } => to.clone(),
            HintNode::Field { result_ty, .. } | HintNode::ElemField { result_ty, .. } => result_ty.clone(),
            HintNode::Load { list_ty: Type::Array(elem), .. } => (**elem).clone(),
            HintNode::Load { .. } => return None,
        })
    }

    /// `nodes[node]` as an index: 64 bits, by the signedness of its type.
    fn hint_index(&mut self, hint: &mut Hint<'_, 'ctx>, node: usize) -> Option<IntValue<'ctx>> {
        let BasicValueEnum::IntValue(v) = self.hint_value(hint, node)? else { return None };
        let ty = self.hint_type(hint, node)?;
        Some(self.hint_resize(v, &ty, self.context.i64_type()))
    }

    fn hint_resize(&mut self, v: IntValue<'ctx>, from: &Type, to: inkwell::types::IntType<'ctx>) -> IntValue<'ctx> {
        let (have, want) = (v.get_type().get_bit_width(), to.get_bit_width());
        if have == want {
            v
        } else if have > want {
            self.builder.int_truncate(v, to, "hint_narrow")
        } else if from.is_unsigned() {
            self.builder.int_z_extend(v, to, "hint_wide")
        } else {
            self.builder.int_s_extend(v, to, "hint_wide")
        }
    }

    fn hint_value(&mut self, hint: &mut Hint<'_, 'ctx>, node: usize) -> Option<BasicValueEnum<'ctx>> {
        if let Some(&v) = hint.built.get(&node) {
            return Some(v);
        }
        let built = match hint.nodes[node].clone() {
            HintNode::Value(t) => (hint.value)(t)?,
            HintNode::Int(v, ty) => match self.llvm_type(&ty) {
                inkwell::types::BasicTypeEnum::IntType(t) => t.const_int(v as u64, false).into(),
                _ => return None,
            },
            HintNode::Global(slot, ty) => (hint.global)(self, slot, &ty),
            HintNode::Cell(cell, ty) => {
                let BasicValueEnum::PointerValue(at) = (hint.value)(cell)? else { return None };
                let llvm_ty = self.llvm_type(&ty);
                self.builder.load(llvm_ty, at, "hint_cell")
            }
            HintNode::Binary { op, lhs, rhs, ty } => {
                let inkwell::types::BasicTypeEnum::IntType(to) = self.llvm_type(&ty) else { return None };
                let mut operand = |s: &mut Self, node: usize| {
                    let BasicValueEnum::IntValue(v) = s.hint_value(hint, node)? else { return None };
                    let from = s.hint_type(hint, node)?;
                    Some(s.hint_resize(v, &from, to))
                };
                let (l, r) = (operand(self, lhs)?, operand(self, rhs)?);
                match op {
                    BinOp::Add => self.builder.int_add(l, r, "hint_add").into(),
                    BinOp::Sub => self.builder.int_sub(l, r, "hint_sub").into(),
                    BinOp::Mul => self.builder.int_mul(l, r, "hint_mul").into(),
                    _ => return None,
                }
            }
            HintNode::Coerce { src, from, to } => {
                let BasicValueEnum::IntValue(v) = self.hint_value(hint, src)? else { return None };
                let inkwell::types::BasicTypeEnum::IntType(to) = self.llvm_type(&to) else { return None };
                self.hint_resize(v, &from, to).into()
            }
            HintNode::Load { list, index, .. } => {
                let ((data, len), elem_ty) = self.hint_elements(hint, list, false)?;
                if !elem_ty.is_integer() {
                    return None;
                }
                let at = self.hint_index(hint, index)?;
                self.hint_in_range(hint, at, len);
                let elem = self.llvm_type(&elem_ty);
                let address = unsafe { self.builder.gep(elem, data, &[at], "hint_p") };
                self.builder.load(elem, address, "hint_get")
            }
            HintNode::Field { object, field, obj_ty: _, result_ty: _ } => {
                let fields = hint.repr(object)?.packed_struct_fields()?.clone();
                let BasicValueEnum::PointerValue(record) = self.hint_value(hint, object)? else { return None };
                let there = self.builder.build_is_not_null(record, "hint_record").unwrap();
                self.hint_require(hint, there);
                self.hint_field(record, &fields, &field)?
            }
            HintNode::ElemField { list, index, field, .. } => {
                let fields = hint.repr(list)?.packed_sealed_array_layout()?.clone();
                let at = self.hint_index(hint, index)?;
                let i64_ty = self.context.i64_type();
                let ptr_ty = self.context.ptr_type(AddressSpace::default());
                let data = match self.hint_fixed(hint, list, HintUse::Records) {
                    Some((data, limit)) => {
                        self.hint_in_range(hint, at, limit);
                        data
                    }
                    None => {
                        let BasicValueEnum::PointerValue(header) = self.hint_value(hint, list)? else { return None };
                        let i8_ty = self.context.i8_type();
                        let there = self.builder.build_is_not_null(header, "hint_list").unwrap();
                        self.hint_require(hint, there);
                        let header_at = |s: &mut Self, off: u64| unsafe { s.builder.gep(i8_ty, header, &[i64_ty.const_int(off, false)], "hint_hdr") };
                        let len_p = header_at(self, 8);
                        let len = self.builder.load(i64_ty, len_p, "hint_len").into_int_value();
                        self.hint_in_range(hint, at, len);
                        // Only the list of record pointers: a list repacked inline is left alone.
                        let tag_p = header_at(self, 4);
                        let tag = self.builder.load(i8_ty, tag_p, "hint_tag").into_int_value();
                        let pointers = self.builder.int_compare(IntPredicate::EQ, tag, i8_ty.const_int(0xFD, false), "hint_fd");
                        self.hint_require(hint, pointers);
                        let data_p = header_at(self, 24);
                        self.builder.load(ptr_ty, data_p, "hint_data").into_pointer_value()
                    }
                };
                let slot = unsafe { self.builder.gep(ptr_ty, data, &[at], "hint_slot") };
                let record = self.builder.load(ptr_ty, slot, "hint_record").into_pointer_value();
                // A list allocated at its length has empty slots until the program fills them.
                let filled = self.builder.build_is_not_null(record, "hint_filled").unwrap();
                self.hint_require(hint, filled);
                self.hint_field(record, &fields, &field)?
            }
        };
        hint.built.insert(node, built);
        Some(built)
    }
}

struct Hint<'a, 'ctx> {
    nodes: &'a [HintNode],
    func: &'a LinFunction,
    entry: Option<HintLoop<'ctx>>,
    lists: &'a mut HintLists<'ctx>,
    built: HashMap<usize, BasicValueEnum<'ctx>>,
    value: &'a dyn Fn(Temp) -> Option<BasicValueEnum<'ctx>>,
    global: &'a mut dyn FnMut(&mut Codegen<'ctx>, usize, &Type) -> BasicValueEnum<'ctx>,
    done: inkwell::basic_block::BasicBlock<'ctx>,
}

impl Hint<'_, '_> {
    /// The representation of a list or record which the loop has from outside.
    fn repr(&self, node: usize) -> Option<lin_ir::repr::Repr> {
        match self.nodes[node] {
            HintNode::Value(t) => Some(self.func.repr_of(t)),
            _ => None,
        }
    }
}
