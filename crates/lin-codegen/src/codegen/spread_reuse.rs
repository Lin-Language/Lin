//! Extending a list or map in place instead of copying it (PERFORMANCE.md § Lists and maps).
//!
//! `[...acc, x]` and `{ ...acc, [k]: v }` consume `acc` when it is released right after the build,
//! or when the result overwrites the variable holding it. Such a build first asks the runtime for
//! `acc` itself (`lin_array_take`, `lin_map_take`), which hands it over only when its count is
//! exactly the references about to go; otherwise the literal copies as usual. As with string
//! appends, counting is unchanged, so no pass and no verifier sees a difference.
//!
//! A record built from the fields of another of its layout (`{ ...acc, n: acc["n"] + 1 }`) writes
//! into that record on the same terms; the test is emitted inline (`record_reuse_or_build`).

use std::collections::{HashMap, HashSet};

use inkwell::values::{BasicValueEnum, FunctionValue, GlobalValue, IntValue, PointerValue};
use inkwell::AddressSpace;
use lin_check::typed_ir::ObjEntry;
use lin_check::types::Type;
use lin_ir::ir as lir;
use lin_ir::ir::Instruction;
use lin_ir::liveness::{instr_use_def, terminator_uses, Liveness};

use super::builder_ext::BuilderExt;
use super::string_append::{alias_step, follow, members_of, reach_of, root_of, Slot};
use super::types::{FieldSlot, PtrSlot, SlotStore};
use super::Codegen;

pub(crate) struct Reuse {
    /// How many references to the first part are released right after the build.
    pub(crate) releases: u32,
    pub(crate) slot: Option<Slot>,
}

/// The first part of a build that copies it (a list or map literal opening with a spread of its own
/// type, `append`, `concat`), and the rest of its operands.
fn spread_build(func: &lir::LinFunction, ins: &Instruction) -> Option<(lir::Temp, lir::Temp, Vec<lir::Temp>)> {
    let (dst, first, rest) = match ins {
        Instruction::MakeArray { dst, elements, spreads, .. } => {
            let (at, first) = *spreads.first()?;
            // A list written in front of its one spread is appended to it and then moved.
            let in_front = spreads.len() == 1 && at == elements.len();
            if (at != 0 && !in_front) || !matches!(func.temp_types.get(&dst), Some(Type::Array(_))) {
                return None;
            }
            let rest = spreads[1..].iter().map(|(_, t)| *t).chain(elements.iter().copied()).collect();
            (*dst, first, rest)
        }
        Instruction::MakeObject { dst, fields, spreads, computed_fields, order, .. } => {
            let Some(ObjEntry::Spread(i)) = order.first() else { return None };
            if !matches!(func.temp_types.get(dst), Some(Type::Map { .. })) {
                return None;
            }
            let first = spreads[*i];
            let rest = fields
                .iter()
                .map(|(_, t)| *t)
                .chain(spreads.iter().enumerate().filter(|(j, _)| j != i).map(|(_, t)| *t))
                .chain(computed_fields.iter().flat_map(|(k, v)| [*k, *v]))
                .collect();
            (*dst, first, rest)
        }
        Instruction::CallIntrinsic { dst, intrinsic: lir::Intrinsic::ArrayAppend | lir::Intrinsic::ArrayPrepend | lir::Intrinsic::ArrayConcat, args, .. } => {
            let [list, other] = args.as_slice() else { return None };
            return Some((*dst, *list, vec![*other]));
        }
        // An `omit` cuts its map down; the other argument names the keys.
        Instruction::CallIntrinsic { dst, intrinsic: lir::Intrinsic::MapOmit, args, .. } => (*dst, args[0], vec![args[1]]),
        // A `take`, `drop` or `slice` cuts its list down; the other arguments are its bounds.
        Instruction::CallIntrinsic { dst, intrinsic, args, .. } if is_one_range(intrinsic) => (*dst, args[0], Vec::new()),
        _ => return None,
    };
    (func.temp_types.get(&first) == func.temp_types.get(&dst)).then_some((dst, first, rest))
}

pub(crate) fn is_one_range(intrinsic: &lir::Intrinsic) -> bool {
    matches!(intrinsic, lir::Intrinsic::ListJoined { second: lir::ListRange::Absent, reversed: false, .. })
}

