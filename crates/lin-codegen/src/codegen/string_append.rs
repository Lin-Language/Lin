//! Appending to a string in place (PERFORMANCE.md § Strings).
//!
//! The ownership facts are already in the IR: an interpolation that overwrites a variable, or whose
//! first part is a loop's accumulator released right after it, consumes that string. Such a build
//! calls `lin_string_append`, which extends the string when its runtime count is exactly the number
//! of references about to go. Counting is unchanged either way, so no pass and no verifier sees a
//! difference: only the address of the released string may have moved.

use std::collections::{HashMap, HashSet};

use inkwell::values::{BasicValueEnum, FunctionValue, GlobalValue, IntValue, PointerValue};
use inkwell::{AddressSpace, IntPredicate};
use lin_check::types::Type;
use lin_ir::ir as lir;
use lin_ir::ir::{Instruction, Terminator};
use lin_ir::liveness::{instr_use_def, terminator_uses, Liveness};
use lin_ir::repr::Repr;

use super::builder_ext::BuilderExt;
use super::Codegen;

/// A record or map that holds the variable: a temp, or a top-level one read again for the store.
#[derive(Clone, Copy)]
pub(crate) enum Holder {
    Temp(lir::Temp),
    /// `temp` is the later read, which carries the type and representation.
    Global { slot: usize, temp: lir::Temp },
}

/// The variable the build's result overwrites.
pub(crate) enum Slot {
    Cell(lir::Temp),
    Global(usize),
    Field { object: Holder, field: String },
    /// A `String | Null` or wider variable, which holds a box around the string.
    BoxCell(lir::Temp),
    BoxGlobal(usize),
    /// The value of a map under a string key.
    MapEntry { map: Holder, key: lir::Temp },
    /// A parameter of a self-tail-calling function, by position among the user parameters.
    TailParam(usize),
    /// A record held by a list.
    Element { list: Holder, index: lir::Temp },
}

/// The most parts an interpolation may have to be written by generated code.
const MAX_DIRECT_PARTS: usize = 32;

/// The lengths of an interpolation's pieces, with each number's value widened for writing it.
struct Measured<'ctx> {
    total: IntValue<'ctx>,
    lengths: Vec<IntValue<'ctx>>,
    numbers: Vec<Option<IntValue<'ctx>>>,
}

pub(crate) struct Plan {
    /// Temps holding the first part's string: a moved string is rebound in all of them.
    pub(crate) members: Vec<lir::Temp>,
    /// How many of those references are released right after the build.
    pub(crate) releases: u32,
    pub(crate) slot: Option<Slot>,
}

fn is_str(func: &lir::LinFunction, t: lir::Temp) -> bool {
    matches!(func.temp_types.get(&t), Some(Type::Str | Type::StrLit(_)))
}

fn holds_str(ty: &Type) -> bool {
    matches!(ty, Type::Union(members) if members.iter().any(|m| matches!(m, Type::Str)))
}

/// `(dst, src)` when `dst` may be, or point into, the memory of `src`: the same string under another
/// name, or a box borrowing it.
pub(crate) fn alias_step(ins: &Instruction) -> Option<(lir::Temp, lir::Temp)> {
    match ins {
        Instruction::Copy { dst, src } | Instruction::Bind { dst, src, .. } | Instruction::Coerce { dst, src, .. } => {
            Some((*dst, *src))
        }
        Instruction::CallIntrinsic { dst, intrinsic: lir::Intrinsic::ToString | lir::Intrinsic::UnboxPtr, args, .. } => {
            Some((*dst, *args.first()?))
        }
        _ => None,
    }
}

/// The temp the first part's string came from, following `source` steps back while `through` holds.
pub(crate) fn root_of(first: lir::Temp, source: &HashMap<lir::Temp, lir::Temp>, through: impl Fn(lir::Temp) -> bool) -> lir::Temp {
    let mut root = first;
    let mut seen = HashSet::from([root]);
    while let Some(&s) = source.get(&root) {
        if !through(s) || !seen.insert(s) {
            break;
        }
        root = s;
    }
    root
}