/// The builds of `func` that may extend their first part in place, keyed by their result.
pub(crate) fn plans(func: &lir::LinFunction) -> HashMap<lir::Temp, Reuse> {
    let mut out = HashMap::new();
    if !func.blocks.iter().any(|b| b.instructions.iter().any(|i| spread_build(func, i).is_some())) {
        return out;
    }
    // Aliases, without the conversions that copy a list into another representation.
    let source: HashMap<lir::Temp, lir::Temp> = func
        .blocks
        .iter()
        .flat_map(|b| &b.instructions)
        .filter_map(|i| match i {
            Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } => Some((*dst, *src)),
            Instruction::Coerce { dst, src, .. } => Some((*dst, *src)),
            _ => None,
        })
        .collect();
    let liveness = Liveness::compute(func);
    for block in &func.blocks {
        for (at, ins) in block.instructions.iter().enumerate() {
            let Some((result, first, rest)) = spread_build(func, ins) else { continue };
            // The type of the value being extended; `concat` hands it back boxed.
            let ty = func.temp_types.get(&first);
            let same = |t: lir::Temp| func.temp_types.get(&t) == ty;
            let root = root_of(first, &source, same);
            let origin = root_of(first, &source, |_| true);
            let members = members_of(func, root, same);
            let mut joins = HashSet::new();
            let (releases, slot) =
                follow(func, block, at + 1, result, &members, &mut joins, |t| Some(t) == ty);
            let slot = slot.filter(|s| !matches!(s, Slot::BoxCell(_) | Slot::BoxGlobal(_)));
            let cut = matches!(ins, Instruction::CallIntrinsic { intrinsic, .. }
                if is_one_range(intrinsic) || matches!(intrinsic, lir::Intrinsic::MapOmit));
            let accumulator = match slot {
                // A list or map cut down needs only to be dead after this.
                None if cut => releases > 0,
                // With no variable to overwrite, only a loop's or branch's merged value is one.
                None => releases > 0
                    && func.blocks.iter().flat_map(|b| &b.instructions).any(|i| matches!(i, Instruction::Phi { dst, .. } if *dst == root)),
                Some(Slot::TailParam(_)) => true,
                Some(_) => !func.params.iter().any(|(t, _)| *t == root),
            };
            if !accumulator {
                continue;
            }
            // No other operand may be the old value, and nothing may read it again: it has changed.
            let reach = reach_of(func, origin, &joins);
            let read = rest.iter().any(|t| reach.contains(t))
                || block.instructions[at + 1..]
                    .iter()
                    .filter(|i| !matches!(i, Instruction::Release { .. }))
                    .flat_map(|i| instr_use_def(i).0)
                    .chain(terminator_uses(&block.terminator))
                    .chain(liveness.live_out.get(&block.id).into_iter().flat_map(|live| live.iter()))
                    .any(|t| reach.contains(&t));
            if !read {
                out.insert(result, Reuse { releases, slot });
            }
        }
    }
    out
}

/// A record literal that may be written into a record that dies at this build.
pub(crate) struct RecordReuse {
    /// A record the fields are read from; `None` for the one the result replaces in its list.
    pub(crate) source: Option<lir::Temp>,
    pub(crate) reuse: Reuse,
    /// Fields that are given the value they already hold.
    pub(crate) unchanged: HashSet<String>,
}

fn is_scalar(ty: Option<&Type>) -> bool {
    ty.is_some_and(|t| t.is_numeric() || matches!(t, Type::Bool | Type::Null))
}

/// The result of a field read straight out of a list element.
fn element_read(ins: &Instruction) -> Option<lir::Temp> {
    match ins {
        Instruction::SealedArrayFieldGet { dst, .. } | Instruction::BoxedArrayFieldGet { dst, .. } => Some(*dst),
        _ => None,
    }
}

/// Every heap value that may point into the record `reach` names: its fields, and theirs.
fn views_of(func: &lir::LinFunction, reach: &HashSet<lir::Temp>, elements: bool) -> HashSet<lir::Temp> {
    let mut views: HashSet<lir::Temp> = func
        .blocks
        .iter()
        .flat_map(|b| &b.instructions)
        .filter_map(|i| element_read(i).filter(|_| elements))
        .filter(|dst| !is_scalar(func.temp_types.get(dst)))
        .collect();
    loop {
        let before = views.len();
        for ins in func.blocks.iter().flat_map(|b| &b.instructions) {
            let (dst, src) = match ins {
                Instruction::FieldGet { dst, object, .. } | Instruction::Index { dst, object, .. } => (*dst, *object),
                Instruction::Phi { dst, incomings, .. } => {
                    match incomings.iter().find(|(t, _)| views.contains(t)) {
                        Some((t, _)) => (*dst, *t),
                        None => continue,
                    }
                }
                Instruction::CloneBox { .. } => continue,
                _ => match alias_step(ins) {
                    Some((dst, src)) if views.contains(&src) => (dst, src),
                    _ => continue,
                },
            };
            if (reach.contains(&src) || views.contains(&src)) && !is_scalar(func.temp_types.get(&dst)) {
                views.insert(dst);
            }
        }
        if views.len() == before {
            return views;
        }
    }
}