/// Every temp that may reach the memory of `root`'s string. The `joins` the result flows through hold
/// the result there, not the old string.
pub(crate) fn reach_of(func: &lir::LinFunction, root: lir::Temp, joins: &HashSet<lir::Temp>) -> HashSet<lir::Temp> {
    let mut reach = HashSet::from([root]);
    loop {
        let before = reach.len();
        for ins in func.blocks.iter().flat_map(|b| &b.instructions) {
            match ins {
                Instruction::Phi { dst, incomings, .. } => {
                    if !joins.contains(dst) && incomings.iter().any(|(t, _)| reach.contains(t)) {
                        reach.insert(*dst);
                    }
                }
                _ => {
                    if let Some((dst, src)) = alias_step(ins) {
                        if reach.contains(&src) {
                            reach.insert(dst);
                        }
                    }
                }
            }
        }
        if reach.len() == before {
            break;
        }
    }
    reach
}

/// The temps holding `root`'s value itself: aliases that `is_value` holds for.
pub(crate) fn members_of(func: &lir::LinFunction, root: lir::Temp, is_value: impl Fn(lir::Temp) -> bool) -> Vec<lir::Temp> {
    let mut members = vec![root];
    let mut i = 0;
    while i < members.len() {
        for ins in func.blocks.iter().flat_map(|b| &b.instructions) {
            if let Some((dst, src)) = alias_step(ins) {
                if src == members[i] && is_value(dst) && is_value(src) && !members.contains(&dst) {
                    members.push(dst);
                }
            }
        }
        i += 1;
    }
    members
}

/// What happens to the first part and the `result` straight after a build: how many references to
/// `members` are released, and the variable the result is stored into. A store may be behind the
/// joins of an `if` or `match` whose value the build is.
pub(crate) fn follow<'a>(
    func: &'a lir::LinFunction,
    mut block: &'a lir::BasicBlock,
    mut at: usize,
    mut result: lir::Temp,
    members: &[lir::Temp],
    joins: &mut HashSet<lir::Temp>,
    is_value: impl Fn(&Type) -> bool,
) -> (u32, Option<Slot>) {
    let mut releases = 0u32;
    let mut reread = HashMap::new();
    let holder = |reread: &HashMap<lir::Temp, usize>, t: lir::Temp| reread.get(&t).map_or(Holder::Temp(t), |s| Holder::Global { slot: *s, temp: t });
    let mut visited = HashSet::from([block.id]);
    loop {
        while let Some(next) = block.instructions.get(at) {
            let store = match next {
                Instruction::Release { val, .. } => {
                    releases += members.contains(val) as u32;
                    None
                }
                Instruction::FreeBoxShell { val } if !members.contains(val) => None,
                Instruction::Retain { val, .. } if *val == result => None,
                // Boxing the result for a union variable copies the pointer, which the append fixes first.
                Instruction::Coerce { dst, src, from_ty: Type::Str, to_ty } if *src == result && holds_str(to_ty) => {
                    result = *dst;
                    None
                }
                Instruction::CloneBox { dst, src, ty } if *src == result && holds_str(ty) => {
                    result = *dst;
                    None
                }
                Instruction::DebugDeclare { .. } | Instruction::Const { .. } => None,
                // A joined list comes back boxed, and is read out of its box before it is stored.
                Instruction::Coerce { dst, src, from_ty, to_ty } if *src == result && is_value(to_ty) && from_ty.is_any_val() => {
                    result = *dst;
                    None
                }
                Instruction::GlobalValGet { dst, slot, .. } => {
                    reread.insert(*dst, *slot);
                    None
                }
                Instruction::CellSet { cell, value, ty } if *value == result && is_value(ty) => Some(Slot::Cell(*cell)),
                Instruction::GlobalValSet { slot, value, ty, immutable: false } if *value == result && is_value(ty) => {
                    Some(Slot::Global(*slot))
                }
                Instruction::FieldSet { object, field, value, val_ty, .. } if *value == result && is_value(val_ty) => {
                    Some(Slot::Field { object: holder(&reread, *object), field: field.clone() })
                }
                Instruction::CellSet { cell, value, ty } if *value == result && holds_str(ty) => Some(Slot::BoxCell(*cell)),
                Instruction::GlobalValSet { slot, value, ty, immutable: false } if *value == result && holds_str(ty) => {
                    Some(Slot::BoxGlobal(*slot))
                }
                Instruction::IndexSet { object, key, value, obj_ty: Type::Map { .. }, key_ty: Type::Str | Type::StrLit(_), .. }
                    if *value == result =>
                {
                    Some(Slot::MapEntry { map: holder(&reread, *object), key: *key })
                }
                Instruction::IndexSet { object, key, value, obj_ty: Type::Array(_), val_ty: Type::Object { .. }, .. }
                    if *value == result =>
                {
                    Some(Slot::Element { list: holder(&reread, *object), index: *key })
                }
                // A list built and then cut down (`[x, ...xs].take(n)`) is what gets stored.
                Instruction::CallIntrinsic { dst, intrinsic, args, .. }
                    if args.first() == Some(&result) && super::spread_reuse::is_one_range(intrinsic) =>
                {
                    result = *dst;
                    None
                }
                // A tail call's other arguments are computed between the build and the call.
                _ => break,
            };
            at += 1;
            if store.is_some() {
                // The first part may be released only after the store.
                while let Some(Instruction::Release { val, .. }) = block.instructions.get(at) {
                    releases += members.contains(val) as u32;
                    at += 1;
                }
                return (releases, store);
            }
        }
        match &block.terminator {
            Terminator::Jump(target) if at == block.instructions.len() && visited.insert(*target) => {
                let Some(next) = func.blocks.iter().find(|b| b.id == *target) else { break };
                let from = block.id;
                at = 0;
                let mut joined = None;
                while let Some(Instruction::Phi { dst, incomings, .. }) = next.instructions.get(at) {
                    if incomings.contains(&(result, from)) {
                        joined = Some(*dst);
                    }
                    at += 1;
                }
                let Some(joined) = joined else { break };
                joins.insert(joined);
                result = joined;
                block = next;
            }
            Terminator::TailCall { args, .. } => {
                let slot = args
                    .iter()
                    .position(|a| *a == result)
                    .filter(|i| func.tco_exact_slots.contains(i))
                    .map(Slot::TailParam);
                return (releases, slot);
            }
            _ => break,
        }
    }
    (releases, None)
}