/// The record literals of `func` that may be written into a record they take fields from.
pub(crate) fn record_plans(func: &lir::LinFunction) -> HashMap<lir::Temp, RecordReuse> {
    let mut out = HashMap::new();
    let reads: HashMap<lir::Temp, (lir::Temp, &str)> = func
        .blocks
        .iter()
        .flat_map(|b| &b.instructions)
        .filter_map(|i| match i {
            Instruction::FieldGet { dst, object, field, .. } => Some((*dst, (*object, field.as_str()))),
            _ => None,
        })
        .collect();
    let element_reads: HashSet<lir::Temp> = func.blocks.iter().flat_map(|b| &b.instructions).filter_map(element_read).collect();
    if reads.is_empty() && element_reads.is_empty() {
        return out;
    }
    let source: HashMap<lir::Temp, lir::Temp> = func.blocks.iter().flat_map(|b| &b.instructions).filter_map(alias_step).collect();
    let mut liveness = None;
    for block in &func.blocks {
        for (at, ins) in block.instructions.iter().enumerate() {
            let Instruction::MakeObject { dst, fields, spreads, computed_fields, ty, stack: false, .. } = ins else { continue };
            if !spreads.is_empty() || !computed_fields.is_empty() || func.repr_of(*dst).packed_struct_fields().is_none() {
                continue;
            }
            let Type::Object { fields: layout, .. } = ty else { continue };
            let record = fields.iter().filter_map(|(_, t)| reads.get(t)).map(|(x, _)| *x).find(|x| {
                func.repr_of(*x).is_packed_pointer()
                    && matches!(func.temp_types.get(x), Some(Type::Object { fields: of, .. }) if Type::same_layout(of, layout))
            });
            let mut joins = HashSet::new();
            let (releases, slot, reach) = match record {
                Some(x) => {
                    let ty = func.temp_types.get(&x);
                    let same = |t: lir::Temp| func.temp_types.get(&t) == ty;
                    let root = root_of(x, &source, same);
                    let origin = root_of(x, &source, |_| true);
                    let members = members_of(func, root, same);
                    let (releases, slot) = follow(func, block, at + 1, *dst, &members, &mut joins, |t| Some(t) == ty);
                    let accumulator = match slot {
                        None => releases > 0,
                        Some(Slot::BoxCell(_) | Slot::BoxGlobal(_) | Slot::MapEntry { .. }) => false,
                        Some(Slot::TailParam(_) | Slot::Element { .. }) => true,
                        Some(_) => !func.params.iter().any(|(t, _)| *t == root),
                    };
                    if !accumulator {
                        continue;
                    }
                    (releases, slot, reach_of(func, origin, &joins))
                }
                // Reading an element's fields takes no record out of the list, so the one the result
                // overwrites is looked for in the list.
                None => {
                    if !fields.iter().any(|(_, t)| element_reads.contains(t)) {
                        continue;
                    }
                    let (_, slot) = follow(func, block, at + 1, *dst, &[], &mut joins, |_| false);
                    if !matches!(slot, Some(Slot::Element { .. })) {
                        continue;
                    }
                    (0, slot, HashSet::new())
                }
            };
            let views = views_of(func, &reach, matches!(slot, Some(Slot::Element { .. })));
            let old = |t: &lir::Temp| reach.contains(t) || views.contains(t);
            let liveness = liveness.get_or_insert_with(|| Liveness::compute(func));
            let read = fields.iter().any(|(_, t)| reach.contains(t))
                || block.instructions[at + 1..]
                    .iter()
                    .filter(|i| !matches!(i, Instruction::Release { .. }))
                    .flat_map(|i| instr_use_def(i).0)
                    .chain(terminator_uses(&block.terminator))
                    .chain(liveness.live_out.get(&block.id).into_iter().flat_map(|s| s.iter()))
                    .any(|t| old(&t));
            if read {
                continue;
            }
            // A field read in this block with nothing since that could write it is what `x` still holds.
            let mut since = HashSet::new();
            for i in block.instructions[..at].iter().rev() {
                match i {
                    Instruction::FieldGet { dst, .. } => {
                        since.insert(*dst);
                    }
                    Instruction::Const { .. }
                    | Instruction::Binary { .. }
                    | Instruction::Unary { .. }
                    | Instruction::Copy { .. }
                    | Instruction::Bind { .. }
                    | Instruction::Retain { .. }
                    | Instruction::DebugDeclare { .. } => {}
                    _ => break,
                }
            }
            let unchanged = fields
                .iter()
                .enumerate()
                .filter(|(n, (key, t))| {
                    since.contains(t)
                        && reads.get(t).is_some_and(|(o, f)| reach.contains(o) && f == key)
                        && !lin_ir::rc_insert::record_literal_field_moves(func, *dst, fields, *n)
                })
                .map(|(_, (key, _))| key.clone())
                .collect();
            out.insert(*dst, RecordReuse { source: record, reuse: Reuse { releases, slot }, unchanged });
        }
    }
    out
}

/// The record to write into, and what shows that only the references about to go hold it.
pub(crate) struct RecordTarget<'ctx> {
    pub(crate) old: PointerValue<'ctx>,
    /// The variable or container the result overwrites, null when there is none.
    pub(crate) slot: PointerValue<'ctx>,
    pub(crate) expected: IntValue<'ctx>,
}

/// A copy of an operand taken before its container is extended, and how to drop it afterwards.
pub(crate) struct Pin<'ctx> {
    temp: lir::Temp,
    original: BasicValueEnum<'ctx>,
    value: BasicValueEnum<'ctx>,
}