/// The builds of `func` that may append in place, keyed by their result. `scalar_parts` are the temps
/// that never become strings (`interp_scalar_parts`).
pub(crate) fn plans(func: &lir::LinFunction, scalar_parts: &HashMap<lir::Temp, lir::Temp>) -> HashMap<lir::Temp, Plan> {
    let builds = |ins: &Instruction| match ins {
        Instruction::CallIntrinsic { dst, intrinsic: lir::Intrinsic::StringBuildN, args, .. }
            if args.len() >= 2 && is_str(func, args[0]) && !scalar_parts.contains_key(&args[0]) =>
        {
            Some((*dst, args[0]))
        }
        _ => None,
    };
    let mut out = HashMap::new();
    if !func.blocks.iter().any(|b| b.instructions.iter().any(|i| builds(i).is_some())) {
        return out;
    }
    let source: HashMap<lir::Temp, lir::Temp> =
        func.blocks.iter().flat_map(|b| &b.instructions).filter_map(alias_step).collect();
    let liveness = Liveness::compute(func);
    for block in &func.blocks {
        for (at, ins) in block.instructions.iter().enumerate() {
            let Some((result, first)) = builds(ins) else { continue };
            // The string's own references are counted from where it became a string; a box it was read
            // out of may only borrow it, so reads are looked for from there.
            let root = root_of(first, &source, |t| is_str(func, t));
            let origin = root_of(first, &source, |_| true);
            let members = members_of(func, root, |t| is_str(func, t));
            // A literal is never unshared.
            if func.blocks.iter().flat_map(|b| &b.instructions).any(|i| matches!(i, Instruction::Const { dst, .. } if *dst == root)) {
                continue;
            }
            let mut joins = HashSet::new();
            let (releases, slot) = follow(func, block, at + 1, result, &members, &mut joins, |t| matches!(t, Type::Str));
            if releases == 0 && slot.is_none() {
                continue;
            }
            // With no variable to overwrite, only a loop's or branch's merged value is an accumulator: a
            // parameter, a variable or a container keeps its own reference, and any other string is built
            // once. A parameter is never unshared outside its own tail-call slot.
            let param = func.params.iter().any(|(t, _)| *t == root);
            let accumulator = match slot {
                None => func
                    .blocks
                    .iter()
                    .flat_map(|b| &b.instructions)
                    .any(|i| matches!(i, Instruction::Phi { dst, .. } if *dst == root)),
                Some(Slot::TailParam(_)) => true,
                Some(_) => !param,
            };
            if !accumulator {
                continue;
            }
            // Nothing may read the old string again: it has changed, and may have moved.
            let reach = reach_of(func, origin, &joins);
            let used_later = block.instructions[at + 1..]
                .iter()
                .filter(|i| !matches!(i, Instruction::Release { .. }))
                .flat_map(|i| instr_use_def(i).0)
                .chain(terminator_uses(&block.terminator))
                .chain(liveness.live_out.get(&block.id).into_iter().flat_map(|live| live.iter()))
                .any(|t| reach.contains(&t));
            if !used_later {
                out.insert(result, Plan { members, releases, slot });
            }
        }
    }
    out
}

#[derive(Clone, Copy)]
enum InlinePart<'ctx> {
    Str(PointerValue<'ctx>),
    Bool(IntValue<'ctx>),
    Int { value: IntValue<'ctx>, signed: bool },
}

impl<'ctx> Codegen<'ctx> {
    /// The record or map `holder` names. A top-level one is read here because the temp the store uses
    /// is only loaded after the build.
    pub(crate) fn holder_value(
        &mut self,
        holder: Holder,
        temps: &HashMap<lir::Temp, BasicValueEnum<'ctx>>,
        globals: &mut HashMap<usize, GlobalValue<'ctx>>,
    ) -> Option<(PointerValue<'ctx>, lir::Temp)> {
        match holder {
            Holder::Temp(t) => temps.get(&t).filter(|v| v.is_pointer_value()).map(|v| (v.into_pointer_value(), t)),
            Holder::Global { slot, temp } => {
                let ptr_ty = self.context.ptr_type(AddressSpace::default());
                let debug = self.debug;
                let glob = *globals.entry(slot).or_insert_with(|| Self::add_module_global(&self.module, ptr_ty.into(), slot, false, debug));
                Some((self.builder.load(ptr_ty, glob.as_pointer_value(), "append_holder").into_pointer_value(), temp))
            }
        }
    }

    /// The address of the string held by a box or map entry, found at run time by `finder`, with the
    /// count to expect there: zero, so that nothing is appended, when no string is held.
    pub(crate) fn found_string_slot(
        &mut self,
        finder: &str,
        args: &[inkwell::values::BasicMetadataValueEnum<'ctx>],
        expected: inkwell::values::IntValue<'ctx>,
    ) -> (PointerValue<'ctx>, inkwell::values::IntValue<'ctx>) {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let params = vec![ptr_ty.into(); args.len()];
        let finder = self.get_or_declare_fn(finder, ptr_ty.fn_type(&params, false));
        let slot = self.builder.call(finder, args, "append_slot").try_as_basic_value().unwrap_basic().into_pointer_value();
        let missing = self.builder.build_is_null(slot, "append_missing").unwrap();
        let expected = self
            .builder
            .build_select(missing, self.context.i32_type().const_zero(), expected, "append_expected")
            .unwrap()
            .into_int_value();
        (slot, expected)
    }

    /// How the inline append writes a part of type `ty` (`None`: already a string), if it can.
    fn inline_part(value: BasicValueEnum<'ctx>, ty: Option<&Type>) -> Option<InlinePart<'ctx>> {
        match ty {
            None | Some(Type::Str | Type::StrLit(_)) => value.is_pointer_value().then(|| InlinePart::Str(value.into_pointer_value())),
            Some(Type::Bool) => Some(InlinePart::Bool(value.into_int_value())),
            Some(t @ (Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::UInt64)) => {
                Some(InlinePart::Int { value: value.into_int_value(), signed: t.is_signed() })
            }
            _ => None,
        }
    }

    /// The byte length of each piece of an interpolation, and of them all.
    fn emit_piece_lengths(&mut self, pieces: &[InlinePart<'ctx>]) -> Measured<'ctx> {
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let mut total = i64_ty.const_zero();
        let mut lengths = Vec::with_capacity(pieces.len());
        let mut numbers = Vec::with_capacity(pieces.len());
        for piece in pieces {
            let mut number = None;
            let len = match *piece {
                InlinePart::Str(piece) => {
                    let at = unsafe { self.builder.in_bounds_gep(i8_ty, piece, &[i64_ty.const_int(4, false)], "part_len_at") };
                    let len = self.builder.load(i32_ty, at, "part_len").into_int_value();
                    self.builder.int_z_extend(len, i64_ty, "part_len64")
                }
                InlinePart::Bool(value) => {
                    let value = self.builder.int_truncate_or_bit_cast(value, self.context.bool_type(), "part_bool");
                    number = Some(value);
                    let len = self.builder.build_select(value, i64_ty.const_int(4, false), i64_ty.const_int(5, false), "part_bool_len");
                    len.unwrap().into_int_value()
                }
                InlinePart::Int { value, signed } => {
                    let value = if signed {
                        self.builder.int_s_extend_or_bit_cast(value, i64_ty, "part_int")
                    } else {
                        self.builder.int_z_extend_or_bit_cast(value, i64_ty, "part_int")
                    };
                    number = Some(value);
                    let (len, _) = self.decimal_fns(signed);
                    self.builder
                        .call(len, &[value.into()], "part_digits")
                        .try_as_basic_value()
                        .unwrap_basic()
                        .into_int_value()
                }
            };
            lengths.push(len);
            numbers.push(number);
            total = self.builder.int_add(total, len, "parts_len");
        }
        Measured { total, lengths, numbers }
    }

    /// Write the measured pieces one after another, from byte `at` of `data`.
    fn emit_piece_writes(&mut self, data: PointerValue<'ctx>, mut at: IntValue<'ctx>, pieces: &[InlinePart<'ctx>], measured: &Measured<'ctx>) {
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        for ((piece, len), number) in pieces.iter().zip(&measured.lengths).zip(&measured.numbers) {
            let to = unsafe { self.builder.in_bounds_gep(i8_ty, data, &[at], "part_to") };
            match (piece, number) {
                (InlinePart::Int { signed, .. }, Some(value)) => {
                    let (_, write) = self.decimal_fns(*signed);
                    self.builder.call(write, &[to.into(), (*len).into(), (*value).into()], "");
                }
                (InlinePart::Bool(_), Some(value)) => {
                    let yes = self.string_bytes("true", "part_true");
                    let no = self.string_bytes("false", "part_false");
                    let from = self.builder.build_select(*value, yes, no, "part_bool_text").unwrap().into_pointer_value();
                    self.builder.build_memcpy(to, 1, from, 1, *len).unwrap();
                }
                (InlinePart::Str(piece), _) => {
                    let from = unsafe { self.builder.in_bounds_gep(i8_ty, *piece, &[i64_ty.const_int(16, false)], "part_from") };
                    self.builder.build_memcpy(to, 1, from, 1, *len).unwrap();
                }
                _ => unreachable!("every number part has a value"),
            }
            at = self.builder.int_add(at, *len, "part_past");
        }
    }

    /// An interpolation built here: its parts are measured, one string of that length is allocated and
    /// each is written into it. `None` when a part needs the runtime to format it (a float) or there
    /// are too many for the code this takes to be worth it.
    pub(crate) fn compile_direct_build(&mut self, parts: &[(BasicValueEnum<'ctx>, Option<&Type>)]) -> Option<BasicValueEnum<'ctx>> {
        if parts.len() < 2 || parts.len() > MAX_DIRECT_PARTS {
            return None;
        }
        let pieces: Vec<InlinePart<'ctx>> = parts.iter().map(|(v, ty)| Self::inline_part(*v, *ty)).collect::<Option<_>>()?;
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let measured = self.emit_piece_lengths(&pieces);
        let alloc = self.get_or_declare_fn("lin_string_alloc_parts", ptr_ty.fn_type(&[i64_ty.into()], false));
        let result = self
            .builder
            .call(alloc, &[measured.total.into()], "parts_str")
            .try_as_basic_value()
            .unwrap_basic()
            .into_pointer_value();
        let data = unsafe {
            self.builder.in_bounds_gep(self.context.i8_type(), result, &[i64_ty.const_int(16, false)], "parts_data")
        };
        self.emit_piece_writes(data, i64_ty.const_zero(), &pieces, &measured);
        Some(result.into())
    }

    /// The runtime's decimal length and writer for a signed or unsigned 64-bit integer.
    fn decimal_fns(&self, signed: bool) -> (FunctionValue<'ctx>, FunctionValue<'ctx>) {
        let i64_ty = self.context.i64_type();
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let (len, write) = if signed { ("lin_dec_len_i64", "lin_dec_write_i64") } else { ("lin_dec_len_u64", "lin_dec_write_u64") };
        let len = self.module.get_function(len).unwrap_or_else(|| {
            self.module.add_function(len, i64_ty.fn_type(&[i64_ty.into()], false), None)
        });
        let write = self.module.get_function(write).unwrap_or_else(|| {
            let ty = self.context.void_type().fn_type(&[ptr_ty.into(), i64_ty.into(), i64_ty.into()], false);
            self.module.add_function(write, ty, None)
        });
        (len, write)
    }

    /// A planned build: appended here when no part is a float, the first is held only by the
    /// `expected` references and the pieces fit the room its allocation is known to have, and by
    /// `lin_string_append` otherwise. Returns as [`Codegen::compile_string_append`] does.
    pub(crate) fn compile_inline_append(
        &mut self,
        parts: &[(BasicValueEnum<'ctx>, Option<&Type>)],
        slot: PointerValue<'ctx>,
        expected: IntValue<'ctx>,
    ) -> (BasicValueEnum<'ctx>, BasicValueEnum<'ctx>) {
        /// The largest request whose size class the allocator rounds up as computed below.
        const LARGEST_CLASSED: u64 = 512 * 1024;
        let pieces: Option<Vec<InlinePart<'ctx>>> = parts.iter().map(|(v, ty)| Self::inline_part(*v, *ty)).collect();
        let Some((InlinePart::Str(first), pieces)) = pieces.as_deref().and_then(<[_]>::split_first) else {
            return self.compile_string_append(parts, slot, expected);
        };
        let first = *first;
        if pieces.len() >= 8 {
            return self.compile_string_append(parts, slot, expected);
        }
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let function = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let slow = self.context.append_basic_block(function, "append_call");
        let done = self.context.append_basic_block(function, "append_done");
        let flag = match self.module.get_global("lin_string_room_is_class") {
            Some(g) => g,
            None => self.module.add_global(i8_ty, None, "lin_string_room_is_class"),
        };
        let flag = self.builder.load(i8_ty, flag.as_pointer_value(), "append_classed").into_int_value();
        let mut ok = self.builder.int_compare(IntPredicate::NE, flag, i8_ty.const_zero(), "append_classed");
        let next = |this: &mut Self, ok: IntValue<'ctx>| {
            let then = this.context.append_basic_block(function, "append_check");
            this.builder.conditional_branch(ok, then, slow);
            this.builder.position_at_end(then);
        };
        next(self, ok);
        let count = self.builder.load(i32_ty, first, "append_rc").into_int_value();
        let held = self.builder.int_compare(IntPredicate::EQ, count, expected, "append_unshared");
        let some = self.builder.int_compare(IntPredicate::NE, expected, i32_ty.const_zero(), "append_owned");
        ok = self.builder.and(held, some, "append_unique");
        for piece in pieces {
            if let InlinePart::Str(piece) = piece {
                let other = self.builder.int_compare(IntPredicate::NE, *piece, first, "append_other");
                ok = self.builder.and(ok, other, "append_distinct");
            }
        }
        next(self, ok);
        if !slot.is_null() {
            let now = self.builder.load(ptr_ty, slot, "append_now").into_pointer_value();
            let same = self.builder.int_compare(IntPredicate::EQ, now, first, "append_same");
            next(self, same);
        }
        let byte_at = |this: &mut Self, base: PointerValue<'ctx>, offset: IntValue<'ctx>| unsafe {
            this.builder.in_bounds_gep(i8_ty, base, &[offset], "append_at")
        };
        let field = |this: &mut Self, base: PointerValue<'ctx>, offset: u64| byte_at(this, base, i64_ty.const_int(offset, false));
        let len_at = field(self, first, 4);
        let old_len = self.builder.load(i32_ty, len_at, "append_len").into_int_value();
        let old_len = self.builder.int_z_extend(old_len, i64_ty, "append_len64");
        let header = i64_ty.const_int(16, false);
        let measured = self.emit_piece_lengths(pieces);
        let new_len = self.builder.int_add(old_len, measured.total, "append_new_len");
        // The allocator hands out at least the size class of what was asked for: in words, the
        // request rounded up to a quarter of the largest power of two below it.
        let word = i64_ty.const_int(8, false);
        let asked = self.builder.int_add(old_len, header, "append_asked");
        let words = self.builder.int_add(asked, i64_ty.const_int(7, false), "append_round");
        let words = self.builder.right_shift(words, i64_ty.const_int(3, false), false, "append_words");
        let last = self.builder.int_sub(words, i64_ty.const_int(1, false), "append_last");
        let ctlz = inkwell::intrinsics::Intrinsic::find("llvm.ctlz")
            .and_then(|i| i.get_declaration(&self.module, &[i64_ty.into()]))
            .expect("llvm.ctlz");
        let defined_at_zero = self.context.bool_type().const_zero();
        let zeros = self
            .builder
            .call(ctlz, &[last.into(), defined_at_zero.into()], "append_zeros")
            .try_as_basic_value()
            .unwrap_basic()
            .into_int_value();
        // bsr(last) - 2, and no rounding for the smallest classes.
        let shift = self.builder.int_sub(i64_ty.const_int(61, false), zeros, "append_shift");
        let small = self.builder.int_compare(IntPredicate::ULE, words, word, "append_small");
        let shift = self.builder.build_select(small, i64_ty.const_zero(), shift, "append_shift").unwrap().into_int_value();
        let classed = self.builder.right_shift(last, shift, false, "append_class");
        let classed = self.builder.int_add(classed, i64_ty.const_int(1, false), "append_class_next");
        let classed = self.builder.left_shift(classed, shift, "append_class_words");
        let room = self.builder.left_shift(classed, i64_ty.const_int(3, false), "append_room");
        let need = self.builder.int_add(new_len, header, "append_need");
        let fits = self.builder.int_compare(IntPredicate::ULE, need, room, "append_fits");
        let modest = self.builder.int_compare(IntPredicate::ULE, need, i64_ty.const_int(LARGEST_CLASSED, false), "append_modest");
        let fits = self.builder.and(fits, modest, "append_fits");
        next(self, fits);
        let data = field(self, first, 16);
        self.emit_piece_writes(data, old_len, pieces, &measured);
        let new_len = self.builder.int_truncate(new_len, i32_ty, "append_new_len32");
        self.builder.store(len_at, new_len);
        let counted = self.builder.int_add(expected, i32_ty.const_int(1, false), "append_counted");
        self.builder.store(first, counted);
        let hash_at = field(self, first, 8);
        self.builder.store(hash_at, i64_ty.const_zero());
        let fast_end = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(done);

        self.builder.position_at_end(slow);
        let (result, moved) = self.compile_string_append(parts, slot, expected);
        let slow_end = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(done);

        self.builder.position_at_end(done);
        let out = self.builder.phi(ptr_ty, "append_result");
        out.add_incoming(&[(&first, fast_end), (&result, slow_end)]);
        let at = self.builder.phi(ptr_ty, "append_moved");
        at.add_incoming(&[(&first, fast_end), (&moved, slow_end)]);
        (out.as_basic_value(), at.as_basic_value())
    }

    /// Release a string that was just appended to: it is usually still held afterwards, so the
    /// count of a plain string with other references is dropped here.
    pub(crate) fn release_appended_string(&mut self, val: PointerValue<'ctx>, ty: &Type, repr: &Repr) {
        let i32_ty = self.context.i32_type();
        let function = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let drop = self.context.append_basic_block(function, "append_drop");
        let call = self.context.append_basic_block(function, "append_release");
        let done = self.context.append_basic_block(function, "append_released");
        let null = self.builder.build_is_null(val, "append_null").unwrap();
        let counted = self.context.append_basic_block(function, "append_counted");
        self.builder.conditional_branch(null, done, counted);
        self.builder.position_at_end(counted);
        let count = self.builder.load(i32_ty, val, "append_rc").into_int_value();
        // Signed: shared and frozen counts are negative.
        let kept = self.builder.int_compare(IntPredicate::SGT, count, i32_ty.const_int(1, false), "append_kept");
        self.builder.conditional_branch(kept, drop, call);
        self.builder.position_at_end(drop);
        let less = self.builder.int_sub(count, i32_ty.const_int(1, false), "append_less");
        self.builder.store(val, less);
        self.builder.unconditional_branch(done);
        self.builder.position_at_end(call);
        self.emit_release_repr(val.into(), ty, repr);
        self.builder.unconditional_branch(done);
        self.builder.position_at_end(done);
    }

    /// Release the value a store overwrites. `appended` says the new value is an append's result,
    /// which is usually the old string itself.
    pub(crate) fn release_overwritten(&mut self, old: BasicValueEnum<'ctx>, ty: &Type, appended: bool, repr: &Repr) {
        if appended && matches!(ty, Type::Str | Type::StrLit(_)) && old.is_pointer_value() {
            self.release_appended_string(old.into_pointer_value(), ty, repr);
        } else {
            self.emit_release(old, ty);
        }
    }

    /// A constant global holding `text`'s bytes.
    fn string_bytes(&self, text: &str, name: &str) -> PointerValue<'ctx> {
        if let Some(global) = self.module.get_global(name) {
            return global.as_pointer_value();
        }
        let bytes = self.context.const_string(text.as_bytes(), false);
        let global = self.module.add_global(bytes.get_type(), None, name);
        global.set_initializer(&bytes);
        global.set_constant(true);
        global.set_linkage(inkwell::module::Linkage::Private);
        global.as_pointer_value()
    }

    /// The `lin_string_append` call for a planned build. `slot` is the address of the variable being
    /// overwritten (null when there is none) and `expected` the count at which the string is unshared.
    /// Returns the result and the address of the first part afterwards, which the releases that follow
    /// must name: in place it may have moved.
    pub(crate) fn compile_string_append(
        &mut self,
        parts: &[(BasicValueEnum<'ctx>, Option<&Type>)],
        slot: PointerValue<'ctx>,
        expected: inkwell::values::IntValue<'ctx>,
    ) -> (BasicValueEnum<'ctx>, BasicValueEnum<'ctx>) {
        let (kinds, vals, n) = self.compile_string_parts(parts);
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i32_ty = self.context.i32_type();
        let append = self.get_or_declare_fn(
            "lin_string_append",
            ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), i32_ty.into(), ptr_ty.into(), i32_ty.into()], false),
        );
        let result = self
            .builder
            .call(append, &[kinds.into(), vals.into(), n.into(), slot.into(), expected.into()], "ir_append")
            .try_as_basic_value()
            .unwrap_basic();
        // The first element of `vals` is the first part's address.
        let first = self.builder.load(ptr_ty, vals, "append_first");
        (result, first)
    }
}