impl<'ctx> Codegen<'ctx> {
    /// Copy the operands of an in-place build that may be borrowed from the container being
    /// extended, which may move its storage or release the value it overwrites: a box is copied out
    /// of the slot it may point into, and every heap value gets a reference of its own.
    pub(crate) fn pin_operands(
        &mut self,
        func: &lir::LinFunction,
        operands: &[lir::Temp],
        temps: &mut HashMap<lir::Temp, BasicValueEnum<'ctx>>,
    ) -> Vec<Pin<'ctx>> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let mut pins: Vec<Pin<'ctx>> = Vec::new();
        for t in operands {
            if pins.iter().any(|p| p.temp == *t) {
                continue;
            }
            let Some(&v) = temps.get(t).filter(|v| v.is_pointer_value()) else { continue };
            let Some(ty) = func.temp_types.get(t) else { continue };
            let value = if func.repr_of(*t).is_packed_pointer() {
                self.emit_rc_retain_inline(v.into_pointer_value());
                v
            } else if Self::is_union_type(ty) {
                let pin = self.get_or_declare_fn(
                    "lin_tagged_pin",
                    ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false),
                );
                let storage = self.builder.alloca(self.context.i64_type().array_type(2), "pin");
                self.builder
                    .call(pin, &[v.into(), storage.into()], "pinned")
                    .try_as_basic_value()
                    .unwrap_basic()
            } else {
                self.emit_rc_retain_inline(v.into_pointer_value());
                v
            };
            temps.insert(*t, value);
            pins.push(Pin { temp: *t, original: v, value });
        }
        pins
    }

    pub(crate) fn unpin_operands(
        &mut self,
        func: &lir::LinFunction,
        pins: Vec<Pin<'ctx>>,
        temps: &mut HashMap<lir::Temp, BasicValueEnum<'ctx>>,
    ) {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        for pin in pins {
            temps.insert(pin.temp, pin.original);
            let ty = &func.temp_types[&pin.temp];
            let repr = func.repr_of(pin.temp).clone();
            if !repr.is_packed_pointer() && Self::is_union_type(ty) {
                let release = self.get_or_declare_fn(
                    "lin_tagged_release_payload",
                    self.context.void_type().fn_type(&[ptr_ty.into()], false),
                );
                self.builder.call(release, &[pin.value.into()], "");
            } else {
                self.emit_release_repr(pin.value, ty, &repr);
            }
        }
    }

    /// The address of the variable an in-place build overwrites (null when there is none) and the
    /// count at which the value it holds is unshared.
    pub(crate) fn overwritten_slot(
        &mut self,
        func: &lir::LinFunction,
        plan: &Reuse,
        ty: &Type,
        temps: &HashMap<lir::Temp, BasicValueEnum<'ctx>>,
        globals: &mut HashMap<usize, GlobalValue<'ctx>>,
        params: (&[PointerValue<'ctx>], &[Option<PointerValue<'ctx>>], usize),
    ) -> Option<(PointerValue<'ctx>, IntValue<'ctx>)> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i32_ty = self.context.i32_type();
        let with_slot = i32_ty.const_int(plan.releases as u64 + 1, false);
        let pointer = |t: &lir::Temp| temps.get(t).filter(|v| v.is_pointer_value()).map(|v| v.into_pointer_value());
        match &plan.slot {
            None => Some((ptr_ty.const_null(), i32_ty.const_int(plan.releases as u64, false))),
            Some(Slot::Cell(cell)) => pointer(cell).map(|p| (p, with_slot)),
            Some(Slot::Global(slot)) => {
                let debug = self.debug;
                let glob = *globals.entry(*slot).or_insert_with(|| {
                    Self::add_module_global(&self.module, ptr_ty.into(), *slot, false, debug)
                });
                Some((glob.as_pointer_value(), with_slot))
            }
            Some(Slot::Field { object, field }) => {
                let (base, at) = self.holder_value(*object, temps, globals)?;
                let ty = func.temp_types.get(&at)?;
                self.pointer_field_ptr(base, field, ty, &func.repr_of(at), |t| matches!(t, Type::Array(_) | Type::Map { .. } | Type::Object { .. }))
                    .map(|p| (p, with_slot))
            }
            Some(Slot::Element { list, index }) => {
                let (list, at) = self.holder_value(*list, temps, globals)?;
                if !matches!(func.temp_types.get(&at), Some(Type::Array(_))) {
                    return None;
                }
                let i = *temps.get(index).filter(|v| v.is_int_value())?;
                let i = self.int_map_key_to_i64(i, func.temp_types.get(index)?);
                let find = self.get_or_declare_fn(
                    "lin_record_list_slot",
                    ptr_ty.fn_type(&[ptr_ty.into(), self.context.i64_type().into()], false),
                );
                let slot = self.builder.call(find, &[list.into(), i.into()], "reuse_elem").try_as_basic_value().unwrap_basic();
                Some((slot.into_pointer_value(), with_slot))
            }
            // The parameter's slot holds a reference of its own only once a tail call gave it one.
            Some(Slot::TailParam(i)) => {
                let (allocs, owns, env) = params;
                let i = *i + env;
                let (&alloc, owns) = (allocs.get(i)?, owns.get(i).copied().flatten()?);
                let owns = self.builder.load(self.context.bool_type(), owns, "reuse_owns").into_int_value();
                let expected = self
                    .builder
                    .build_select(owns, with_slot, i32_ty.const_zero(), "reuse_expected")
                    .unwrap()
                    .into_int_value();
                Some((alloc, expected))
            }
            Some(Slot::MapEntry { map, key }) => {
                let (map, _) = self.holder_value(*map, temps, globals)?;
                let key = pointer(key)?;
                let tag = match ty {
                    Type::Array(_) => lin_common::tags::TAG_ARRAY,
                    _ => lin_common::tags::TAG_MAP,
                };
                let find = self.get_or_declare_fn(
                    "lin_map_pointer_slot",
                    ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), i32_ty.into()], false),
                );
                let tag = i32_ty.const_int(tag as u64, false);
                let slot = self
                    .builder
                    .call(find, &[map.into(), key.into(), tag.into()], "reuse_entry")
                    .try_as_basic_value()
                    .unwrap_basic()
                    .into_pointer_value();
                // An absent or different entry gives a count nothing has.
                let missing = self.builder.build_is_null(slot, "reuse_missing").unwrap();
                let expected = self
                    .builder
                    .build_select(missing, i32_ty.const_zero(), with_slot, "reuse_expected")
                    .unwrap()
                    .into_int_value();
                Some((slot, expected))
            }
            Some(Slot::BoxCell(_) | Slot::BoxGlobal(_)) => None,
        }
    }

    /// `lin_array_take`: the list `src` itself when nothing else holds it, else null.
    pub(crate) fn array_take(
        &mut self,
        src: BasicValueEnum<'ctx>,
        slot: PointerValue<'ctx>,
        expected: IntValue<'ctx>,
        elem_tag: u8,
        named_desc: PointerValue<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i32_ty = self.context.i32_type();
        let i8_ty = self.context.i8_type();
        let take = self.get_or_declare_fn(
            "lin_array_take",
            ptr_ty.fn_type(&[ptr_ty.into(), i32_ty.into(), i8_ty.into(), ptr_ty.into(), ptr_ty.into()], false),
        );
        let tag = i8_ty.const_int(elem_tag as u64, false);
        self.builder
            .call(take, &[src.into(), expected.into(), tag.into(), named_desc.into(), slot.into()], "ir_arr_take")
            .try_as_basic_value()
            .unwrap_basic()
    }

    /// The capacity for a copy of `src` with `more` elements after it.
    pub(crate) fn spread_capacity(&mut self, src: BasicValueEnum<'ctx>, more: usize) -> IntValue<'ctx> {
        let len = self.array_len_inline(src);
        let more = self.context.i64_type().const_int(more as u64, false);
        self.builder.build_int_add(len, more, "spread_cap").unwrap()
    }

    /// The slots a list literal with spread lists needs, so that appending them never grows it.
    /// `None` without spreads, or when a part's length is not at hand before the parts are read.
    pub(crate) fn literal_capacity(
        &mut self,
        func: &lir::LinFunction,
        spreads: &[(usize, lir::Temp)],
        elements: usize,
        temps: &HashMap<lir::Temp, BasicValueEnum<'ctx>>,
    ) -> Option<IntValue<'ctx>> {
        let sources: Vec<_> = spreads
            .iter()
            .map(|(_, t)| temps.get(t).copied().filter(|v| v.is_pointer_value() && matches!(func.temp_types.get(t), Some(Type::Array(_)))))
            .collect::<Option<_>>()?;
        if sources.is_empty() {
            return None;
        }
        let i64_ty = self.context.i64_type();
        let mut total = i64_ty.const_int(elements as u64, false);
        for src in sources {
            let len = self.array_len_inline(src);
            total = self.builder.build_int_add(total, len, "spread_cap").unwrap();
        }
        let least = i64_ty.const_int(4, false);
        let small = self.builder.build_int_compare(inkwell::IntPredicate::ULT, total, least, "spread_small").unwrap();
        Some(self.builder.build_select(small, least, total, "spread_room").unwrap().into_int_value())
    }

    /// `take`, `drop` or `slice` of a list, cutting it down in place when `plan` allows and the
    /// runtime finds nothing else holding it, and copying otherwise.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn compile_list_range(
        &mut self,
        func: &lir::LinFunction,
        range: lir::ListRange,
        args: &[lir::Temp],
        ret_ty: &Type,
        plan: Option<&Reuse>,
        temps: &mut HashMap<lir::Temp, BasicValueEnum<'ctx>>,
        globals: &mut HashMap<usize, GlobalValue<'ctx>>,
        params: (&[PointerValue<'ctx>], &[Option<PointerValue<'ctx>>], usize),
    ) -> Option<BasicValueEnum<'ctx>> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let (i8_ty, i32_ty, i64_ty) = (self.context.i8_type(), self.context.i32_type(), self.context.i64_type());
        let [list, n, m, ..] = args else { return None };
        let src = *temps.get(list)?;
        let (slot, expected) = plan
            .and_then(|p| self.overwritten_slot(func, p, func.temp_types.get(list)?, temps, globals, params))
            .unwrap_or_else(|| (ptr_ty.const_null(), i32_ty.const_zero()));
        let n = self.builder.int_s_extend(temps.get(n)?.into_int_value(), i64_ty, "range_n");
        let m = self.builder.int_s_extend(temps.get(m)?.into_int_value(), i64_ty, "range_m");
        // A list of numbers comes back as the flat buffer its type promises, whatever stored the source.
        let want = match ret_ty {
            Type::Array(elem) if Self::is_flat_scalar(elem) => self.flat_elem_tag(elem),
            _ => 0xFF,
        };
        let f = self.get_or_declare_fn(
            "lin_list_range",
            ptr_ty.fn_type(
                &[ptr_ty.into(), i8_ty.into(), i64_ty.into(), i64_ty.into(), i8_ty.into(), i32_ty.into(), ptr_ty.into()],
                false,
            ),
        );
        let kind = i8_ty.const_int(range as u64, false);
        let want = i8_ty.const_int(want as u64, false);
        let list = self
            .builder
            .call(f, &[src.into(), kind.into(), n.into(), m.into(), want.into(), expected.into(), slot.into()], "list_range")
            .try_as_basic_value()
            .unwrap_basic();
        // A record list can be stored tagged under its type; the copy of one is packed.
        if Self::sealed_array_elem(ret_ty).is_none() {
            return Some(list);
        }
        let records = self.sealed_array_project_owned(list, ret_ty, ret_ty, true);
        self.builder.call(self.rt.array_release, &[list.into()], "");
        Some(records)
    }

    /// `omit(map, keys)`, where `keys` is a list or one key, in `map` itself when `plan` allows and the runtime finds nothing else
    /// holding it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn compile_map_omit(
        &mut self,
        func: &lir::LinFunction,
        args: &[lir::Temp],
        plan: Option<&Reuse>,
        temps: &mut HashMap<lir::Temp, BasicValueEnum<'ctx>>,
        globals: &mut HashMap<usize, GlobalValue<'ctx>>,
        params: (&[PointerValue<'ctx>], &[Option<PointerValue<'ctx>>], usize),
    ) -> Option<BasicValueEnum<'ctx>> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i32_ty = self.context.i32_type();
        let [map, keys] = args else { return None };
        let src = *temps.get(map)?;
        let (slot, expected) = plan
            .and_then(|p| self.overwritten_slot(func, p, func.temp_types.get(map)?, temps, globals, params))
            .unwrap_or_else(|| (ptr_ty.const_null(), i32_ty.const_zero()));
        let name = if func.temp_types.get(keys) == Some(&Type::Str) { "lin_map_omit_key" } else { "lin_map_omit" };
        let keys = *temps.get(keys)?;
        let f = self.get_or_declare_fn(
            name,
            ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), i32_ty.into(), ptr_ty.into()], false),
        );
        let call = self.builder.call(f, &[src.into(), keys.into(), expected.into(), slot.into()], "map_omit");
        Some(call.try_as_basic_value().unwrap_basic())
    }

    /// `append(list, item)` or `concat(a, b)`, extending the first list when `plan` allows and the
    /// runtime finds nothing else holding it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn compile_list_join(
        &mut self,
        func: &lir::LinFunction,
        intrinsic: &lir::Intrinsic,
        args: &[lir::Temp],
        plan: Option<&Reuse>,
        temps: &mut HashMap<lir::Temp, BasicValueEnum<'ctx>>,
        globals: &mut HashMap<usize, GlobalValue<'ctx>>,
        params: (&[PointerValue<'ctx>], &[Option<PointerValue<'ctx>>], usize),
        llvm_fn: FunctionValue<'ctx>,
    ) -> Option<BasicValueEnum<'ctx>> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i32_ty = self.context.i32_type();
        let [list, other] = args else { return None };
        let src = *temps.get(list)?;
        let target = plan.and_then(|p| self.overwritten_slot(func, p, func.temp_types.get(list)?, temps, globals, params));
        let pins = match target {
            Some(_) => self.pin_operands(func, &[*other], temps),
            None => Vec::new(),
        };
        let value = *temps.get(other)?;
        let prepend = matches!(intrinsic, lir::Intrinsic::ArrayPrepend);
        // A prepend is an append whose item is then moved to the front.
        let append = prepend || matches!(intrinsic, lir::Intrinsic::ArrayAppend);
        // The item is boxed as a call passing it as `AnyVal` would box it.
        let boxed = match func.temp_types.get(other) {
            Some(ty) if append && !Self::is_union_type(ty) => {
                let boxed = self.compile_ir_coerce(value, ty, &Type::TypeVar(u32::MAX));
                Some((boxed, Self::box_value_yields_fresh_owned(ty)))
            }
            _ => None,
        };
        let second = boxed.map_or(value, |(b, _)| b);
        let (new_fn, take_fn) = if append {
            ("lin_array_append_new", "lin_array_append_take")
        } else {
            ("lin_array_concat_dyn", "lin_array_concat_take")
        };
        let new = self.get_or_declare_fn(new_fn, ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        let copy = |this: &mut Self| {
            this.builder.call(new, &[src.into(), second.into()], "ir_join").try_as_basic_value().unwrap_basic()
        };
        let result = match target {
            Some((slot, expected)) => {
                let take = self.get_or_declare_fn(
                    take_fn,
                    ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), i32_ty.into(), ptr_ty.into()], false),
                );
                let taken = self
                    .builder
                    .call(take, &[src.into(), second.into(), expected.into(), slot.into()], "ir_join_take")
                    .try_as_basic_value()
                    .unwrap_basic();
                self.take_or_copy(taken, llvm_fn, copy)
            }
            None => copy(self),
        };
        if prepend {
            let rotate = self.get_or_declare_fn("lin_list_rotate_front",
                self.context.void_type().fn_type(&[ptr_ty.into(), self.context.i64_type().into()], false));
            self.builder.call(rotate, &[result.into(), self.context.i64_type().const_int(1, false).into()], "");
        }
        if let Some((boxed, owns_payload)) = boxed {
            let drop = if owns_payload { "lin_tagged_release" } else { "lin_tagged_free_box" };
            let drop = self.get_or_declare_fn(drop, self.context.void_type().fn_type(&[ptr_ty.into()], false));
            self.builder.call(drop, &[boxed.into()], "");
        }
        self.unpin_operands(func, pins, temps);
        Some(result)
    }

    /// `taken` if the runtime handed the first part over, else the container `copy` builds.
    pub(crate) fn take_or_copy(
        &mut self,
        taken: BasicValueEnum<'ctx>,
        llvm_fn: FunctionValue<'ctx>,
        copy: impl FnOnce(&mut Self) -> BasicValueEnum<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        let taken = taken.into_pointer_value();
        let from = self.builder.get_insert_block().unwrap();
        let copy_bb = self.context.append_basic_block(llvm_fn, "spread_copy");
        let done_bb = self.context.append_basic_block(llvm_fn, "spread_ready");
        let missing = self.builder.build_is_null(taken, "spread_held").unwrap();
        self.builder.conditional_branch(missing, copy_bb, done_bb);
        self.builder.position_at_end(copy_bb);
        let copied = copy(self);
        let copied_from = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(done_bb);
        self.builder.position_at_end(done_bb);
        let phi = self.builder.phi(self.context.ptr_type(AddressSpace::default()), "spread_target");
        phi.add_incoming(&[(&taken, from), (&copied, copied_from)]);
        phi.as_basic_value()
    }

    /// The record a list slot holds, null when there is no such slot.
    pub(crate) fn record_in_slot(&mut self, slot: PointerValue<'ctx>) -> PointerValue<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let from = self.builder.get_insert_block().unwrap();
        let held_bb = self.context.append_basic_block(llvm_fn, "rec_elem");
        let done_bb = self.context.append_basic_block(llvm_fn, "rec_elem_done");
        let missing = self.builder.build_is_null(slot, "rec_no_elem").unwrap();
        self.builder.conditional_branch(missing, done_bb, held_bb);
        self.builder.position_at_end(held_bb);
        let held = self.builder.load(ptr_ty, slot, "rec_elem_v").into_pointer_value();
        self.builder.unconditional_branch(done_bb);
        self.builder.position_at_end(done_bb);
        let phi = self.builder.phi(ptr_ty, "rec_old");
        phi.add_incoming(&[(&ptr_ty.const_null(), from), (&held, held_bb)]);
        phi.as_basic_value().into_pointer_value()
    }

    /// Write the fields into `target.old` if it is a heap record of this layout that nothing else
    /// holds, else build a new record. Either way the result carries one reference of its own.
    pub(crate) fn record_reuse_or_build(
        &mut self,
        target: RecordTarget<'ctx>,
        fields: &indexmap::IndexMap<String, Type>,
        field_vals: &[(String, BasicValueEnum<'ctx>, Type, bool)],
        unchanged: &HashSet<String>,
        llvm_fn: FunctionValue<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let RecordTarget { old, slot, expected } = target;
        let total = Self::sealed_struct_size(fields).max(Self::SEALED_HEADER);
        let named_desc = self.sealed_named_descriptor(fields);

        let check_bb = self.context.append_basic_block(llvm_fn, "rec_check");
        let held_bb = self.context.append_basic_block(llvm_fn, "rec_slot");
        let reuse_bb = self.context.append_basic_block(llvm_fn, "rec_reuse");
        let build_bb = self.context.append_basic_block(llvm_fn, "rec_build");
        let done_bb = self.context.append_basic_block(llvm_fn, "rec_ready");
        let null = self.builder.build_is_null(old, "rec_null").unwrap();
        self.builder.conditional_branch(null, build_bb, check_bb);

        // The size rules out a record on the stack and a read-only copy, the count a literal.
        self.builder.position_at_end(check_bb);
        let at = |this: &mut Self, off: u64| unsafe { this.builder.gep(i8_ty, old, &[i64_ty.const_int(off, false)], "rec_hdr_p") };
        let rc = self.builder.load(i32_ty, old, "rec_rc").into_int_value();
        let size_p = at(self, 4);
        let size = self.builder.load(i32_ty, size_p, "rec_size").into_int_value();
        let desc_p = at(self, 16);
        let desc = self.builder.load(ptr_ty, desc_p, "rec_desc").into_pointer_value();
        let desc = self.builder.ptr_to_int(desc, i64_ty, "rec_desc_i");
        let named = self.builder.ptr_to_int(named_desc, i64_ty, "rec_named_i");
        let mine = self.builder.int_compare(inkwell::IntPredicate::EQ, rc, expected, "rec_unshared");
        let sized = self.builder.int_compare(inkwell::IntPredicate::EQ, size, i32_ty.const_int(total, false), "rec_sized");
        let same = self.builder.int_compare(inkwell::IntPredicate::EQ, desc, named, "rec_layout");
        let fits = self.builder.and(mine, sized, "rec_fits");
        let fits = self.builder.and(fits, same, "rec_fits2");
        self.builder.conditional_branch(fits, held_bb, build_bb);

        self.builder.position_at_end(held_bb);
        if slot.is_null() {
            self.builder.unconditional_branch(reuse_bb);
        } else {
            let look_bb = self.context.append_basic_block(llvm_fn, "rec_look");
            let missing = self.builder.build_is_null(slot, "rec_no_slot").unwrap();
            self.builder.conditional_branch(missing, build_bb, look_bb);
            self.builder.position_at_end(look_bb);
            let in_slot = self.builder.load(ptr_ty, slot, "rec_in_slot").into_pointer_value();
            let in_slot = self.builder.ptr_to_int(in_slot, i64_ty, "rec_in_slot_i");
            let old_i = self.builder.ptr_to_int(old, i64_ty, "rec_old_i");
            let held = self.builder.int_compare(inkwell::IntPredicate::EQ, in_slot, old_i, "rec_held");
            self.builder.conditional_branch(held, reuse_bb, build_bb);
        }

        self.builder.position_at_end(reuse_bb);
        self.write_record_fields(old, fields, field_vals, unchanged);
        self.emit_rc_retain_inline(old);
        let reused_from = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(done_bb);

        self.builder.position_at_end(build_bb);
        let built = self.sealed_construct(fields, field_vals);
        let built_from = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(done_bb);

        self.builder.position_at_end(done_bb);
        let phi = self.builder.phi(ptr_ty, "rec_result");
        phi.add_incoming(&[(&old, reused_from), (&built, built_from)]);
        phi.as_basic_value()
    }

    /// Overwrite the fields of a live record. Every new value is built aside before the first write,
    /// since it may be read out of this record, and every old one dropped after the last.
    fn write_record_fields(
        &mut self,
        obj: PointerValue<'ctx>,
        fields: &indexmap::IndexMap<String, Type>,
        field_vals: &[(String, BasicValueEnum<'ctx>, Type, bool)],
        unchanged: &HashSet<String>,
    ) {
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let tagged_ty = i64_ty.array_type(2);
        let built: Vec<_> = field_vals
            .iter()
            .filter(|f| fields.contains_key(&f.0) && !unchanged.contains(&f.0))
            .map(|(name, val, val_ty, owned)| {
                let fty = fields[name].clone();
                let new = self.entry_alloca(tagged_ty, "rec_new");
                // A tagged store drops what the slot holds.
                self.builder.store(new, tagged_ty.const_zero());
                self.store_field_slot(new, &fty, *val, val_ty, SlotStore { owned: *owned, replace_old: false, raw_nullable_record: false });
                (name, fty, new)
            })
            .collect();
        let mut olds = Vec::new();
        for (name, fty, new) in built {
            let (offset, _) = Self::sealed_field_layout(fields, name);
            let p = unsafe { self.builder.gep(self.context.i8_type(), obj, &[i64_ty.const_int(offset, false)], "rec_set_p") };
            let slot = Self::field_slot(&fty);
            match slot {
                FieldSlot::Scalar => {}
                FieldSlot::Tagged => {
                    let copy = self.entry_alloca(tagged_ty, "rec_old");
                    let was = self.builder.load(tagged_ty, p, "rec_old_v");
                    self.builder.store(copy, was);
                    olds.push((fty.clone(), slot, copy.into()));
                }
                FieldSlot::Ptr(_) => {
                    let was = self.builder.load(ptr_ty, p, "rec_old_p");
                    olds.push((fty.clone(), slot, was));
                }
            }
            let size = i64_ty.const_int(Self::sealed_slot_size(&fty), false);
            self.builder.build_memcpy(p, 1, new, 8, size).unwrap();
        }
        for (fty, slot, was) in olds {
            self.release_field_value(&fty, slot, was);
        }
    }

    /// Drop the reference a field held; `was` is its old pointer, or a copy of its tagged slot.
    fn release_field_value(&mut self, fty: &Type, slot: FieldSlot, was: BasicValueEnum<'ctx>) {
        match slot {
            FieldSlot::Scalar => {}
            FieldSlot::Tagged => {
                self.builder.call(self.rt.tagged_slot_release, &[was.into()], "");
            }
            FieldSlot::Ptr(PtrSlot::Str) => {
                self.builder.call(self.rt.string_release, &[was.into()], "");
            }
            FieldSlot::Ptr(PtrSlot::Array) => {
                self.builder.call(self.rt.array_release, &[was.into()], "");
            }
            FieldSlot::Ptr(PtrSlot::Map) => {
                self.builder.call(self.rt.map_release, &[was.into()], "");
            }
            FieldSlot::Ptr(PtrSlot::Sealed) => {
                let ptr_ty = self.context.ptr_type(AddressSpace::default());
                let f = self.get_or_declare_fn("lin_sealed_release_self", self.context.void_type().fn_type(&[ptr_ty.into()], false));
                self.builder.call(f, &[was.into()], "");
            }
            FieldSlot::Ptr(PtrSlot::SumNode) => {
                let repr = lin_ir::repr::Repr::Packed(lin_ir::repr::Layout::SumNode { sum_ty: fty.clone() });
                self.emit_release_repr(was, fty, &repr);
            }
        }
    }
}
