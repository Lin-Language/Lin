use super::builder_ext::BuilderExt;
use inkwell::values::BasicValueEnum;
use inkwell::AddressSpace;

use lin_check::types::Type;
use lin_ir::ir as lir;
use super::Codegen;

use lin_common::tags::{PART_BOOL, PART_F32, PART_F64, PART_I64, PART_STR, PART_U64};

fn interp_part_kind(ty: &Type) -> Option<u8> {
    match ty {
        Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64
        | Type::UInt8 | Type::UInt16 | Type::UInt32 => Some(PART_I64),
        Type::UInt64 => Some(PART_U64),
        Type::Float64 => Some(PART_F64),
        Type::Float32 => Some(PART_F32),
        Type::Bool => Some(PART_BOOL),
        _ => None,
    }
}

/// Interpolation parts whose `ToString` result exists only to be concatenated: a scalar-typed
/// `ToString` whose result is used by exactly one `StringBuildN` (once) and otherwise only released.
/// Maps the `ToString` result temp to its scalar operand; codegen formats those parts straight
/// into the built string (`lin_string_build_parts`) and skips the per-part string.
pub(crate) fn interp_scalar_parts(func: &lir::LinFunction) -> std::collections::HashMap<lir::Temp, lir::Temp> {
    use std::collections::HashMap;
    let mut cands: HashMap<lir::Temp, lir::Temp> = HashMap::new();
    for blk in &func.blocks {
        for ins in &blk.instructions {
            if let lir::Instruction::CallIntrinsic { dst, intrinsic: lir::Intrinsic::ToString, args, .. } = ins {
                if let [src] = args.as_slice() {
                    if func.temp_types.get(src).and_then(interp_part_kind).is_some() {
                        cands.insert(*dst, *src);
                    }
                }
            }
        }
    }
    if cands.is_empty() {
        return cands;
    }
    let mut total: HashMap<lir::Temp, usize> = HashMap::new();
    let mut accounted: HashMap<lir::Temp, usize> = HashMap::new();
    for blk in &func.blocks {
        for ins in &blk.instructions {
            for u in lin_ir::liveness::instr_use_def(ins).0 {
                if cands.contains_key(&u) {
                    *total.entry(u).or_default() += 1;
                }
            }
            match ins {
                lir::Instruction::Release { val, .. } if cands.contains_key(val) => {
                    *accounted.entry(*val).or_default() += 1;
                }
                lir::Instruction::CallIntrinsic { intrinsic: lir::Intrinsic::StringBuildN, args, .. } => {
                    for a in args {
                        if cands.contains_key(a) {
                            *accounted.entry(*a).or_default() += 1;
                        }
                    }
                }
                _ => {}
            }
        }
        for u in lin_ir::liveness::terminator_uses(&blk.terminator) {
            if cands.contains_key(&u) {
                *total.entry(u).or_default() += 1;
            }
        }
    }
    let mut builds: HashMap<lir::Temp, usize> = HashMap::new();
    for blk in &func.blocks {
        for ins in &blk.instructions {
            if let lir::Instruction::CallIntrinsic { intrinsic: lir::Intrinsic::StringBuildN, args, .. } = ins {
                for a in args {
                    *builds.entry(*a).or_default() += 1;
                }
            }
        }
    }
    cands.retain(|t, _| {
        builds.get(t) == Some(&1) && total.get(t) == accounted.get(t)
    });
    cands
}

impl<'ctx> Codegen<'ctx> {
    /// One `lin_string_build_parts` call: `parts` are `(value, scalar type)` pairs, with `None`
    /// marking an already-built string part.
    pub(crate) fn compile_string_build_typed(&mut self, parts: &[(BasicValueEnum<'ctx>, Option<&Type>)]) -> BasicValueEnum<'ctx> {
        if let [(value, Some(ty))] = parts {
            if let Some(text) = self.lone_integer_text(*value, ty) {
                return text;
            }
        }
        let (kinds, vals, n) = self.compile_string_parts(parts);
        self.builder
            .call(self.rt.string_build_parts, &[kinds.into(), vals.into(), n.into()], "ir_bldp")
            .try_as_basic_value()
            .unwrap_basic()
    }

    /// The text of an integer interpolated on its own, which needs no parts to be assembled.
    /// Unlike `lin_int_to_string` this does not fill the table of small integers' strings.
    fn lone_integer_text(&mut self, value: BasicValueEnum<'ctx>, ty: &Type) -> Option<BasicValueEnum<'ctx>> {
        let format = match ty {
            Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 => self.rt.int_format,
            Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::UInt64 => self.rt.uint_to_string,
            _ => return None,
        };
        let i64_ty = self.context.i64_type();
        let value = if ty.is_signed() {
            self.builder.int_s_extend_or_bit_cast(value.into_int_value(), i64_ty, "itos_sext")
        } else {
            self.builder.int_z_extend_or_bit_cast(value.into_int_value(), i64_ty, "itos_zext")
        };
        Some(self.builder.call(format, &[value.into()], "itos_lone").try_as_basic_value().unwrap_basic())
    }

    /// The `kinds` / `vals` / `n` arguments describing `parts` to the runtime.
    pub(crate) fn compile_string_parts(
        &mut self,
        parts: &[(BasicValueEnum<'ctx>, Option<&Type>)],
    ) -> (inkwell::values::PointerValue<'ctx>, inkwell::values::PointerValue<'ctx>, inkwell::values::IntValue<'ctx>) {
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let n = parts.len() as u32;
        let mut kinds: Vec<u8> = Vec::with_capacity(parts.len());
        let vals_ty = i64_ty.array_type(n);
        let vals = self.entry_alloca(vals_ty, "bldp_vals");
        for (i, (v, ty)) in parts.iter().enumerate() {
            let kind = ty.and_then(interp_part_kind).unwrap_or(PART_STR);
            kinds.push(kind);
            let raw: inkwell::values::IntValue<'ctx> = match kind {
                PART_STR => self.builder.ptr_to_int(v.into_pointer_value(), i64_ty, "bldp_p2i"),
                PART_I64 => {
                    let iv = v.into_int_value();
                    if ty.map_or(false, |t| t.is_signed()) {
                        self.builder.int_s_extend_or_bit_cast(iv, i64_ty, "bldp_sext")
                    } else {
                        self.builder.int_z_extend_or_bit_cast(iv, i64_ty, "bldp_zext")
                    }
                }
                PART_U64 => self.builder.int_z_extend_or_bit_cast(v.into_int_value(), i64_ty, "bldp_zext"),
                PART_F64 => self.builder.bit_cast(v.into_float_value(), i64_ty, "bldp_f64").into_int_value(),
                PART_F32 => {
                    let bits = self.builder.bit_cast(v.into_float_value(), i32_ty, "bldp_f32").into_int_value();
                    self.builder.int_z_extend_or_bit_cast(bits, i64_ty, "bldp_zext")
                }
                _ => self.builder.int_z_extend_or_bit_cast(v.into_int_value(), i64_ty, "bldp_zext"),
            };
            let slot = unsafe {
                self.builder.in_bounds_gep(
                    vals_ty,
                    vals,
                    &[i32_ty.const_zero(), i32_ty.const_int(i as u64, false)],
                    "bldp_slot",
                )
            };
            self.builder.store(slot, raw);
        }
        let kind_consts: Vec<_> = kinds.iter().map(|&k| i8_ty.const_int(k as u64, false)).collect();
        let kinds_arr = i8_ty.const_array(&kind_consts);
        let kinds_global = self.module.add_global(i8_ty.array_type(n), None, "lin_build_parts_kinds");
        kinds_global.set_constant(true);
        kinds_global.set_unnamed_addr(true);
        kinds_global.set_linkage(inkwell::module::Linkage::Private);
        kinds_global.set_initializer(&kinds_arr);
        (kinds_global.as_pointer_value(), vals, i32_ty.const_int(n as u64, false))
    }

    pub(crate) fn value_to_string_simple(
        &mut self,
        val: BasicValueEnum<'ctx>,
        ty: &Type,
    ) -> BasicValueEnum<'ctx> {
        // TypeVar values are TaggedVal* — use runtime dispatch.
        // Exception: when a TypeVar was coerced to a concrete int (e.g. from TypeVar+TypeVar
        // binary ops), dispatch on the LLVM value type to produce a correct toString.
        if matches!(ty, Type::TypeVar(_)) {
            if val.is_pointer_value() {
                return self.builder.call(self.rt.tagged_to_string, &[val.into()], "ttos")
                    .try_as_basic_value().unwrap_basic();
            } else if val.is_int_value() {
                let i64_ty = self.context.i64_type();
                let i64_val = self.builder.int_s_extend_or_bit_cast(val.into_int_value(), i64_ty, "tv_iext");
                return self.builder.call(self.rt.int_to_string, &[i64_val.into()], "tv_itos")
                    .try_as_basic_value().unwrap_basic();
            } else if val.is_float_value() {
                let fv = val.into_float_value();
                if fv.get_type() == self.context.f32_type() {
                    return self.builder.call(self.rt.float32_to_string, &[fv.into()], "tv_f32tos")
                        .try_as_basic_value().unwrap_basic();
                }
                return self.builder.call(self.rt.float_to_string, &[fv.into()], "tv_ftos")
                    .try_as_basic_value().unwrap_basic();
            }
        }
        match ty {
            // Uniform-ownership contract (ADR: interp-string transient-use leak fix): `ToString`
            // ALWAYS returns an OWNED (+1) string. The numeric/bool/null/Array/Object arms below
            // allocate a FRESH string (already +1); the Str arm would otherwise hand back the input
            // BORROWED (+0), so RETAIN it here to match. This lets the IR treat the `ToString`
            // result uniformly (`rc_insert` defines it owned, and
            // `lower_string_interp` releases each per-part temp after the concat). Without the
            // retain, the IR-level release of the (assumed-owned) result would over-decrement a
            // borrowed string → use-after-free. `lin_rc_retain` is immortal-safe (interned literals
            // saturate), so retaining a string literal is a no-op.
            Type::Str | Type::StrLit(_) => {
                if val.is_pointer_value() {
                    self.emit_rc_retain_inline(val.into_pointer_value());
                }
                val
            }
            // UInt64 must stringify UNSIGNED: a value >= 2^63 read as a signed i64 prints a
            // negative number. UInt8/16/32 zero-extend into an always-positive i64, so the
            // signed lin_int_to_string is correct for them.
            Type::UInt64 => {
                let i64_ty = self.context.i64_type();
                let u64_val = self.builder.int_z_extend_or_bit_cast(val.into_int_value(), i64_ty, "uext");
                self.builder.call(self.rt.uint_to_string, &[u64_val.into()], "utos")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::IntLit(_)
            | Type::UInt8 | Type::UInt16 | Type::UInt32 => {
                let i64_ty = self.context.i64_type();
                let i64_val = if ty.is_signed() || matches!(ty, Type::IntLit(_)) {
                    self.builder.int_s_extend_or_bit_cast(val.into_int_value(), i64_ty, "iext")
                } else {
                    self.builder.int_z_extend_or_bit_cast(val.into_int_value(), i64_ty, "iext")
                };
                self.builder.call(self.rt.int_to_string, &[i64_val.into()], "itos")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::Float32 => {
                self.builder.call(self.rt.float32_to_string, &[val.into()], "f32tos")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::Float64 => {
                self.builder.call(self.rt.float_to_string, &[val.into()], "ftos")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::Bool => {
                self.builder.call(self.rt.bool_to_string, &[val.into()], "btos")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::Null => {
                self.builder.call(self.rt.null_to_string, &[], "ntos")
                    .try_as_basic_value().unwrap_basic()
            }
            Type::Array(_) if Self::sealed_array_elem(ty).is_some() => {
                // Sealed-record array (Stage 3): materialize to the tagged Object[] view, stringify,
                // release the temp. Produces the same JSON-ish output as a boxed Object[].
                let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
                let tagged = self.sealed_array_to_tagged(val, ty);
                let f = self.get_or_declare_fn("lin_array_to_string", ptr_ty.fn_type(&[ptr_ty.into()], false));
                let s = self.builder.call(f, &[tagged.into()], "satos").try_as_basic_value().unwrap_basic();
                self.builder.call(self.rt.array_release, &[tagged.into()], "");
                s
            }
            Type::Array(elem_box) => {
                let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
                // For flat scalar arrays, convert to tagged format first.
                let converted = Self::is_flat_scalar(elem_box);
                let arr_val = if converted {
                    let suffix = Self::flat_suffix(elem_box);
                    let conv_fn = self.get_or_declare_fn(
                        &format!("lin_flat_to_tagged_{}", suffix),
                        ptr_ty.fn_type(&[ptr_ty.into()], false),
                    );
                    self.builder.call(conv_fn, &[val.into()], "flat2t").try_as_basic_value().unwrap_basic()
                } else {
                    val
                };
                let f = self.get_or_declare_fn("lin_array_to_string",
                    ptr_ty.fn_type(&[ptr_ty.into()], false));
                let s = self.builder.call(f, &[arr_val.into()], "atos").try_as_basic_value().unwrap_basic();
                if converted {
                    self.builder.call(self.rt.array_release, &[arr_val.into()], "");
                }
                s
            }
            Type::FixedArray(_) => {
                let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
                let f = self.get_or_declare_fn("lin_array_to_string",
                    ptr_ty.fn_type(&[ptr_ty.into()], false));
                self.builder.call(f, &[val.into()], "atos").try_as_basic_value().unwrap_basic()
            }
            Type::Object { .. } if Self::sealed_scalar_fields(ty).is_some() => {
                // Sealed record (TAG_RECORD packed struct): box it first then use lin_tagged_to_string.
                let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
                let tagged = self.builder.call(self.rt.box_record, &[val.into()], "stos_box")
                    .try_as_basic_value().unwrap_basic();
                let str_fn = self.get_or_declare_fn("lin_tagged_to_string",
                    ptr_ty.fn_type(&[ptr_ty.into()], false));
                let s = self.builder.call(str_fn, &[tagged.into()], "stos")
                    .try_as_basic_value().unwrap_basic();
                self.builder.call(self.rt.tagged_release, &[tagged.into()], "");
                s
            }
            Type::Object { .. } | Type::Map { .. } => {
                // Open object / typed index-signature map: both are a raw LinMap*.
                let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
                let f = self.get_or_declare_fn("lin_map_to_string",
                    ptr_ty.fn_type(&[ptr_ty.into()], false));
                self.builder.call(f, &[val.into()], "mtos").try_as_basic_value().unwrap_basic()
            }
            _ => {
                if val.is_pointer_value() {
                    self.builder.call(self.rt.tagged_to_string, &[val.into()], "ttos")
                        .try_as_basic_value().unwrap_basic()
                } else {
                    self.compile_string_lit("[object]")
                }
            }
        }
    }

    pub(crate) fn compile_ir_intrinsic(&mut self, intrinsic: &lir::Intrinsic, args: &[BasicValueEnum<'ctx>], arg_tys: &[Type], arg_reprs: &[lin_ir::repr::Repr], arg_taken: &[bool], ret_ty: &Type) -> BasicValueEnum<'ctx> {
        use lir::Intrinsic;
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        match intrinsic {
            Intrinsic::Print => {
                if let Some(&arg) = args.first() {
                    // lin_print takes a raw LinString*. The argument may be any value (its
                    // declared param is AnyVal), so convert it to a string first — mirroring
                    // the AST `lin_print` handler. Without this, a boxed TaggedVal* would be
                    // dereferenced as a LinString and print garbage.
                    let in_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                    let str_val = self.to_string_repr_aware(arg, &in_ty, arg_reprs.first());
                    self.builder.call(self.rt.print, &[str_val.into()], "");
                    // `compile_to_string_value`/`ToString` now returns an OWNED (+1) string for
                    // EVERY input type (the Str arm retains; numeric/bool/json arms allocate fresh).
                    // `lin_print` only BORROWS its argument, so this transient string is otherwise
                    // never released — release it here. (Previously the numeric/json fresh-string
                    // case leaked one string per `print(nonStr)`; the Str case was +0 and balanced.
                    // With uniform ownership both are +1, so a single unconditional release is now
                    // correct for all input types.)
                    self.builder.call(self.rt.string_release, &[str_val.into()], "");
                }
                ptr_ty.const_null().into()
            }
            Intrinsic::ToString => {
                let arg = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let in_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                self.to_string_repr_aware(arg, &in_ty, arg_reprs.first())
            }
            Intrinsic::Length => {
                let Some(&arg) = args.first() else {
                    return self.coerce_int_width(self.context.i64_type().const_zero().into(), ret_ty);
                };
                let i32_ty = self.context.i32_type();
                let i64_ty = self.context.i64_type();
                let arg_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                // Dispatch on the argument's STATIC type, mirroring the AST `lin_length`:
                // string→lin_string_length, array→inline header length load, object→lin_object_length,
                // AnyVal/union→lin_length_dyn (runtime tag dispatch). Calling lin_array_length on
                // a boxed AnyVal (TaggedVal*) would read garbage.
                let raw_len = match &arg_ty {
                    Type::Str | Type::StrLit(_) => {
                        self.string_length_inline(arg)
                    }
                    Type::Array(_) | Type::FixedArray(_) => self.array_len_inline(arg).into(),
                    Type::Iterator(_) => {
                        let len_fn = self.get_or_declare_fn("lin_array_length",
                            i64_ty.fn_type(&[ptr_ty.into()], false));
                        self.builder.call(len_fn, &[arg.into()], "ir_alen").try_as_basic_value().unwrap_basic()
                    }
                    // Cluster D: object length dispatch. Sealed records are packed structs
                    // with a statically-known field count; return it as a compile-time constant.
                    // Non-sealed open objects are LinMap* — call lin_map_length.
                    // Named types are treated as unsealed open objects (LinMap* at runtime).
                    ty @ Type::Object { .. } if Self::sealed_fields(ty).is_some() => {
                        let n_fields = Self::sealed_fields(ty).map(|f| f.len()).unwrap_or(0);
                        i64_ty.const_int(n_fields as u64, false).into()
                    }
                    Type::Object { .. } | Type::Named(_) => {
                        let map_len_fn = self.get_or_declare_fn("lin_map_length",
                            i64_ty.fn_type(&[ptr_ty.into()], false));
                        self.builder.call(map_len_fn, &[arg.into()], "ir_olen").try_as_basic_value().unwrap_basic()
                    }
                    // Typed index-signature map `{ K: V }` (ADR-026 + numeric-key): entry count.
                    Type::Map { .. } => {
                        let map_len_fn = self.get_or_declare_fn("lin_map_length",
                            i64_ty.fn_type(&[ptr_ty.into()], false));
                        self.builder.call(map_len_fn, &[arg.into()], "ir_mlen").try_as_basic_value().unwrap_basic()
                    }
                    _ => {
                        // AnyVal / TypeVar / Union — dynamic dispatch on the runtime tag.
                        let len_dyn_fn = self.get_or_declare_fn("lin_length_dyn",
                            i32_ty.fn_type(&[ptr_ty.into()], false));
                        self.builder.call(len_dyn_fn, &[arg.into()], "ir_dynlen").try_as_basic_value().unwrap_basic()
                    }
                };
                // Narrow/widen to the declared result width (length is usually Int32).
                self.coerce_int_width(raw_len, ret_ty)
            }
            Intrinsic::Push => {
                if args.len() >= 2 {
                    let arr = args[0];
                    let elem = args[1];
                    let arr_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                    let elem_ty = arg_tys.get(1).cloned().unwrap_or_else(|| Type::TypeVar(u32::MAX));
                    // A statically FLAT-scalar array (e.g. `val r: Int32[] = []` then `push(r, x)`):
                    // the `[]` literal allocated a FLAT buffer (lin_flat_array_alloc_*), so a tagged
                    // push (`lin_array_push_tagged`) would corrupt it. With a concrete scalar element
                    // the fast path below stores inline, guarded by a non-null array and a matching
                    // runtime `elem_tag`; a null array or a tag mismatch (a `[]` can still be a tagged
                    // buffer) goes through `lin_push_dyn`, which reads the array's runtime `elem_tag`
                    // and coerces the boxed element into the slot. Every other case (union or
                    // dynamic arrays and elements) is routed to `lin_push_dyn` directly. Scalars carry
                    // no refcount, so no RC balancing is needed (the boxed element shell is a fresh
                    // cached/heap box freed after the move). This is the `[]`+push
                    // flat-representation consistency fix (PERFORMANCE.md § Combinator inlining and fusion).
                    //
                    // A SEALED-RECORD ARRAY: pointer-backed (0xFD). The element value arrives as a
                    // STANDALONE sealed-struct pointer (the monomorphized `push$<T>` body constructs
                    // it) and `lin_sealed_ptr_array_push` retains it. The source struct stays owned
                    // (`lower.rs` `push_into_sealed_array` skips the ownership transfer) and is
                    // released at scope exit, balancing the retain. WITHOUT this, a sealed-array
                    // `push` fell through to `tagged_array_push_value`, which materialized a BOXED
                    // LinMap and tagged-pushed it into the sealed buffer -> heap-buffer overflow.
                    // Sealed arrays ONLY (`sealed_array_elem` gates on packable fields); other
                    // record arrays fail safe to the boxed `Object[]` path.
                    // STAGE 3: the packed-sealed-array decision is read from the array operand's
                    // repr (`func.repr`, threaded in as `arg_reprs[0]`) — the pass already applied
                    // the `sealed_array_elem` all-scalar gate. Oracle-proven equal to the former
                    // `sealed_array_elem(&arr_ty).is_some()` decision.
                    //
                    // DUAL-REPR GUARD: also check the ELEMENT's repr. When the element reached the
                    // Push via a `Coerce { sealed → TypeVar }` (a leftover checker inference var
                    // that was never fully resolved to the concrete type), codegen boxes it via
                    // `lin_box_record` (TAG_RECORD). Its repr is `Boxed(Opaque)`, not
                    // `Packed(struct)`. In that case the packed fast path is WRONG (it would pass a
                    // boxed pointer to `lin_sealed_ptr_array_push` which expects a raw struct ptr).
                    // Fall through to `lin_push_dyn`, which handles TAG_RECORD→0xFD correctly.
                    // This case arises inside the monomorphized stdlib flatMap body, where the inner
                    // `x` param retains an unresolved inference TypeVar from the stdlib AST.
                    if let (Some(arr_repr), Some(elem_repr)) = (arg_reprs.first(), arg_reprs.get(1)) {
                        if lin_ir::rc_insert::push_takes_over_packed_elem(arr_repr, elem_repr) {
                            // 0xFD pointer-backed array: the array takes over the element's reference (the pass
                            // consumes the operand; `push_takes_over_packed_elem`).
                            self.sealed_ptr_array_push_owned_inline(arr, elem);
                            return ptr_ty.const_null().into();
                        }
                    }
                    let arr_elem_flat = matches!(&arr_ty, Type::Array(e) if Self::is_flat_scalar(e));
                    // A statically concrete flat-scalar array receiving a concrete scalar of the same
                    // static element type (or another integer, width-converted): when the buffer is
                    // flat with exactly that element tag, store inline with no box or dynamic
                    // dispatch. Union-typed arrays and `AnyVal[]` (which may hold a flat buffer) are
                    // excluded and keep `lin_push_dyn`.
                    if let Type::Array(e) = &arr_ty {
                        let e = (**e).clone();
                        let direct = Self::is_flat_scalar(&e)
                            && arr.is_pointer_value()
                            && (elem.is_int_value() || elem.is_float_value())
                            && Self::is_flat_scalar(&elem_ty)
                            && ((elem_ty == e && elem.get_type() == self.llvm_type(&e))
                                || (e.is_integer() && elem_ty.is_integer() && elem.is_int_value()));
                        if direct {
                            let val = if elem_ty == e {
                                elem
                            } else {
                                let tgt = self.llvm_type(&e).into_int_type();
                                let iv = elem.into_int_value();
                                let (from, to) = (iv.get_type().get_bit_width(), tgt.get_bit_width());
                                if from == to {
                                    elem
                                } else if to > from {
                                    if elem_ty.is_signed() {
                                        self.builder.int_s_extend(iv, tgt, "push_sext").into()
                                    } else {
                                        self.builder.int_z_extend(iv, tgt, "push_zext").into()
                                    }
                                } else {
                                    self.builder.int_truncate(iv, tgt, "push_trunc").into()
                                }
                            };
                            // A `[]` literal can still be a tagged buffer at runtime despite a flat static
                            // type, so guard on the header's elem_tag and keep the dynamic path for that.
                            // `lin_push_dyn` also tolerates a null array, so null goes there too.
                            let i8_ty = self.context.i8_type();
                            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                            let tag_b = self.context.append_basic_block(llvm_fn, "push_tagchk");
                            let flat_b = self.context.append_basic_block(llvm_fn, "push_flat");
                            let dyn_b = self.context.append_basic_block(llvm_fn, "push_dyn");
                            let done_b = self.context.append_basic_block(llvm_fn, "push_done");
                            let arr_int = self.builder.ptr_to_int(arr.into_pointer_value(), self.context.i64_type(), "push_arr_i");
                            let is_null = self.builder.int_compare(inkwell::IntPredicate::EQ, arr_int, self.context.i64_type().const_zero(), "push_arr_null");
                            self.builder.conditional_branch(is_null, dyn_b, tag_b);
                            self.builder.position_at_end(tag_b);
                            let tag_p = unsafe {
                                self.builder.gep(i8_ty, arr.into_pointer_value(), &[self.context.i64_type().const_int(4, false)], "push_tag_p")
                            };
                            let tag = self.builder.load(i8_ty, tag_p, "push_tag").into_int_value();
                            self.tbaa_tag_hdr(tag.into());
                            let want = i8_ty.const_int(self.flat_elem_tag(&e) as u64, false);
                            let is_flat = self.builder.int_compare(inkwell::IntPredicate::EQ, tag, want, "push_is_flat");
                            self.builder.conditional_branch(is_flat, flat_b, dyn_b);
                            self.builder.position_at_end(flat_b);
                            self.flat_array_push(arr, val, &e);
                            self.builder.unconditional_branch(done_b);
                            self.builder.position_at_end(dyn_b);
                            let stub = format!("__lin_push_boxed_{}.cold", Self::flat_suffix(&elem_ty));
                            let params = [ptr_ty.into(), elem.get_type().into()];
                            self.call_cold_stub(&stub, &params, &[arr.into(), elem.into()], |cg, forwarded| {
                                let elem = cg.builder.get_insert_block().unwrap().get_parent().unwrap().get_nth_param(1).unwrap();
                                let boxed = cg.box_value(elem, &elem_ty);
                                let push_dyn_fn = cg.get_or_declare_fn("lin_push_dyn",
                                    cg.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                                cg.builder.call(push_dyn_fn, &[forwarded[0], boxed.into()], "");
                                cg.builder.call(cg.rt.tagged_release, &[boxed.into()], "");
                            });
                            self.builder.unconditional_branch(done_b);
                            self.builder.position_at_end(done_b);
                            return ptr_ty.const_null().into();
                        }
                    }
                    // An `AnyVal[]` array (`Array(TypeVar(MAX))`, the AnyVal/wildcard element) can hold a
                    // FLAT runtime array at runtime — a concrete `Int32[]` boxed into an `AnyVal`-typed
                    // slot keeps its flat representation. A static tagged push would do a 16-byte
                    // TaggedVal write into a 4-byte flat slot → heap corruption (`free(): invalid
                    // pointer`). Route the dynamic-element case through `lin_push_dyn`, which reads
                    // the array's runtime `elem_tag` and coerces the boxed element into the correct
                    // (flat or tagged) slot. This is the `push$AnyVal` / `push(jsonArr, …)` case (e.g.
                    // `(a: AnyVal) => push(a, 1)` applied to a flat `Int32[]`).
                    let arr_elem_dynamic = matches!(&arr_ty, Type::Array(e) if Self::is_union_type(e));
                    // A UNION/AnyVal element pushed into a CONCRETE heap `T[]` (e.g. an `AnyVal`-typed
                    // loop element flowing into a `String[]` accumulator — flatMap's inner
                    // `inner.for(x => push(result, x))`), or into an `Iterator<T>` buffer (`lin_iter`'s
                    // eager output, a tagged array, whatever `T` is). `rc_insert` models `Push` of a union
                    // element as a borrow (it RETAINS the element's inner, `union_use`), so the move push (`lin_array_push_tagged`,
                    // no retain) would leave the result holding a borrowed inner that the source frees
                    // → UAF. Route through the retaining `lin_push_dyn` to honour that contract. The
                    // element is already a boxed TaggedVal (union), so no fresh box / extra release.
                    let union_elem_into_concrete = Self::is_union_type(&elem_ty)
                        && matches!(&arr_ty, Type::Array(_) | Type::Iterator(_));
                    if Self::is_union_type(&arr_ty) || arr_elem_flat || arr_elem_dynamic || union_elem_into_concrete {
                        // arr may be a boxed TaggedVal* wrapping a LinArray* (flat or tagged), or a
                        // raw flat LinArray*. Unbox if boxed, then lin_push_dyn dispatches on elem_tag.
                        let arr_raw = if Self::is_union_type(&arr_ty) {
                            self.builder.call(self.rt.unbox_ptr, &[arr.into()], "ir_push_arr").try_as_basic_value().unwrap_basic()
                        } else {
                            arr
                        };
                        // Sum-type unions (Packed(SumNode) repr) are NOT already-boxed TaggedVal*
                        // even though is_union_type returns true — their runtime value is a raw
                        // *SumNode. box_value materializes *SumNode → fresh LinMap → TaggedVal*.
                        // Who owns the node's reference afterwards depends on the ownership pass: when it took
                        // the element's class (`arg_taken`) it models this push as consuming the operand and
                        // emits no release, so the push drops the reference itself once the array slot holds
                        // its own; otherwise the lowerer's scope-exit Release still balances the caller's
                        // reference and the push must leave it alone. The fresh TaggedVal shell is released
                        // below either way (tagged_release handles both shell + inner).
                        let elem_node_consumed = arg_taken.get(1).copied().unwrap_or(false)
                            && Self::is_sum_type(&elem_ty)
                            && elem.is_pointer_value()
                            && arg_reprs.get(1).map_or(false, |r| r.sumnode_sum_ty().is_some());
                        // A `T | Null` (sealed record) element is a RAW struct pointer-or-null (PERFORMANCE.md § Nullable records), not
                        // a TaggedVal*, though `is_union_type` says union: box it (TAG_RECORD / TAG_NULL).
                        let elem_repr = arg_reprs.get(1);
                        let nr_fields = Self::nullable_sealed_record_type(&elem_ty).cloned()
                            .or_else(|| elem_repr.and_then(|r| r.nullable_record_fields().cloned()));
                        let elem_is_raw_nr = elem.is_pointer_value()
                            && (elem_repr.map_or(false, |r| r.nullable_record_fields().is_some())
                                || (nr_fields.is_some()
                                    && !matches!(elem_repr, Some(lin_ir::repr::Repr::Boxed(_)))));
                        let elem_is_fresh_box = !Self::is_union_type(&elem_ty) || Self::is_sum_type(&elem_ty) || elem_is_raw_nr;
                        // A packed sum node is stored as a keep-packed `TAG_SUMNODE` box (O(1), shares the
                        // node) instead of a materialised `LinMap`. `lin_push_dyn` retains the node for the
                        // slot, so only the shell is reclaimed afterwards; the caller's own reference is
                        // handled by `elem_node_consumed` below.
                        let elem_is_kp_sum = Self::is_sum_type(&elem_ty)
                            && !elem_is_raw_nr
                            && elem.is_pointer_value()
                            && matches!(&arr_ty, Type::Array(e) if Type::same_sum_tags(e, &elem_ty));
                        // The temp is a raw `*SumNode` only when its repr says so; a boxed sum value
                        // (a `TaggedVal*`) is projected to a node first.
                        let elem_is_boxed_sum = elem_is_kp_sum
                            && elem_repr.map_or(false, |r| r.sumnode_sum_ty().is_none());
                        if elem_is_kp_sum && !elem_is_boxed_sum && !Self::is_union_type(&arr_ty) {
                            // The slot takes over a reference to the node: the caller's own when the pass
                            // consumed the operand, a fresh retain otherwise.
                            let node = elem.into_pointer_value();
                            if !elem_node_consumed {
                                self.emit_rc_retain_inline(node);
                            }
                            self.sum_array_push_owned_inline(arr_raw, node);
                            return ptr_ty.const_null().into();
                        }
                        let mut projected_node = None;
                        let elem_tagged = if elem_is_boxed_sum {
                            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                            let node = self.sumnode_project_from_boxed(elem, &elem_ty, &elem_ty, llvm_fn);
                            projected_node = Some(node);
                            self.compile_ir_box_keep_sumnode(node)
                        } else if elem_is_kp_sum {
                            self.compile_ir_box_keep_sumnode(elem)
                        } else if elem_is_raw_nr {
                            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                            self.box_nullable_record(elem.into_pointer_value(), llvm_fn)
                        } else if elem_is_fresh_box
                            && elem.is_pointer_value()
                            && Self::sealed_fields(&elem_ty).is_some()
                            && !matches!(elem_repr, Some(lin_ir::repr::Repr::Boxed(_)))
                            && (matches!(&arr_ty, Type::TypeVar(_))
                                || matches!(&arr_ty, Type::Array(e) if matches!(**e, Type::TypeVar(_))))
                        {
                            // A sealed record pushed into an `AnyVal` array:
                            // wrap it O(1) as TAG_RECORD, the same box the sealed→AnyVal Coerce uses
                            // (Stage 6a), instead of materialising an O(fields) LinMap per push.
                            self.builder.call(self.rt.box_record, &[elem.into()], "boxrec")
                                .try_as_basic_value().unwrap_basic()
                        } else if elem_is_fresh_box {
                            self.box_value(elem, &elem_ty)
                        } else { elem };
                        let push_dyn_fn = self.get_or_declare_fn("lin_push_dyn",
                            self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                        let owns_nothing = matches!(&arr_ty, Type::Array(e) if Self::owns_nothing(e));
                        if owns_nothing && arr_raw.is_pointer_value() && elem_tagged.is_pointer_value() {
                            self.push_boxed_scalar(arr_raw.into_pointer_value(), elem_tagged.into_pointer_value(), push_dyn_fn);
                        } else {
                            self.builder.call(push_dyn_fn, &[arr_raw.into(), elem_tagged.into()], "");
                        }
                        if elem_is_kp_sum {
                            let free_box = self.get_or_declare_fn("lin_tagged_free_box",
                                self.context.void_type().fn_type(&[ptr_ty.into()], false));
                            self.builder.call(free_box, &[elem_tagged.into()], "");
                            // The projection is a fresh +1 the slot's own retain does not consume.
                            if let Some(node) = projected_node {
                                self.emit_sumnode_release_inline(node.into_pointer_value(), &elem_ty);
                            }
                        } else if elem_is_fresh_box && elem_tagged.is_pointer_value() {
                            self.builder.call(self.rt.tagged_release, &[elem_tagged.into()], "");
                        }
                        // A consumed raw `*SumNode` element: the slot holds its own reference (the keep-packed
                        // retain, or the materialized copy a different-layout or dynamic array stores), so the
                        // caller's is dropped here.
                        if elem_node_consumed {
                            let total = Self::sumnode_total_size(&elem_ty);
                            self.builder.call(self.rt.sumnode_release,
                                &[elem.into(), self.context.i64_type().const_int(total, false).into()], "");
                        }
                        // `box_nullable_record` retained the struct (+1) and `lin_push_dyn` retained it
                        // again (+1) before the shell release dropped one; the IR already gave the
                        // element's +1 to the array (consuming insert), so drop the surplus reference.
                        if elem_is_raw_nr {
                            if let Some(f) = &nr_fields {
                                self.emit_raw_nullable_record_release(elem.into_pointer_value(), f);
                            }
                        }
                    } else {
                        // arr is a raw tagged LinArray* of known element type (move semantics).
                        self.tagged_array_push_value(arr, elem, &elem_ty);
                    }
                }
                ptr_ty.const_null().into()
            }
            Intrinsic::ArrayAlloc => {
                let cap = match args.first() {
                    Some(c) => c.into_int_value(),
                    None => self.context.i64_type().const_int(4, false),
                };
                // Sealed-record element: allocate a 0xFD pointer-backed array so that
                // Push and field-read ops see a uniform 0xFD layout. lin_array_alloc
                // yields a 0xFF tagged array which mismatches the 0xFD read path and
                // causes a garbage-pointer crash on field access (type_seed mismatch).
                if let Some(fields) = Self::sealed_array_elem(ret_ty).map(|f| f.clone()) {
                    return self.sealed_ptr_array_alloc(cap, &fields, "ir_sarr_alloc");
                }
                // A list of flags is filled by `push`, which takes either form.
                if matches!(ret_ty, Type::Array(e) if **e == Type::Bool) {
                    let alloc_fn = self.get_or_declare_fn("lin_flat_array_alloc_bool",
                        ptr_ty.fn_type(&[self.context.i64_type().into()], false));
                    return self.builder.call(alloc_fn, &[cap.into()], "ir_balloc").try_as_basic_value().unwrap_basic();
                }
                self.tagged_array_alloc(cap, ret_ty, "ir_arr_alloc")
            }
            Intrinsic::FlatArrayAlloc(kind) => {
                let cap = match args.first() {
                    Some(c) => c.into_int_value(),
                    None => self.context.i64_type().const_int(4, false),
                };
                let alloc_fn = self.get_or_declare_fn(
                    &format!("lin_flat_array_alloc_{}", kind.suffix()),
                    ptr_ty.fn_type(&[self.context.i64_type().into()], false));
                let arr = self.builder.call(alloc_fn, &[cap.into()], "ir_falloc").try_as_basic_value().unwrap_basic();
                self.mark_flat_array_alloc_call(arr);
                arr
            }
            Intrinsic::FlatArrayPush(kind) => {
                if args.len() >= 2 {
                    let elem_ty = kind.elem_type();
                    self.flat_array_push(args[0], args[1], &elem_ty);
                }
                ptr_ty.const_null().into()
            }
            Intrinsic::FlatArrayWrite(kind) => {
                if args.len() >= 3 {
                    let elem_ty = kind.elem_type();
                    self.flat_array_write(args[0], args[1].into_int_value(), args[2], &elem_ty);
                }
                ptr_ty.const_null().into()
            }
            Intrinsic::FlatArraySetLen => {
                if args.len() >= 2 {
                    self.flat_array_set_len(args[0], args[1].into_int_value());
                }
                ptr_ty.const_null().into()
            }
            Intrinsic::FlatArrayIsPacked(kind) => {
                self.flat_array_is_packed(args[0], &kind.elem_type()).into()
            }
            Intrinsic::ArrayIsRecords => self.array_is_records(args[0]).into(),
            Intrinsic::ArrayHoldsRecordPointers => self.array_holds_record_pointers(args[0]).into(),
            Intrinsic::ListJoined { first, second, reversed } => {
                let i8_ty = self.context.i8_type();
                let i64_ty = self.context.i64_type();
                let want = match ret_ty {
                    Type::Array(elem) if Self::is_flat_scalar(elem) => self.flat_elem_tag(elem),
                    _ => 0xFF,
                };
                let mut call: Vec<inkwell::values::BasicMetadataValueEnum> = Vec::new();
                for (kind, operand) in [first, second].into_iter().zip(args.chunks(3)) {
                    call.push(operand[0].into());
                    call.push(i8_ty.const_int(*kind as u64, false).into());
                    for bound in &operand[1..] {
                        call.push(self.builder.int_s_extend(bound.into_int_value(), i64_ty, "list_bound").into());
                    }
                }
                call.push(i8_ty.const_int(*reversed as u64, false).into());
                call.push(i8_ty.const_int(want as u64, false).into());
                let operand: [inkwell::types::BasicMetadataTypeEnum; 4] =
                    [ptr_ty.into(), i8_ty.into(), i64_ty.into(), i64_ty.into()];
                let params: Vec<_> = operand.iter().chain(&operand).copied().chain([i8_ty.into(), i8_ty.into()]).collect();
                let f = self.get_or_declare_fn("lin_list_joined", ptr_ty.fn_type(&params, false));
                self.builder.call(f, &call, "list_joined").try_as_basic_value().unwrap_basic()
            }
            Intrinsic::ListView { range } => {
                let i8_ty = self.context.i8_type();
                let i64_ty = self.context.i64_type();
                // `lin_runtime::array::ListView`: the 64-byte list header and its source.
                let header = self.entry_alloca(i64_ty.array_type(9), "list_view_header");
                let mut call: Vec<inkwell::values::BasicMetadataValueEnum> =
                    vec![header.into(), args[0].into(), i8_ty.const_int(*range as u64, false).into()];
                for bound in &args[1..] {
                    call.push(self.builder.int_s_extend(bound.into_int_value(), i64_ty, "view_bound").into());
                }
                let params = [ptr_ty.into(), ptr_ty.into(), i8_ty.into(), i64_ty.into(), i64_ty.into()];
                let f = self.get_or_declare_fn("lin_list_view", ptr_ty.fn_type(&params, false));
                self.builder.call(f, &call, "list_view").try_as_basic_value().unwrap_basic()
            }
            Intrinsic::ListCopy | Intrinsic::ListReversed => {
                let list_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                let list = if Self::is_union_type(&list_ty) {
                    self.builder.call(self.rt.unbox_ptr, &[args[0].into()], "list_unbox").try_as_basic_value().unwrap_basic()
                } else {
                    args[0]
                };
                let i8_ty = self.context.i8_type();
                let i64_ty = self.context.i64_type();
                // A list of numbers comes back as the flat buffer its type promises, whatever stored the source.
                let want = match ret_ty {
                    Type::Array(elem) if Self::is_flat_scalar(elem) => self.flat_elem_tag(elem),
                    _ => 0xFF,
                };
                let want = i8_ty.const_int(want as u64, false);
                let copy = if matches!(intrinsic, Intrinsic::ListCopy) {
                    let start = self.builder.int_s_extend(args[1].into_int_value(), i64_ty, "list_start");
                    let end = self.builder.int_s_extend(args[2].into_int_value(), i64_ty, "list_end");
                    let f = self.get_or_declare_fn("lin_list_copy",
                        ptr_ty.fn_type(&[ptr_ty.into(), i64_ty.into(), i64_ty.into(), i8_ty.into()], false));
                    self.builder.call(f, &[list.into(), start.into(), end.into(), want.into()], "list_copy")
                        .try_as_basic_value().unwrap_basic()
                } else {
                    let f = self.get_or_declare_fn("lin_list_reversed",
                        ptr_ty.fn_type(&[ptr_ty.into(), i8_ty.into()], false));
                    self.builder.call(f, &[list.into(), want.into()], "list_reversed")
                        .try_as_basic_value().unwrap_basic()
                };
                // A record list can be stored tagged under its type; the copy of one is packed.
                if Self::sealed_array_elem(ret_ty).is_none() {
                    return copy;
                }
                let records = self.sealed_array_project_owned(copy, ret_ty, ret_ty, true);
                self.builder.call(self.rt.array_release, &[copy.into()], "");
                records
            }
            Intrinsic::ListWindows => {
                let i8_ty = self.context.i8_type();
                let i64_ty = self.context.i64_type();
                let want = match ret_ty {
                    Type::Array(window) => match window.as_ref() {
                        Type::Array(elem) if Self::is_flat_scalar(elem) => self.flat_elem_tag(elem),
                        _ => 0xFF,
                    },
                    _ => 0xFF,
                };
                let width = self.builder.int_s_extend(args[1].into_int_value(), i64_ty, "window_width");
                let f = self.get_or_declare_fn("lin_list_windows",
                    ptr_ty.fn_type(&[ptr_ty.into(), i64_ty.into(), i8_ty.into()], false));
                let want = i8_ty.const_int(want as u64, false);
                self.builder.call(f, &[args[0].into(), width.into(), want.into()], "list_windows")
                    .try_as_basic_value().unwrap_basic()
            }
            Intrinsic::CheckIndex => {
                let (index, len) = (args[0].into_int_value(), args[1].into_int_value());
                let inside = self.builder.int_compare(inkwell::IntPredicate::ULT, index, len, "index_inside");
                let function = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                let fault = self.context.append_basic_block(function, "index_fault");
                let next = self.context.append_basic_block(function, "index_ok");
                self.builder.conditional_branch(inside, next, fault);
                self.builder.position_at_end(fault);
                let i64_ty = self.context.i64_type();
                let raise = self.get_or_declare_fn(
                    "lin_array_index_fault",
                    self.context.void_type().fn_type(&[i64_ty.into(), i64_ty.into(), ptr_ty.into()], false),
                );
                let loc = self.fault_loc_arg();
                self.builder.call(raise, &[index.into(), len.into(), loc.into()], "");
                self.builder.unreachable();
                self.builder.position_at_end(next);
                ptr_ty.const_null().into()
            }
            Intrinsic::FlatArrayGetChecked(kind) => {
                self.tuple_scalar_get(args[0], args[1].into_int_value(), &kind.elem_type(), false)
            }
            Intrinsic::StringConcat | Intrinsic::Concat => {
                if args.len() >= 2 {
                    let a = args[0];
                    let b = args[1];
                    let rt_concat = self.get_or_declare_fn("lin_string_concat",
                        ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                    self.builder.call(rt_concat, &[a.into(), b.into()], "ir_cat").try_as_basic_value().unwrap_basic()
                } else { ptr_ty.const_null().into() }
            }
            Intrinsic::StringBuildN => {
                // lin_string_build_n(parts: *const *const LinString, n: u32) -> *mut LinString
                // Entry-block [ptr; N] scratch (reused per iteration, never grown in loops), store each
                // part, pass its address + count.
                let n = args.len() as u32;
                if n == 0 {
                    // Empty interpolation: produce an empty string literal.
                    let rt_build = self.get_or_declare_fn("lin_string_build_n",
                        ptr_ty.fn_type(&[ptr_ty.into(), self.context.i32_type().into()], false));
                    let nil = ptr_ty.const_null();
                    self.builder.call(rt_build, &[nil.into(), self.context.i32_type().const_zero().into()], "ir_bld0")
                        .try_as_basic_value().unwrap_basic()
                } else {
                    let arr_ty = ptr_ty.array_type(n);
                    let slot = self.entry_alloca(arr_ty, "bldn_parts");
                    for (i, &part) in args.iter().enumerate() {
                        // GEP: index into arr_ty at element i.
                        let elem_ptr = unsafe {
                            self.builder.in_bounds_gep(
                                arr_ty,
                                slot,
                                &[
                                    self.context.i32_type().const_zero(),
                                    self.context.i32_type().const_int(i as u64, false),
                                ],
                                &format!("bldn_slot{i}"),
                            )
                        };
                        self.builder.store(elem_ptr, part);
                    }
                    let rt_build = self.get_or_declare_fn("lin_string_build_n",
                        ptr_ty.fn_type(&[ptr_ty.into(), self.context.i32_type().into()], false));
                    let n_val = self.context.i32_type().const_int(n as u64, false);
                    self.builder.call(rt_build, &[slot.into(), n_val.into()], "ir_bldn")
                        .try_as_basic_value().unwrap_basic()
                }
            }
            Intrinsic::Async | Intrinsic::AsyncLast => {
                // async(thunk): hand the UNEVALUATED thunk closure to the runtime, which spawns
                // an OS thread, deep-copies the captured env (Option C), runs the thunk inside a
                // fault boundary, and returns a LinPromise*. The thunk may arrive boxed (a
                // AnyVal-typed parameter, as in std/async's `async(f: AnyVal)`) — unbox to the raw
                // closure struct first.
                //
                // The `pool.async(f)` dot form desugars to `lin_async(pool, f)` (2 args): the
                // first arg is the ThreadPool. We route that to lin_pool_async_one (enqueue) so
                // the thunk runs on a pool worker instead of a fresh thread (spec §24.5).
                let thunk = args.last().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let thunk_ty = arg_tys.last().cloned().unwrap_or(Type::Null);
                let thunk = if Self::is_union_type(&thunk_ty) && thunk.is_pointer_value() {
                    self.builder.call(self.rt.unbox_ptr, &[thunk.into()], "ir_async_cls").try_as_basic_value().unwrap_basic()
                } else { thunk };
                let last = *intrinsic == Intrinsic::AsyncLast;
                let raw = if args.len() >= 2 {
                    // pool.async(f): args[0] is the pool handle, boxed as TAG_HANDLE — unbox to
                    // the raw *LinThreadPool.
                    let pool = self.unbox_handle(args[0]);
                    let pool_async_fn = self.get_or_declare_fn(if last { "lin_pool_async_one_last" } else { "lin_pool_async_one" },
                        ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                    self.builder.call(pool_async_fn, &[pool.into(), thunk.into()], "ir_pool_async").try_as_basic_value().unwrap_basic()
                } else {
                    let spawn_fn = self.get_or_declare_fn(if last { "lin_async_spawn_last" } else { "lin_async_spawn" },
                        ptr_ty.fn_type(&[ptr_ty.into()], false));
                    self.builder.call(spawn_fn, &[thunk.into()], "ir_async_spawn").try_as_basic_value().unwrap_basic()
                };
                // Box the raw *LinPromise into a TaggedVal*(TAG_PROMISE) so it round-trips
                // through TypeVar slots and arrays (e.g. race([...])).
                self.box_promise(raw)
            }
            Intrinsic::Await | Intrinsic::AwaitLast => {
                let promise = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                // The promise arrives boxed (TAG_PROMISE); unbox to the raw *LinPromise.
                let raw = self.unbox_promise(promise);
                let symbol = match intrinsic {
                    Intrinsic::AwaitLast => "lin_await_promise_last",
                    _ => "lin_await_promise",
                };
                let await_fn = self.get_or_declare_fn(symbol,
                    ptr_ty.fn_type(&[ptr_ty.into()], false));
                let tagged = self.builder.call(await_fn, &[raw.into()], "ir_await").try_as_basic_value().unwrap_basic();
                // Unbox to the (concrete) result type if needed.
                if !Self::is_union_type(ret_ty) && *ret_ty != Type::Null {
                    self.unbox_tagged_val_to_type(tagged, ret_ty)
                } else {
                    tagged
                }
            }
            Intrinsic::Exit => {
                if let Some(&code) = args.first() {
                    let exit_fn = self.get_or_declare_fn("exit",
                        self.context.void_type().fn_type(&[self.context.i32_type().into()], false));
                    if code.is_int_value() {
                        self.builder.call(exit_fn, &[code.into_int_value().into()], "");
                    }
                }
                ptr_ty.const_null().into()
            }
            // parallel(tasks): hand the (unboxed) array of thunk closures to the runtime, which
            // spawns all of them on OS threads then joins in order (order-preserving) and
            // returns a fresh tagged array of boxed results. A faulting task yields an Error in
            // its slot. `tasks` arrives boxed (AnyVal-typed param) — unbox to the raw LinArray*.
            Intrinsic::Parallel => {
                let tasks = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                // Unbox only when the arg arrives boxed (an `AnyVal`/union `TaggedVal*`); a concrete
                // `(() => T)[]` param is already a bare `LinArray*` (unboxing it reads `len` as a ptr).
                // Decided from the static type, as `Race` does: the repr lattice cannot tell the two apart
                // (a bare `LinArray*` and a `TaggedVal*` are both `Boxed(Opaque)`).
                let tasks_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                let arr_unboxed = if !tasks.is_pointer_value() {
                    ptr_ty.const_null().into()
                } else if Self::is_union_type(&tasks_ty) {
                    self.builder.call(self.rt.unbox_ptr, &[tasks.into()], "ir_par_arr").try_as_basic_value().unwrap_basic()
                } else { tasks };
                let par_fn = self.get_or_declare_fn("lin_parallel",
                    ptr_ty.fn_type(&[ptr_ty.into()], false));
                self.builder.call(par_fn, &[arr_unboxed.into()], "ir_parallel").try_as_basic_value().unwrap_basic()
            }
            // race(promises): hand the promise array to lin_race → first-to-complete promise.
            // Unbox only when the arg arrives boxed (an `AnyVal`/union-typed `TaggedVal*` wrapping the
            // `LinArray*`); a concrete `Promise<T>[]` param is already a bare `LinArray*` — unboxing
            // that would read garbage (the array header is not a tagged box).
            Intrinsic::Race => {
                let promises = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let promises_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                let arr_unboxed = if Self::is_union_type(&promises_ty) && promises.is_pointer_value() {
                    self.builder.call(self.rt.unbox_ptr, &[promises.into()], "ir_race_arr").try_as_basic_value().unwrap_basic()
                } else { promises };
                let race_fn = self.get_or_declare_fn("lin_race",
                    ptr_ty.fn_type(&[ptr_ty.into()], false));
                let raw = self.builder.call(race_fn, &[arr_unboxed.into()], "ir_race").try_as_basic_value().unwrap_basic();
                self.box_promise(raw)
            }
            // timeout(promise, ms): lin_timeout(promise, ms) → settled promise (orig value or null).
            Intrinsic::Timeout => {
                let i32_ty = self.context.i32_type();
                let promise = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let ms = args.get(1).copied().unwrap_or_else(|| i32_ty.const_zero().into());
                let ms_i32 = if ms.is_int_value() {
                    self.builder.int_s_extend_or_bit_cast(ms.into_int_value(), i32_ty, "ir_to_ms")
                } else { i32_ty.const_zero() };
                let raw_p = self.unbox_promise(promise);
                let to_fn = self.get_or_declare_fn("lin_timeout",
                    ptr_ty.fn_type(&[ptr_ty.into(), i32_ty.into()], false));
                let raw = self.builder.call(to_fn, &[raw_p.into(), ms_i32.into()], "ir_timeout").try_as_basic_value().unwrap_basic();
                self.box_promise(raw)
            }
            // retry(thunk, n): unbox the thunk closure, lin_retry(thunk, n) → settled promise.
            Intrinsic::Retry => {
                let i32_ty = self.context.i32_type();
                let thunk = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let thunk_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                let thunk = if Self::is_union_type(&thunk_ty) && thunk.is_pointer_value() {
                    self.builder.call(self.rt.unbox_ptr, &[thunk.into()], "ir_retry_cls").try_as_basic_value().unwrap_basic()
                } else { thunk };
                let n = args.get(1).copied().unwrap_or_else(|| i32_ty.const_int(1, false).into());
                let n_i32 = if n.is_int_value() {
                    self.builder.int_s_extend_or_bit_cast(n.into_int_value(), i32_ty, "ir_retry_n")
                } else { i32_ty.const_int(1, false) };
                let retry_fn = self.get_or_declare_fn("lin_retry",
                    ptr_ty.fn_type(&[ptr_ty.into(), i32_ty.into()], false));
                let raw = self.builder.call(retry_fn, &[thunk.into(), n_i32.into()], "ir_retry").try_as_basic_value().unwrap_basic();
                self.box_promise(raw)
            }
            // threadPool(n) → lin_thread_pool_new(n).
            Intrinsic::ThreadPool => {
                let i32_ty = self.context.i32_type();
                let n = args.first().copied().unwrap_or_else(|| i32_ty.const_int(2, false).into());
                let n_i32 = if n.is_int_value() { n.into_int_value() } else { i32_ty.const_int(2, false) };
                let pool_fn = self.get_or_declare_fn("lin_thread_pool_new",
                    ptr_ty.fn_type(&[i32_ty.into()], false));
                let raw = self.builder.call(pool_fn, &[n_i32.into()], "ir_pool").try_as_basic_value().unwrap_basic();
                // Box the raw *LinThreadPool so it round-trips through TypeVar slots / AnyVal params.
                self.box_handle(raw)
            }
            // worker(handler, onClose) → lin_worker_new(h_fn, h_env, h_has, c_fn, c_env, c_has).
            // Both handler and onClose arrive as (possibly boxed) closure values; extract each
            // closure's (fn_ptr, env_ptr, has_env). The worker thread keeps the handler env
            // (thread-confined, §24.6.4) for its lifetime.
            Intrinsic::Worker => {
                let i8_ty = self.context.i8_type();
                let handler = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let handler_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                let (h_fn, h_env, h_has, h_cls) = self.extract_closure_fields_full(handler, &handler_ty);
                let onclose = args.get(1).copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let onclose_ty = arg_tys.get(1).cloned().unwrap_or(Type::Null);
                let (c_fn, c_env, c_has, c_cls) = self.extract_closure_fields_full(onclose, &onclose_ty);
                // Hand the runtime the handler/onClose closure-struct pointers. `lin_worker_new`
                // deep-copies their captured state for the worker (#403) and does NOT retain the
                // structs: the worker thread outlives the frame that built it (the factory in spec
                // §24.6.4 RETURNS the worker) but only runs the static code against its private env
                // copies, so the building frame's `lin_closure_release` is safe.
                let worker_fn = self.get_or_declare_fn("lin_worker_new",
                    ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), i8_ty.into(), ptr_ty.into(), ptr_ty.into(), i8_ty.into(), ptr_ty.into(), ptr_ty.into()], false));
                let raw = self.builder.call(worker_fn,
                    &[h_fn.into(), h_env.into(), h_has.into(), c_fn.into(), c_env.into(), c_has.into(), h_cls.into(), c_cls.into()],
                    "ir_worker").try_as_basic_value().unwrap_basic();
                // Box the raw *LinWorker so it round-trips through TypeVar slots / AnyVal params.
                self.box_handle(raw)
            }
            // serve(handler, port) → lin_serve(h_fn, h_env, h_has, port). Dot-syntax
            // `router.serve(3000)` desugars to `serve(router, 3000)`, so args[0] is the
            // handler closure and args[1] is the port. Blocks forever (returns Null).
            Intrinsic::Serve => {
                let i8_ty = self.context.i8_type();
                let i32_ty = self.context.i32_type();
                let handler = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let handler_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                let (h_fn, h_env, h_has) = self.extract_closure_fields(handler, &handler_ty);
                let port = args.get(1).copied().unwrap_or_else(|| i32_ty.const_zero().into());
                let port_i32 = if port.is_int_value() {
                    self.builder.int_s_extend_or_bit_cast(port.into_int_value(), i32_ty, "ir_serve_port")
                } else {
                    i32_ty.const_zero()
                };
                let serve_fn = self.get_or_declare_fn("lin_serve",
                    ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), i8_ty.into(), i32_ty.into()], false));
                self.builder.call(serve_fn,
                    &[h_fn.into(), h_env.into(), h_has.into(), port_i32.into()],
                    "ir_serve").try_as_basic_value().unwrap_basic()
            }
            // shared(v) → lin_shared_new(boxed v) → boxed Shared (TAG_SHARED). v may arrive
            // concrete; box it so the runtime receives a TaggedVal* to deep-copy in.
            Intrinsic::DeepClone | Intrinsic::ShallowClone => {
                let v = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let v_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                // A number, flag or `{ i1, i64 }` pair is its own copy.
                if !v.is_pointer_value() {
                    return v;
                }
                let raw_nr = matches!(arg_reprs.first(), Some(lin_ir::repr::Repr::Packed(lin_ir::repr::Layout::NullableRecord { .. })));
                let v_boxed = self.box_arg_for_transfer(v, &v_ty, raw_nr);
                let name = if matches!(intrinsic, Intrinsic::DeepClone) { "lin_deep_clone" } else { "lin_shallow_clone" };
                let f = self.get_or_declare_fn(name, ptr_ty.fn_type(&[ptr_ty.into()], false));
                let tagged = self.builder.call(f, &[v_boxed.into()], name).try_as_basic_value().unwrap_basic();
                self.release_materialised_sum_box(v, v_boxed, &v_ty, raw_nr, arg_reprs.first());
                self.finish_copied_box(tagged, ret_ty)
            }
            Intrinsic::SharedNew => {
                let v = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let v_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                // Box on the static type, not `is_pointer_value()` (see the `Intrinsic::Message` note): a
                // raw heap pointer (`LinObject*`/`LinArray*`/`LinString*`) is not a boxed TaggedVal, and
                // `lin_shared_*` deep-copies a boxed value across the thread boundary. Only an already-boxed
                // (`is_union_type`) value passes through unboxed.
                let raw_nr = |idx: usize| matches!(arg_reprs.get(idx), Some(lin_ir::repr::Repr::Packed(lin_ir::repr::Layout::NullableRecord { .. })));
                // A RAW nullable record pointer (`R | Null`) is a union TYPE but not a boxed TaggedVal.
                let v_boxed = self.box_arg_for_transfer(v, &v_ty, raw_nr(0));
                let f = self.get_or_declare_fn("lin_shared_new", ptr_ty.fn_type(&[ptr_ty.into()], false));
                let r = self.builder.call(f, &[v_boxed.into()], "ir_shared_new").try_as_basic_value().unwrap_basic();
                self.release_materialised_sum_box(v, v_boxed, &v_ty, raw_nr(0), arg_reprs.get(0));
                r
            }
            // get(s) → lin_shared_get(s) → boxed snapshot (unboxed to the concrete result type).
            Intrinsic::SharedGet => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let f = self.get_or_declare_fn("lin_shared_get", ptr_ty.fn_type(&[ptr_ty.into()], false));
                let tagged = self.builder.call(f, &[s.into()], "ir_shared_get").try_as_basic_value().unwrap_basic();
                self.finish_copied_box(tagged, ret_ty)
            }
            // set(s, v) → lin_shared_set(s, boxed v) → Null.
            Intrinsic::SharedSet => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let v = args.get(1).copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let v_ty = arg_tys.get(1).cloned().unwrap_or(Type::Null);
                // Box on the static type, not `is_pointer_value()` (see the `Intrinsic::Message` note): a
                // raw heap pointer (`LinObject*`/`LinArray*`/`LinString*`) is not a boxed TaggedVal, and
                // `lin_shared_*` deep-copies a boxed value across the thread boundary. Only an already-boxed
                // (`is_union_type`) value passes through unboxed.
                let raw_nr = matches!(arg_reprs.get(1), Some(lin_ir::repr::Repr::Packed(lin_ir::repr::Layout::NullableRecord { .. })));
                let v_boxed = self.box_arg_for_transfer(v, &v_ty, raw_nr);
                let f = self.get_or_declare_fn("lin_shared_set", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                let r = self.builder.call(f, &[s.into(), v_boxed.into()], "ir_shared_set").try_as_basic_value().unwrap_basic();
                self.release_materialised_sum_box(v, v_boxed, &v_ty, raw_nr, arg_reprs.get(1));
                r
            }
            // withLock(s, f) → lin_shared_with_lock(s, fclosure) → boxed result (unboxed to ret).
            Intrinsic::SharedWithLock => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let func = args.get(1).copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let func_ty = arg_tys.get(1).cloned().unwrap_or(Type::Null);
                let func = if Self::is_union_type(&func_ty) && func.is_pointer_value() {
                    self.builder.call(self.rt.unbox_ptr, &[func.into()], "ir_wl_cls").try_as_basic_value().unwrap_basic()
                } else { func };
                let f = self.get_or_declare_fn("lin_shared_with_lock", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                let tagged = self.builder.call(f, &[s.into(), func.into()], "ir_shared_wl").try_as_basic_value().unwrap_basic();
                if Self::raw_union_repr_result(ret_ty) {
                    self.finish_owned_union_box(tagged, ret_ty)
                } else if !Self::is_union_type(ret_ty) && *ret_ty != Type::Null {
                    // The runtime returned a fresh owned box. The unboxed value carries its own +1
                    // (a sealed record is a fresh projection, an unsealed object a retained map), so
                    // reclaim the box: just the 16-byte shell for a plain payload-unwrap, the whole
                    // box for any object result.
                    let v = self.unbox_tagged_val_to_type(tagged, ret_ty);
                    if matches!(ret_ty, Type::Object { .. }) {
                        self.builder.call(self.rt.tagged_release, &[tagged.into()], "");
                    } else {
                        self.free_indirect_ret_shell(tagged, ret_ty);
                    }
                    v
                } else { tagged }
            }
            // frozen(v) → deep immortal seal of v's graph; returns v with its ORIGINAL type
            // (readers use the plain type transparently). For a concrete heap value (raw
            // LinArray*/LinObject*/LinString*) we box it just to hand a TaggedVal* to lin_freeze,
            // which seals the graph in place; we then return the ORIGINAL value `v` unchanged.
            // For a boxed/union value we freeze it in place and return a CLONE of the box (a box is
            // not refcounted, so returning the same one would give two owners of one shell; #281).
            Intrinsic::ReturnRecord => {
                let ptr_ty = self.context.ptr_type(AddressSpace::default());
                let f = self.get_or_declare_fn("lin_sealed_return", ptr_ty.fn_type(&[ptr_ty.into()], false));
                self.builder.call(f, &[args[0].into()], "ret_record").try_as_basic_value().unwrap_basic()
            }
            Intrinsic::Freeze => {
                let v = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let v_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                let freeze_fn = self.get_or_declare_fn("lin_freeze", ptr_ty.fn_type(&[ptr_ty.into()], false));
                if (Self::is_sum_type(&v_ty) || Self::nullable_sum_type(&v_ty).is_some()) && v.is_pointer_value() {
                    // #224: a RAW `*SumNode` (or nullable one) is a union TYPE but not a boxed TaggedVal.
                    // Treating it as one passed the node to `lin_freeze` as a box and returned it as a
                    // second owner, so the node was released twice. Seal the node graph in place
                    // (null-safe, idempotent) and return the original pointer.
                    let sf = self.get_or_declare_fn("lin_freeze_sumnode_root", self.context.void_type().fn_type(&[ptr_ty.into()], false));
                    self.builder.call(sf, &[v.into()], "");
                    v
                } else if v.is_pointer_value()
                    && matches!(arg_reprs.first(), Some(lin_ir::repr::Repr::Packed(lin_ir::repr::Layout::NullableRecord { .. })))
                {
                    // A RAW nullable sealed-record pointer (`N | Null`: null or a packed struct) is
                    // a union TYPE but not a boxed TaggedVal. Box it null-safely (null -> TAG_NULL,
                    // else an O(1) TAG_RECORD over the retained struct), seal the ORIGINAL graph via
                    // that box, release the transient box and return the original pointer.
                    let boxed = self.box_value_repr(v, &v_ty, true);
                    self.builder.call(freeze_fn, &[boxed.into()], "ir_freeze");
                    self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
                    v
                } else if Self::is_union_type(&v_ty) {
                    // Already a boxed TaggedVal* — freeze it in place, then return an INDEPENDENT box over
                    // the (now immortal) payload. A box is not refcounted (`lin_tagged_release` frees the
                    // shell), so handing back the SAME box made the caller's binding and the result
                    // two owners of one shell: both were released at exit — a use-after-free / hang (#281).
                    self.builder.call(freeze_fn, &[v.into()], "ir_freeze");
                    let clone_fn = self.get_or_declare_fn("lin_tagged_clone", ptr_ty.fn_type(&[ptr_ty.into()], false));
                    self.builder.call(clone_fn, &[v.into()], "ir_freeze_box").try_as_basic_value().unwrap_basic()
                } else if v.is_pointer_value()
                    && matches!(v_ty, Type::Object { .. })
                    && Self::sealed_scalar_fields(&v_ty).is_some()
                {
                    // #253: a PACKED sealed record. `box_value` would MATERIALIZE a LinMap copy and
                    // freeze that copy, leaving the original graph unfrozen — so the caller's later
                    // retain/release bookkeeping (frozen assumes immortality) freed it twice.
                    // `lin_box_record` wraps the struct pointer O(1) (TAG_RECORD, +1 retain) so
                    // `lin_freeze` seals the ORIGINAL graph in place; the transient box is then
                    // released (a no-op on the now-immortal struct, shell freed).
                    let boxed = self.builder.call(self.rt.box_record, &[v.into()], "ir_freeze_rec")
                        .try_as_basic_value().unwrap_basic();
                    self.builder.call(freeze_fn, &[boxed.into()], "ir_freeze");
                    self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
                    v
                } else if v.is_pointer_value() {
                    // Concrete heap value: box transiently to seal the graph, free the transient
                    // box shell, return the original concrete pointer (its graph is now frozen).
                    let boxed = self.box_value(v, &v_ty);
                    self.builder.call(freeze_fn, &[boxed.into()], "ir_freeze");
                    if boxed.is_pointer_value() {
                        if Self::box_value_yields_fresh_owned(&v_ty) {
                            self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
                        } else {
                            // The box only borrows `v`'s payload (`lin_box_function` / `box_str` / ... take
                            // no reference), so free the shell alone: a full release would drop a
                            // reference the box never owned (a closure's refcount underflows, #422).
                            let free_shell = self.get_or_declare_fn("lin_tagged_free_box", self.context.void_type().fn_type(&[ptr_ty.into()], false));
                            self.builder.call(free_shell, &[boxed.into()], "");
                        }
                    }
                    // The result is an independent owner of the same value. Freezing seals the graph,
                    // a closure included, IMMORTAL, so the retain below and every later release of
                    // the caller's binding or the result are no-ops.
                    if matches!(v_ty, Type::Function { .. }) {
                        self.emit_rc_retain_inline(v.into_pointer_value());
                    }
                    v
                } else {
                    // Scalar: nothing to freeze; return as-is.
                    v
                }
            }
            // w.request(msg) → lin_worker_request(w, boxed msg) → result (unboxed if concrete).
            Intrinsic::Request | Intrinsic::RequestLast => {
                let worker_boxed = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let worker = self.unbox_handle(worker_boxed);
                let msg = args.get(1).copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let msg_ty = arg_tys.get(1).cloned().unwrap_or(Type::Null);
                // Box on the static type, not `is_pointer_value()` — see the note on `Intrinsic::Message`:
                // a raw `LinObject*`/`LinArray*`/`LinString*` message is a pointer but not a boxed
                // TaggedVal, and `lin_worker_request` requires a boxed value to deep-copy for transfer.
                let msg_nr = Self::arg_is_raw_nullable_record(arg_reprs, 1);
                let msg_ptr = self.box_arg_for_transfer(msg, &msg_ty, msg_nr);
                let req_fn = self.get_or_declare_fn(
                    if *intrinsic == Intrinsic::RequestLast { "lin_worker_request_last" } else { "lin_worker_request" },
                    ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                let tagged = self.builder.call(req_fn, &[worker.into(), msg_ptr.into()], "ir_w_reply").try_as_basic_value().unwrap_basic();
                self.release_materialised_sum_box(msg, msg_ptr, &msg_ty, msg_nr, arg_reprs.get(1));
                if Self::raw_union_repr_result(ret_ty) {
                    self.finish_owned_union_box(tagged, ret_ty)
                } else if !Self::is_union_type(ret_ty) && *ret_ty != Type::Null {
                    self.unbox_tagged_val_to_type(tagged, ret_ty)
                } else { tagged }
            }
            // w.message(msg) → lin_worker_message(w, boxed msg) (void).
            Intrinsic::Message | Intrinsic::MessageLast => {
                let worker_boxed = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let worker = self.unbox_handle(worker_boxed);
                let msg = args.get(1).copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let msg_ty = arg_tys.get(1).cloned().unwrap_or(Type::Null);
                // `lin_worker_message` transfers the message across the thread boundary by
                // deep-copying it as a boxed `TaggedVal*` (`lin_transfer_clone` reads its tag), so
                // the argument MUST be a boxed TaggedVal. Box on the static type, NOT on
                // `is_pointer_value()`: a concrete heap value (a `LinObject*`/`LinArray*`/`LinString*`
                // — which a monomorphic `send<T>` produces when `T`/the message is an object) is a
                // pointer but is NOT a boxed TaggedVal. The old `|| msg.is_pointer_value()` short-
                // circuit passed such a raw object straight through, and the worker thread then read
                // its first bytes as a TaggedVal tag → misaligned-pointer deref (the cross-module
                // generic-emitter crash). Only an already-boxed value (`is_union_type`: AnyVal / union /
                // TypeVar / Named / Shared / Stream) is passed through unboxed.
                let msg_nr = Self::arg_is_raw_nullable_record(arg_reprs, 1);
                let msg_ptr = self.box_arg_for_transfer(msg, &msg_ty, msg_nr);
                let msg_fn = self.get_or_declare_fn(
                    if *intrinsic == Intrinsic::MessageLast { "lin_worker_message_last" } else { "lin_worker_message" },
                    self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                self.builder.call(msg_fn, &[worker.into(), msg_ptr.into()], "");
                self.release_materialised_sum_box(msg, msg_ptr, &msg_ty, msg_nr, arg_reprs.get(1));
                ptr_ty.const_null().into()
            }
            // w.close() → lin_worker_close(w) (void).
            Intrinsic::Close => {
                let worker_boxed = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let worker = self.unbox_handle(worker_boxed);
                let close_fn = self.get_or_declare_fn("lin_worker_close",
                    self.context.void_type().fn_type(&[ptr_ty.into()], false));
                self.builder.call(close_fn, &[worker.into()], "");
                ptr_ty.const_null().into()
            }
            // openRead(path) → lin_fs_open(path) → boxed Stream<UInt8[]> (TAG_STREAM) OR a
            // boxed Error object. Both are TaggedVal*, so the union result needs no unboxing.
            // The path arg is a String (raw LinString* or boxed Str); pass it through — the
            // runtime's resolve_lin_str tolerates both shapes (mirrors the lin_fs_* family).
            Intrinsic::StreamOpen => {
                let path = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let f = self.get_or_declare_fn("lin_fs_open", ptr_ty.fn_type(&[ptr_ty.into()], false));
                self.builder.call(f, &[path.into()], "ir_stream_open").try_as_basic_value().unwrap_basic()
            }
            // read(stream) → lin_stream_read(stream) → boxed `T | Null | Error` (chunk = flat
            // UInt8[] array box, EOF = null, error = Error object). Always a TaggedVal*; the
            // result type is a union, so leave it boxed for the caller to inspect.
            Intrinsic::StreamRead => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let f = self.get_or_declare_fn("lin_stream_read", ptr_ty.fn_type(&[ptr_ty.into()], false));
                self.builder.call(f, &[s.into()], "ir_stream_read").try_as_basic_value().unwrap_basic()
            }
            // close(stream) → lin_stream_close(stream) → Null (idempotent).
            Intrinsic::StreamClose => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let f = self.get_or_declare_fn("lin_stream_close", ptr_ty.fn_type(&[ptr_ty.into()], false));
                self.builder.call(f, &[s.into()], "ir_stream_close").try_as_basic_value().unwrap_basic()
            }
            // Lazy adapters returning a new Stream (TaggedVal*(TAG_STREAM)). map/filter pass a
            // transform closure (unboxed to a raw closure ptr if it arrived boxed); take/chunks an
            // Int64 count; lines no extra arg; write a String path. All return a boxed Stream.
            Intrinsic::StreamMap | Intrinsic::StreamFilter => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let func = args.get(1).copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let func_ty = arg_tys.get(1).cloned().unwrap_or(Type::Null);
                // The runtime tolerates either a boxed Function or a raw closure ptr; pass through.
                let func = if Self::is_union_type(&func_ty) && func.is_pointer_value() {
                    self.builder.call(self.rt.unbox_ptr, &[func.into()], "ir_stream_cls").try_as_basic_value().unwrap_basic()
                } else { func };
                let name = if matches!(intrinsic, Intrinsic::StreamMap) { "lin_stream_map" } else { "lin_stream_filter" };
                let fnv = self.get_or_declare_fn(name, ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                self.builder.call(fnv, &[s.into(), func.into()], "ir_stream_adapt").try_as_basic_value().unwrap_basic()
            }
            Intrinsic::StreamTake | Intrinsic::StreamChunks | Intrinsic::StreamLines => {
                // All three take (stream, i64): take→count, chunks→size, lines→max line bytes
                // (≤0 selects the default cap). A one-arg `lines(s)` call lowers `n` to 0 here.
                let i64_ty = self.context.i64_type();
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let n = args.get(1).copied().unwrap_or_else(|| i64_ty.const_zero().into());
                let n_i64 = if n.is_int_value() {
                    self.builder.int_s_extend_or_bit_cast(n.into_int_value(), i64_ty, "ir_stream_n")
                } else { i64_ty.const_zero() };
                let name = match intrinsic {
                    Intrinsic::StreamTake => "lin_stream_take",
                    Intrinsic::StreamChunks => "lin_stream_chunks",
                    _ => "lin_stream_lines",
                };
                let fnv = self.get_or_declare_fn(name, ptr_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
                self.builder.call(fnv, &[s.into(), n_i64.into()], "ir_stream_take_chunks_lines").try_as_basic_value().unwrap_basic()
            }
            // drop(stream, n): (stream, i64) → Stream. Mirrors take's int-count handling.
            Intrinsic::StreamDrop => {
                let i64_ty = self.context.i64_type();
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let n = args.get(1).copied().unwrap_or_else(|| i64_ty.const_zero().into());
                let n_i64 = if n.is_int_value() {
                    self.builder.int_s_extend_or_bit_cast(n.into_int_value(), i64_ty, "ir_stream_drop_n")
                } else { i64_ty.const_zero() };
                let fnv = self.get_or_declare_fn("lin_stream_drop", ptr_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
                self.builder.call(fnv, &[s.into(), n_i64.into()], "ir_stream_drop").try_as_basic_value().unwrap_basic()
            }
            // Closure-bearing lazy adapters: (stream, closure) → Stream. Unbox a boxed Function
            // arg to a raw closure ptr exactly like map/filter.
            Intrinsic::StreamTakeWhile | Intrinsic::StreamDropWhile | Intrinsic::StreamFlatMap => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let func = args.get(1).copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let func_ty = arg_tys.get(1).cloned().unwrap_or(Type::Null);
                let func = if Self::is_union_type(&func_ty) && func.is_pointer_value() {
                    self.builder.call(self.rt.unbox_ptr, &[func.into()], "ir_stream_cls").try_as_basic_value().unwrap_basic()
                } else { func };
                let name = match intrinsic {
                    Intrinsic::StreamTakeWhile => "lin_stream_take_while",
                    Intrinsic::StreamDropWhile => "lin_stream_drop_while",
                    _ => "lin_stream_flat_map",
                };
                let fnv = self.get_or_declare_fn(name, ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                self.builder.call(fnv, &[s.into(), func.into()], "ir_stream_adapt2").try_as_basic_value().unwrap_basic()
            }
            // flatten(stream): (stream) → Stream.
            Intrinsic::StreamFlatten => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let fnv = self.get_or_declare_fn("lin_stream_flatten", ptr_ty.fn_type(&[ptr_ty.into()], false));
                self.builder.call(fnv, &[s.into()], "ir_stream_flatten").try_as_basic_value().unwrap_basic()
            }
            // manifest(stream)/files(stream): (stream) → Stream<Object>. Single-stream-arg adapters
            // (the parent is moved in), modelled on flatten.
            Intrinsic::StreamManifest | Intrinsic::StreamFiles => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let name = match intrinsic {
                    Intrinsic::StreamManifest => "lin_stream_manifest",
                    _ => "lin_stream_files",
                };
                let fnv = self.get_or_declare_fn(name, ptr_ty.fn_type(&[ptr_ty.into()], false));
                self.builder.call(fnv, &[s.into()], "ir_stream_archive_adapt").try_as_basic_value().unwrap_basic()
            }
            // Streaming compression byte-adapters (std/compress): (stream) → Stream. Each wraps an
            // upstream Stream<UInt8[]> in a (de)compressing adapter. Single-stream-arg shape,
            // modelled on flatten.
            Intrinsic::StreamGunzip
            | Intrinsic::StreamGzip
            | Intrinsic::StreamInflate
            | Intrinsic::StreamDeflate => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let name = match intrinsic {
                    Intrinsic::StreamGunzip => "lin_stream_gunzip",
                    Intrinsic::StreamGzip => "lin_stream_gzip",
                    Intrinsic::StreamInflate => "lin_stream_inflate",
                    _ => "lin_stream_deflate",
                };
                let fnv = self.get_or_declare_fn(name, ptr_ty.fn_type(&[ptr_ty.into()], false));
                self.builder.call(fnv, &[s.into()], "ir_stream_compress").try_as_basic_value().unwrap_basic()
            }
            // concat(a, b) → Stream. Either side may be a list, which the runtime takes as a box.
            Intrinsic::StreamConcat => {
                let mut sides = Vec::new();
                for i in 0..2 {
                    let orig = args.get(i).copied().unwrap_or_else(|| ptr_ty.const_null().into());
                    let ty = arg_tys.get(i).cloned().unwrap_or(Type::Null);
                    let raw_nr = Self::arg_is_raw_nullable_record(arg_reprs, i);
                    let side = if matches!(ty, Type::Stream(_)) { orig } else { self.box_arg_for_runtime(orig, &ty, raw_nr) };
                    sides.push((orig, side, ty, raw_nr));
                }
                let fnv = self.get_or_declare_fn("lin_stream_concat", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                let r = self.builder.call(fnv, &[sides[0].1.into(), sides[1].1.into()], "ir_stream_concat").try_as_basic_value().unwrap_basic();
                for (i, (orig, side, ty, raw_nr)) in sides.into_iter().enumerate() {
                    self.release_materialised_sum_box(orig, side, &ty, raw_nr, arg_reprs.get(i));
                }
                r
            }
            Intrinsic::StreamWrite | Intrinsic::StreamWriteLines => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let path = args.get(1).copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let name = match intrinsic {
                    Intrinsic::StreamWriteLines => "lin_stream_write_lines",
                    _ => "lin_stream_write",
                };
                let fnv = self.get_or_declare_fn(name, ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                self.builder.call(fnv, &[s.into(), path.into()], "ir_stream_write").try_as_basic_value().unwrap_basic()
            }
            // Terminal drivers (sync, calling thread). Each returns a boxed union value
            // (Null|Error / UInt8[]|Error / String|Error) — leave it boxed.
            Intrinsic::StreamDrain | Intrinsic::StreamCollect | Intrinsic::StreamReadText => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let name = match intrinsic {
                    Intrinsic::StreamDrain => "lin_stream_drain",
                    Intrinsic::StreamCollect => "lin_stream_collect",
                    _ => "lin_stream_read_text",
                };
                let fnv = self.get_or_declare_fn(name, ptr_ty.fn_type(&[ptr_ty.into()], false));
                self.builder.call(fnv, &[s.into()], "ir_stream_term").try_as_basic_value().unwrap_basic()
            }
            // Unified OS sources → boxed Stream<UInt8[]>. tcp takes an i32 fd; stdout an i64
            // handle; stdin takes no args.
            Intrinsic::StreamTcp => {
                let i32_ty = self.context.i32_type();
                let fd = args.first().copied().unwrap_or_else(|| i32_ty.const_zero().into());
                let fd_i32 = if fd.is_int_value() {
                    self.builder.int_s_extend_or_bit_cast(fd.into_int_value(), i32_ty, "ir_tcp_fd")
                } else { i32_ty.const_zero() };
                let fnv = self.get_or_declare_fn("lin_net_tcp_stream", ptr_ty.fn_type(&[i32_ty.into()], false));
                self.builder.call(fnv, &[fd_i32.into()], "ir_stream_tcp").try_as_basic_value().unwrap_basic()
            }
            Intrinsic::StreamStdout => {
                let i64_ty = self.context.i64_type();
                let h = args.first().copied().unwrap_or_else(|| i64_ty.const_zero().into());
                let h_i64 = if h.is_int_value() {
                    self.builder.int_s_extend_or_bit_cast(h.into_int_value(), i64_ty, "ir_proc_h")
                } else { i64_ty.const_zero() };
                let fnv = self.get_or_declare_fn("lin_process_stdout_stream", ptr_ty.fn_type(&[i64_ty.into()], false));
                self.builder.call(fnv, &[h_i64.into()], "ir_stream_stdout").try_as_basic_value().unwrap_basic()
            }
            Intrinsic::StreamStdin => {
                let fnv = self.get_or_declare_fn("lin_io_stdin_stream", ptr_ty.fn_type(&[], false));
                self.builder.call(fnv, &[], "ir_stream_stdin").try_as_basic_value().unwrap_basic()
            }
            // .promise() → lin_stream_promise(s) → *LinPromise, boxed as TAG_PROMISE so it
            // round-trips through await/parallel like any other promise. The runtime BORROWS the
            // stream (the worker clones its own box; the caller releases its reference as usual).
            Intrinsic::StreamPromise => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let fnv = self.get_or_declare_fn("lin_stream_promise", ptr_ty.fn_type(&[ptr_ty.into()], false));
                let raw = self.builder.call(fnv, &[s.into()], "ir_stream_promise").try_as_basic_value().unwrap_basic();
                self.box_promise(raw)
            }
            // .for(fn) over a Stream → lin_stream_for(stream, closure) → boxed Null | Error. The
            // body closure may arrive boxed; unbox to the raw closure ptr like map/filter.
            Intrinsic::StreamFor => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let func = args.get(1).copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let func_ty = arg_tys.get(1).cloned().unwrap_or(Type::Null);
                let func = if Self::is_union_type(&func_ty) && func.is_pointer_value() {
                    self.builder.call(self.rt.unbox_ptr, &[func.into()], "ir_streamfor_cls").try_as_basic_value().unwrap_basic()
                } else { func };
                let fnv = self.get_or_declare_fn("lin_stream_for", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                self.builder.call(fnv, &[s.into(), func.into()], "ir_stream_for").try_as_basic_value().unwrap_basic()
            }
            // untar(stream, body) → lin_stream_untar(stream, closure) → boxed Null | Error. A TERMINAL
            // driver taking a 2-arg body (meta, data); the closure may arrive boxed, unbox it like for.
            Intrinsic::StreamUntar => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let func = args.get(1).copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let func_ty = arg_tys.get(1).cloned().unwrap_or(Type::Null);
                let func = if Self::is_union_type(&func_ty) && func.is_pointer_value() {
                    self.builder.call(self.rt.unbox_ptr, &[func.into()], "ir_untar_cls").try_as_basic_value().unwrap_basic()
                } else { func };
                let fnv = self.get_or_declare_fn("lin_stream_untar", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                self.builder.call(fnv, &[s.into(), func.into()], "ir_stream_untar").try_as_basic_value().unwrap_basic()
            }
            // entries(stream) → lin_stream_tar_entries(stream) → boxed Stream<TarEntry>. Single
            // stream-arg adapter (moves the parent in).
            Intrinsic::StreamTarEntries => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let fnv = self.get_or_declare_fn("lin_stream_tar_entries", ptr_ty.fn_type(&[ptr_ty.into()], false));
                self.builder.call(fnv, &[s.into()], "ir_tar_entries").try_as_basic_value().unwrap_basic()
            }
            // header(entry) → lin_tar_header(entry) → raw LinMap* (TarHeader, Phase 2 flip). TarEntry
            // (Opaque) may arrive boxed (is_union_type returns true for Opaque); unbox to the raw *TarEntryBox.
            Intrinsic::TarHeader => {
                let e = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let fnv = self.get_or_declare_fn("lin_tar_header", ptr_ty.fn_type(&[ptr_ty.into()], false));
                self.builder.call(fnv, &[e.into()], "ir_tar_header").try_as_basic_value().unwrap_basic()
            }
            // body(entry) → lin_tar_body(entry) → boxed Stream<UInt8[]>. Same calling convention.
            Intrinsic::TarBody => {
                let e = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let fnv = self.get_or_declare_fn("lin_tar_body", ptr_ty.fn_type(&[ptr_ty.into()], false));
                self.builder.call(fnv, &[e.into()], "ir_tar_body").try_as_basic_value().unwrap_basic()
            }
            // Stream terminals taking a single predicate/body closure: find/some/every/while →
            // (stream, closure) → boxed (X | Error). The closure may arrive boxed; unbox it.
            Intrinsic::StreamFind | Intrinsic::StreamSome | Intrinsic::StreamEvery | Intrinsic::StreamWhile => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let func = args.get(1).copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let func_ty = arg_tys.get(1).cloned().unwrap_or(Type::Null);
                let func = if Self::is_union_type(&func_ty) && func.is_pointer_value() {
                    self.builder.call(self.rt.unbox_ptr, &[func.into()], "ir_streamterm_cls").try_as_basic_value().unwrap_basic()
                } else { func };
                let name = match intrinsic {
                    Intrinsic::StreamFind => "lin_stream_find",
                    Intrinsic::StreamSome => "lin_stream_some",
                    Intrinsic::StreamEvery => "lin_stream_every",
                    _ => "lin_stream_while",
                };
                let fnv = self.get_or_declare_fn(name, ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                self.builder.call(fnv, &[s.into(), func.into()], "ir_stream_term1").try_as_basic_value().unwrap_basic()
            }
            // reduce(stream, init, f) → (stream, boxed init, closure) → boxed (U | Error). The init
            // accumulator is passed boxed (TaggedVal*); the closure may arrive boxed (unbox it).
            Intrinsic::StreamReduce => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let init = args.get(1).copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let init_ty = arg_tys.get(1).cloned().unwrap_or(Type::Null);
                // The runtime takes the accumulator as a boxed TaggedVal*; box a concrete/scalar
                // init. An already-boxed union/AnyVal init is passed through (no double-box).
                let init = if Self::is_union_type(&init_ty) {
                    init
                } else {
                    self.box_value(init, &init_ty)
                };
                let func = args.get(2).copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let func_ty = arg_tys.get(2).cloned().unwrap_or(Type::Null);
                let func = if Self::is_union_type(&func_ty) && func.is_pointer_value() {
                    self.builder.call(self.rt.unbox_ptr, &[func.into()], "ir_streamreduce_cls").try_as_basic_value().unwrap_basic()
                } else { func };
                let fnv = self.get_or_declare_fn("lin_stream_reduce", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), ptr_ty.into()], false));
                self.builder.call(fnv, &[s.into(), init.into(), func.into()], "ir_stream_reduce").try_as_basic_value().unwrap_basic()
            }
            // sliding(stream, size): (stream, i64) → Stream<T[]>. Mirrors drop/take's int handling.
            Intrinsic::StreamSliding => {
                let i64_ty = self.context.i64_type();
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let n = args.get(1).copied().unwrap_or_else(|| i64_ty.const_zero().into());
                let n_i64 = if n.is_int_value() {
                    self.builder.int_s_extend_or_bit_cast(n.into_int_value(), i64_ty, "ir_stream_sliding_n")
                } else { i64_ty.const_zero() };
                let fnv = self.get_or_declare_fn("lin_stream_sliding", ptr_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
                self.builder.call(fnv, &[s.into(), n_i64.into()], "ir_stream_sliding").try_as_basic_value().unwrap_basic()
            }
            // pairwise(stream)/dedup(stream): (stream) → Stream. Single-stream-arg, modelled on flatten.
            Intrinsic::StreamPairwise | Intrinsic::StreamDedup => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let name = match intrinsic {
                    Intrinsic::StreamPairwise => "lin_stream_pairwise",
                    _ => "lin_stream_dedup",
                };
                let fnv = self.get_or_declare_fn(name, ptr_ty.fn_type(&[ptr_ty.into()], false));
                self.builder.call(fnv, &[s.into()], "ir_stream_pairwise_dedup").try_as_basic_value().unwrap_basic()
            }
            // intersperse(stream, sep): (stream, boxed value) → Stream. The separator is a VALUE
            // (not a closure): box a concrete/scalar `sep`; pass an already-boxed union/AnyVal through.
            Intrinsic::StreamIntersperse => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let sep = args.get(1).copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let sep_ty = arg_tys.get(1).cloned().unwrap_or(Type::Null);
                let sep_orig = sep;
                let sep_nr = Self::arg_is_raw_nullable_record(arg_reprs, 1);
                let sep = self.box_arg_for_runtime(sep, &sep_ty, sep_nr);
                let fnv = self.get_or_declare_fn("lin_stream_intersperse", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                let r = self.builder.call(fnv, &[s.into(), sep.into()], "ir_stream_intersperse").try_as_basic_value().unwrap_basic();
                // The runtime clones its own reference to the separator: reclaim the box made here.
                self.release_materialised_sum_box(sep_orig, sep, &sep_ty, sep_nr, arg_reprs.get(1));
                r
            }
            // zipWith(stream, b, f): (stream, boxed b array, closure) → Stream. `b` is a value (box a
            // concrete array; pass a boxed AnyVal through); the closure may arrive boxed — unbox it.
            Intrinsic::StreamZipWith => {
                let s = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let b = args.get(1).copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let b_ty = arg_tys.get(1).cloned().unwrap_or(Type::Null);
                let b_orig = b;
                let b_nr = Self::arg_is_raw_nullable_record(arg_reprs, 1);
                let b = self.box_arg_for_runtime(b, &b_ty, b_nr);
                let func = args.get(2).copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let func_ty = arg_tys.get(2).cloned().unwrap_or(Type::Null);
                let func = if Self::is_union_type(&func_ty) && func.is_pointer_value() {
                    self.builder.call(self.rt.unbox_ptr, &[func.into()], "ir_zipwith_cls").try_as_basic_value().unwrap_basic()
                } else { func };
                let fnv = self.get_or_declare_fn("lin_stream_zip_with", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), ptr_ty.into()], false));
                let r = self.builder.call(fnv, &[s.into(), b.into(), func.into()], "ir_stream_zip_with").try_as_basic_value().unwrap_basic();
                self.release_materialised_sum_box(b_orig, b, &b_ty, b_nr, arg_reprs.get(1));
                r
            }
            // count(start, step): (i64, i64) → infinite Stream<Int32>. No upstream, no value boxing.
            Intrinsic::StreamCount => {
                let i64_ty = self.context.i64_type();
                let start = args.first().copied().unwrap_or_else(|| i64_ty.const_zero().into());
                let step = args.get(1).copied().unwrap_or_else(|| i64_ty.const_int(1, false).into());
                let start_i64 = if start.is_int_value() {
                    self.builder.int_s_extend_or_bit_cast(start.into_int_value(), i64_ty, "ir_count_start")
                } else { i64_ty.const_zero() };
                let step_i64 = if step.is_int_value() {
                    self.builder.int_s_extend_or_bit_cast(step.into_int_value(), i64_ty, "ir_count_step")
                } else { i64_ty.const_int(1, false) };
                let fnv = self.get_or_declare_fn("lin_stream_count", ptr_ty.fn_type(&[i64_ty.into(), i64_ty.into()], false));
                self.builder.call(fnv, &[start_i64.into(), step_i64.into()], "ir_stream_count").try_as_basic_value().unwrap_basic()
            }
            // repeat(value, n): (boxed value, i64) → Stream<T>. Box a concrete/scalar `value`.
            Intrinsic::StreamRepeat => {
                let i64_ty = self.context.i64_type();
                let value = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let value_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                let value_orig = value;
                let value_nr = Self::arg_is_raw_nullable_record(arg_reprs, 0);
                let value = self.box_arg_for_runtime(value, &value_ty, value_nr);
                let n = args.get(1).copied().unwrap_or_else(|| i64_ty.const_int((-1i64) as u64, true).into());
                let n_i64 = if n.is_int_value() {
                    self.builder.int_s_extend_or_bit_cast(n.into_int_value(), i64_ty, "ir_repeat_n")
                } else { i64_ty.const_int((-1i64) as u64, true) };
                let fnv = self.get_or_declare_fn("lin_stream_repeat", ptr_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
                let r = self.builder.call(fnv, &[value.into(), n_i64.into()], "ir_stream_repeat").try_as_basic_value().unwrap_basic();
                self.release_materialised_sum_box(value_orig, value, &value_ty, value_nr, arg_reprs.get(0));
                r
            }
            // cycle(arr): (boxed array) → Stream<T>. Box a concrete array; pass a boxed AnyVal through.
            Intrinsic::StreamCycle => {
                let arr = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let arr_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                let arr_orig = arr;
                let arr_nr = Self::arg_is_raw_nullable_record(arg_reprs, 0);
                let arr = self.box_arg_for_runtime(arr, &arr_ty, arr_nr);
                let fnv = self.get_or_declare_fn("lin_stream_cycle", ptr_ty.fn_type(&[ptr_ty.into()], false));
                let r = self.builder.call(fnv, &[arr.into()], "ir_stream_cycle").try_as_basic_value().unwrap_basic();
                self.release_materialised_sum_box(arr_orig, arr, &arr_ty, arr_nr, arg_reprs.get(0));
                r
            }
            // object_set_dyn(obj, key, val) => Null. Phase 2: open objects are LinMap*.
            // Unbox obj→LinMap*, key→LinString*, box val→TaggedVal*, then call lin_map_set.
            Intrinsic::ObjectSetDyn => {
                if args.len() >= 3 {
                    let obj_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                    let key_ty = arg_tys.get(1).cloned().unwrap_or(Type::Null);
                    let val_ty = arg_tys.get(2).cloned().unwrap_or(Type::Null);
                    let obj_ptr = self.ir_as_raw_ptr(args[0], &obj_ty);
                    let key_ptr = self.ir_as_raw_ptr(args[1], &key_ty);
                    let val_is_fresh_box = !Self::is_union_type(&val_ty);
                    let val_tagged = if val_is_fresh_box {
                        self.box_value(args[2], &val_ty)
                    } else { args[2] };
                    self.builder.call(self.rt.map_set, &[obj_ptr.into(), key_ptr.into(), val_tagged.into()], "");
                    if val_is_fresh_box && val_tagged.is_pointer_value() {
                        self.builder.call(self.rt.tagged_release, &[val_tagged.into()], "");
                    }
                }
                ptr_ty.const_null().into()
            }
            // lin_array_set(arr, idx, val) => Null. Unbox arr→LinArray*, idx→i64, box val.
            Intrinsic::ArraySetDyn => {
                if args.len() >= 3 {
                    let arr_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                    let val_ty = arg_tys.get(2).cloned().unwrap_or(Type::Null);
                    let arr_ptr = if Self::is_union_type(&arr_ty) {
                        self.builder.call(self.rt.unbox_ptr, &[args[0].into()], "set_arr").try_as_basic_value().unwrap_basic()
                    } else { args[0] };
                    let idx_ty = arg_tys.get(1).cloned().unwrap_or(Type::Int32);
                    let idx_i64 = self.array_index_to_i64(args[1], &idx_ty);
                    self.emit_array_set(arr_ptr, idx_i64, args[2], &val_ty);
                }
                ptr_ty.const_null().into()
            }
            Intrinsic::ListRemoveAt | Intrinsic::ListInsertIndex | Intrinsic::ListMoveLast => {
                let list_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                let list = if Self::is_union_type(&list_ty) {
                    self.builder.call(self.rt.unbox_ptr, &[args[0].into()], "list_unbox").try_as_basic_value().unwrap_basic()
                } else {
                    args[0]
                };
                let idx_ty = arg_tys.get(1).cloned().unwrap_or(Type::Int32);
                let idx = self.array_index_to_i64(args[1], &idx_ty);
                let i64_ty = self.context.i64_type();
                let params = [ptr_ty.into(), i64_ty.into()];
                if matches!(intrinsic, Intrinsic::ListInsertIndex) {
                    let f = self.get_or_declare_fn("lin_list_insert_index", i64_ty.fn_type(&params, false));
                    let at = self.builder.call(f, &[list.into(), idx.into()], "insert_at").try_as_basic_value().unwrap_basic();
                    self.builder.int_truncate(at.into_int_value(), self.context.i32_type(), "insert_at32").into()
                } else {
                    let name = if matches!(intrinsic, Intrinsic::ListRemoveAt) { "lin_list_remove_at" } else { "lin_list_move_last" };
                    let f = self.get_or_declare_fn(name, self.context.void_type().fn_type(&params, false));
                    let record = Self::sealed_array_elem(&list_ty).cloned();
                    let tag = match &list_ty {
                        Type::Array(elem) if elem.is_numeric() || matches!(**elem, Type::Bool) => Some(self.flat_elem_tag(elem)),
                        // Pointer-backed: `SEALED_PTR_ARRAY_TAG`.
                        _ => record.as_ref().map(|_| 0xFD),
                    };
                    match tag {
                        Some(tag) if matches!(intrinsic, Intrinsic::ListRemoveAt) && idx.get_sign_extended_constant() == Some(-1) => {
                            self.pop_slot(list, tag, record.as_ref(), f, idx);
                        }
                        _ => {
                            self.builder.call(f, &[list.into(), idx.into()], "");
                        }
                    }
                    ptr_ty.const_null().into()
                }
            }
            // lin_keys(obj) => K[].
            // Dispatch: result `K[]` with a FLAT-SCALAR integer `K` (a non-`String`-keyed map,
            //   e.g. `{ UInt8: V }.keys() : UInt8[]`) → box the map as TAG_MAP and call
            //   `lin_keys_flat(map, elem_tag)`, which builds a FLAT width-K scalar array of the
            //   native integer keys (ADR-026, revised). Codegen knows the static `K`; the runtime
            //   only knows the i64 storage, so the width conversion happens HERE.
            // Otherwise (String-keyed map / record / AnyVal → `String[]`):
            //   union/AnyVal → lin_tagged_keys (handles TAG_MAP, TAG_RECORD, TAG_SUMNODE);
            //   sealed concrete Object → box as TAG_RECORD + lin_tagged_keys (materialized path);
            //   non-sealed concrete Object / Named / Map → lin_map_keys directly on the LinMap*.
            Intrinsic::Keys => {
                if let Some(&obj_v) = args.first() {
                    let arg_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                    // FLAT integer-keyed path: `K[]` where `K` is a flat scalar (only integer key
                    // types ever reach here — Float keys are not valid map keys, and a String-keyed
                    // map / record / AnyVal yields `String[]`, not a flat scalar). The receiver is
                    // therefore always a CONCRETE `{ Int: V }` map: pass the raw `LinMap*` directly
                    // (no `lin_box_map` shell to leak) and let the runtime narrow each i64 key to K.
                    let flat_key_elem = match ret_ty {
                        Type::Array(inner) if Self::is_flat_scalar(inner) => Some((**inner).clone()),
                        _ => None,
                    };
                    if let Some(elem) = flat_key_elem {
                        let map_ptr = self.ir_as_raw_ptr(obj_v, &arg_ty);
                        let elem_tag = self.flat_elem_tag(&elem);
                        let i8_ty = self.context.i8_type();
                        let f = self.get_or_declare_fn(
                            "lin_keys_flat",
                            ptr_ty.fn_type(&[ptr_ty.into(), i8_ty.into()], false),
                        );
                        return self
                            .builder
                            .call(
                                f,
                                &[map_ptr.into(), i8_ty.const_int(elem_tag as u64, false).into()],
                                "ir_keys_flat",
                            )
                            .try_as_basic_value()
                            .unwrap_basic();
                    }
                    if Self::is_union_type(&arg_ty) {
                        // obj_v is already a TaggedVal* (union is always boxed). Pass directly.
                        let tagged_v = if obj_v.is_pointer_value() {
                            obj_v
                        } else {
                            self.box_value(obj_v, &arg_ty)
                        };
                        let f = self.get_or_declare_fn("lin_tagged_keys",
                            ptr_ty.fn_type(&[ptr_ty.into()], false));
                        self.builder.call(f, &[tagged_v.into()], "ir_tagged_keys").try_as_basic_value().unwrap_basic()
                    } else if matches!(&arg_ty, Type::Object { .. }) && Self::sealed_fields(&arg_ty).is_some() {
                        // Sealed concrete record: box as TAG_RECORD, then use lin_tagged_keys
                        // (which materialises it to a LinMap and returns the keys).
                        let boxed = self.box_value(obj_v, &arg_ty);
                        let f = self.get_or_declare_fn("lin_tagged_keys",
                            ptr_ty.fn_type(&[ptr_ty.into()], false));
                        self.builder.call(f, &[boxed.into()], "ir_tagged_keys_s").try_as_basic_value().unwrap_basic()
                    } else {
                        // Non-sealed open object (LinMap*) or Named type — call lin_map_keys.
                        let obj_ptr = self.ir_as_raw_ptr(obj_v, &arg_ty);
                        let f = self.get_or_declare_fn("lin_map_keys",
                            ptr_ty.fn_type(&[ptr_ty.into()], false));
                        self.builder.call(f, &[obj_ptr.into()], "ir_mkeys").try_as_basic_value().unwrap_basic()
                    }
                } else { ptr_ty.const_null().into() }
            }
            // lin_value_key(val) => String. Box val→TaggedVal*, call lin_value_key.
            Intrinsic::ValueKey => {
                if let Some(&v) = args.first() {
                    let arg_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                    let raw_nr = Self::arg_is_raw_nullable_record(arg_reprs, 0);
                    let tagged = self.box_arg_for_runtime(v, &arg_ty, raw_nr);
                    let vk_fn = self.get_or_declare_fn("lin_value_key",
                        ptr_ty.fn_type(&[ptr_ty.into()], false));
                    let r = self.builder.call(vk_fn, &[tagged.into()], "ir_vkey").try_as_basic_value().unwrap_basic();
                    self.release_materialised_sum_box(v, tagged, &arg_ty, raw_nr, arg_reprs.get(0));
                    r
                } else { ptr_ty.const_null().into() }
            }
            // lin_to_json(val) => String. The arg is declared AnyVal, so it may already be a boxed
            // TaggedVal* (union/AnyVal/TypeVar) or a concrete value needing boxing; a raw sum value or
            // nullable record is boxed too. lin_to_json BORROWS its input and returns a fresh owned
            // String, so the box made for the call is released afterwards.
            Intrinsic::ToJson => {
                if let Some(&v) = args.first() {
                    let arg_ty = arg_tys.first().cloned().unwrap_or(Type::Null);
                    let raw_nr = Self::arg_is_raw_nullable_record(arg_reprs, 0);
                    let tagged = if matches!(arg_ty, Type::TypeVar(_)) && v.is_pointer_value() {
                        v
                    } else {
                        self.box_arg_for_runtime(v, &arg_ty, raw_nr)
                    };
                    let tj_fn = self.get_or_declare_fn("lin_to_json",
                        ptr_ty.fn_type(&[ptr_ty.into()], false));
                    let r = self.builder.call(tj_fn, &[tagged.into()], "ir_tojson").try_as_basic_value().unwrap_basic();
                    self.release_materialised_sum_box(v, tagged, &arg_ty, raw_nr, arg_reprs.get(0));
                    r
                } else { ptr_ty.const_null().into() }
            }
            // lin_array_allocate(n) => T[]. When the result element type is a CONCRETE scalar
            // (e.g. a monomorphized `Int32[]`), allocate a FLAT array so the producer's
            // representation matches the concrete-typed reader (which already reads flat via
            // `lin_flat_array_get_<suffix>`). `lin_array_allocate(n)` yields a length-`n` array
            // of default slots, so the flat path uses the filled-with-zero allocator to pre-size
            // to `n` — a subsequent `result[i] = v` index-set then lands in-bounds, exactly like
            // the tagged `alloc_null(n)`. For AnyVal/TypeVar/union or heap (String, …) element
            // types stay TAGGED (existing behaviour). The READ path already dispatches on the
            // static element type; this aligns the WRITE path so a flat-allocated array is only
            // ever flat-written and flat-read (alloc/set/get/length/release all agree).
            Intrinsic::ArrayAllocate => {
                let i64_ty = self.context.i64_type();
                let n_i64 = self.ir_n_to_i64(args.first().copied(), arg_tys.first());
                // Only a uniform `Array(T)` has a single element type. `FixedArray` is a
                // heterogeneous tuple shape (Vec<Type>) and never a flat scalar array.
                let elem_ty = match ret_ty {
                    Type::Array(inner) => Some((**inner).clone()),
                    _ => None,
                };
                if let Some(elem) = elem_ty.filter(Self::is_flat_scalar) {
                    let suffix = Self::flat_suffix(&elem);
                    let fn_name = format!("lin_flat_array_alloc_filled_{}", suffix);
                    let llvm_elem_ty = self.llvm_type(&elem);
                    let zero: BasicValueEnum<'ctx> = if llvm_elem_ty.is_float_type() {
                        llvm_elem_ty.into_float_type().const_zero().into()
                    } else {
                        llvm_elem_ty.into_int_type().const_zero().into()
                    };
                    let alloc_fn = self.get_or_declare_fn(&fn_name,
                        ptr_ty.fn_type(&[i64_ty.into(), llvm_elem_ty.into()], false));
                    let arr = self.builder.call(alloc_fn, &[n_i64.into(), zero.into()], "ir_alloc_flat").try_as_basic_value().unwrap_basic();
                    self.mark_flat_array_alloc_call(arr);
                    return arr;
                }
                // Sealed-record element: allocate a 0xFD pointer-backed array so that
                // subsequent Push and field-read ops see a uniform 0xFD layout.
                // Without this, lin_array_alloc_null produces a 0xFF tagged array, but
                // type_seed(Array(SealedRecord)) = Packed(SealedPtrArray) → the consumer
                // uses 0xFD load logic → garbage-pointer crash on first field read.
                if let Some(fields) = Self::sealed_array_elem(ret_ty).map(|f| f.clone()) {
                    return self.sealed_ptr_array_alloc(n_i64, &fields, "ir_alloc_sarr");
                }
                let alloc_fn = self.get_or_declare_fn("lin_array_alloc_null",
                    ptr_ty.fn_type(&[i64_ty.into()], false));
                self.builder.call(alloc_fn, &[n_i64.into()], "ir_alloc_arr").try_as_basic_value().unwrap_basic()
            }
            // lin_array_allocate_filled(n, val) => T[]. Flat fast path for scalars; otherwise
            // null-allocate then fill each slot with the boxed value.
            Intrinsic::ArrayAllocateFilled => {
                let i64_ty = self.context.i64_type();
                let n_i64 = self.ir_n_to_i64(args.first().copied(), arg_tys.first());
                let fill_ty = arg_tys.get(1).cloned().unwrap_or(Type::Null);
                let fill_val = args.get(1).copied().unwrap_or_else(|| ptr_ty.const_null().into());
                // Sealed element (Stage 1 pointer-backed): the fill value is a struct pointer.
                // Allocate a 0xFD array and push the fill N times (retaining per push). This mirrors
                // the array-literal path for sealed elements (lin_sealed_ptr_array_alloc_d + push).
                // Without this special case, the `else` branch below creates a 0xFF tagged array and
                // stores TAG_RECORD struct-pointer TaggedVals — but later ops (IndexSet, field reads)
                // assume 0xFD repr → wrong element layout → crash at runtime.
                if let Some(fill_fields) = arg_reprs.get(1).and_then(|r| r.packed_struct_fields()).filter(|_| Self::sealed_array_elem(ret_ty).is_some()) {
                    let fill_fields = fill_fields.clone();
                    let arr = self.sealed_ptr_array_alloc(n_i64, &fill_fields, "ir_filsptr");
                    let push_fn = self.get_or_declare_fn(
                        "lin_sealed_ptr_array_push",
                        self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                    let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                    let i_alloc = self.entry_block_alloca(i64_ty, "ir_fis_i");
                    self.builder.store(i_alloc, i64_ty.const_zero());
                    let check = self.context.append_basic_block(llvm_fn, "ir_fis_check");
                    let body = self.context.append_basic_block(llvm_fn, "ir_fis_body");
                    let exit = self.context.append_basic_block(llvm_fn, "ir_fis_exit");
                    self.builder.unconditional_branch(check);
                    self.builder.position_at_end(check);
                    let cur = self.builder.load(i64_ty, i_alloc, "ir_fis_iv").into_int_value();
                    let cond = self.builder.int_compare(inkwell::IntPredicate::SLT, cur, n_i64, "ir_fis_cond");
                    self.builder.conditional_branch(cond, body, exit);
                    self.builder.position_at_end(body);
                    // lin_sealed_ptr_array_push retains the struct pointer (+1). The fill_val is
                    // borrowed by the array; the caller's ref is untouched.
                    self.builder.call(push_fn, &[arr.into(), fill_val.into()], "");
                    let next = self.builder.int_add(cur, i64_ty.const_int(1, false), "ir_fis_n");
                    self.builder.store(i_alloc, next);
                    self.builder.unconditional_branch(check);
                    self.builder.position_at_end(exit);
                    return arr;
                }
                if Self::is_flat_scalar(&fill_ty) || matches!(fill_ty, Type::Bool) && matches!(ret_ty, Type::Array(e) if **e == Type::Bool) {
                    let suffix = Self::flat_suffix(&fill_ty);
                    let fn_name = format!("lin_flat_array_alloc_filled_{}", suffix);
                    // The runtime takes a flag as a byte.
                    let (llvm_elem_ty, fill_val) = if matches!(fill_ty, Type::Bool) {
                        let i8_ty = self.context.i8_type();
                        let byte = self.builder.int_z_extend(fill_val.into_int_value(), i8_ty, "ir_fill_flag");
                        (i8_ty.into(), byte.into())
                    } else {
                        (self.llvm_type(&fill_ty), fill_val)
                    };
                    let alloc_fn = self.get_or_declare_fn(&fn_name,
                        ptr_ty.fn_type(&[i64_ty.into(), llvm_elem_ty.into()], false));
                    let arr = self.builder.call(alloc_fn, &[n_i64.into(), fill_val.into()], "ir_fillflat").try_as_basic_value().unwrap_basic();
                    self.mark_flat_array_alloc_call(arr);
                    arr
                } else {
                    let alloc_fn = self.get_or_declare_fn("lin_array_alloc_null",
                        ptr_ty.fn_type(&[i64_ty.into()], false));
                    let arr = self.builder.call(alloc_fn, &[n_i64.into()], "ir_fillgen").try_as_basic_value().unwrap_basic();
                    // The fill must reach `lin_array_set` as a `TaggedVal*`. When `fill_ty` is a
                    // union/AnyVal type the value arrives ALREADY boxed as a `TaggedVal*` (e.g. the
                    // stdlib wrapper's `fill: AnyVal` param), so pass it through directly —
                    // re-wrapping it via `build_tagged_val_alloca` would build a NULL-tagged box
                    // around the box pointer (every slot would read back as `null`). Only a
                    // concrete unboxed scalar needs a fresh stack `TaggedVal` built around it.
                    //
                    // A PACKED sealed-struct fill whose array is NOT a sealed-record array (e.g.
                    // a self-recursive nullable record `{ v, next: L | Null }`, #236 — its
                    // `L[]` is a boxed array of map elements) must be materialized to a boxed
                    // map once (`box_value`), then retained per slot; the box's own reference is
                    // released after the loop. Storing the raw struct pointer under a TAG_MAP
                    // tag made every element read dereference a struct as a LinMap.
                    // Materialize from the REPR's fields (not the static `fill_ty`, which may be a
                    // `Named`/`TypeVar` that `box_value` would not recognise as a packed struct).
                    let packed_fields = arg_reprs.get(1).and_then(|r| r.packed_struct_fields()).cloned();
                    let raw_nr_fill = Self::arg_is_raw_nullable_record(arg_reprs, 1) && fill_val.is_pointer_value();
                    let boxed_packed_fill = match packed_fields {
                        _ if raw_nr_fill => Some(self.box_value_repr(fill_val, &fill_ty, true).into_pointer_value()),
                        Some(fields) if fill_val.is_pointer_value() => {
                            let obj = self.sealed_materialize_to_map(fill_val, &fields);
                            Some(self.builder.call(self.rt.box_map, &[obj.into()], "ir_fill_boxmap")
                                .try_as_basic_value().unwrap_basic().into_pointer_value())
                        }
                        _ => None,
                    };
                    // A packed sum node fill is a raw `*SumNode`, not a box: wrap it once in a keep-packed
                    // shell (which takes no reference of its own), retain it per slot like any other
                    // boxed fill, and free only the shell afterwards.
                    let sumnode_shell = (arg_reprs.get(1).is_some_and(|r| r.sumnode_sum_ty().is_some()) && fill_val.is_pointer_value())
                        .then(|| self.compile_ir_box_keep_sumnode(fill_val).into_pointer_value());
                    let is_boxed_union = boxed_packed_fill.is_some()
                        || (Self::is_union_type(&fill_ty) && fill_val.is_pointer_value());
                    let tagged = if let Some(b) = boxed_packed_fill.or(sumnode_shell) {
                        b
                    } else if is_boxed_union {
                        fill_val.into_pointer_value()
                    } else {
                        self.build_tagged_val_alloca(&fill_val, &fill_ty)
                    };
                    let fill_fn = self.get_or_declare_fn("lin_array_fill",
                        self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                    self.builder.call(fill_fn, &[arr.into(), tagged.into()], "");
                    if boxed_packed_fill.is_some() {
                        self.builder.call(self.rt.tagged_release, &[tagged.into()], "");
                    } else if sumnode_shell.is_some() {
                        let free_fn = self.get_or_declare_fn("lin_tagged_free_box", self.context.void_type().fn_type(&[ptr_ty.into()], false));
                        self.builder.call(free_fn, &[tagged.into()], "");
                    }
                    arr
                }
            }
            // fromJson(value, descriptor) => T | Error (ADR-028). Emit the compile-time schema
            // descriptor as a static i8 global, then call the generic runtime walker. `args[0]`
            // is the (already boxed-to-AnyVal) input value. The result is owned by the caller
            // (the input retained on success, or a fresh Error).
            Intrinsic::FromJson { target, named_defs, view, tested, source } => {
                let value = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let desc_ptr = self.emit_from_json_descriptor(target, named_defs);
                let layout = if *view { None } else { self.typed_layout(target, named_defs) };
                let parser = match source {
                    lir::JsonSource::Value => None,
                    lir::JsonSource::File => Some("lin_read_json_typed"),
                    lir::JsonSource::Text => Some("lin_parse_json_typed"),
                    lir::JsonSource::Held => Some("lin_json_held_decode"),
                };
                if let Some(parser) = parser {
                    let read_fn = self.get_or_declare_fn(
                        parser,
                        ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), ptr_ty.into()], false),
                    );
                    let layout = layout.unwrap_or_else(|| ptr_ty.const_null());
                    return self.builder
                        .call(read_fn, &[value.into(), desc_ptr.into(), layout.into()], "from_json")
                        .try_as_basic_value()
                        .unwrap_basic();
                }
                if let Some(layout) = layout {
                    let typed_fn = self.get_or_declare_fn(
                        "lin_from_json_typed",
                        ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), ptr_ty.into()], false),
                    );
                    return self.builder
                        .call(typed_fn, &[value.into(), desc_ptr.into(), layout.into()], "from_json")
                        .try_as_basic_value()
                        .unwrap_basic();
                }
                // Containers declared wider than a tested `target` are swapped for copies first.
                let narrowed = if *tested { self.emit_view_narrow(value, target) } else { None };
                let value = match narrowed {
                    Some(narrowed) => {
                        let unchanged = self.builder.build_is_null(narrowed, "narrow_same").unwrap();
                        self.builder.select(unchanged, value.into_pointer_value(), narrowed, "narrowed").into()
                    }
                    None => value,
                };
                if *view
                    && (Self::holds_record_list(target, named_defs)
                        || Self::holds_union_container(target, named_defs)
                        || *tested && (Self::holds_record_map(target, named_defs) || Self::sealed_fields(target).is_some()))
                {
                    if let Some(layout) = self.typed_layout(target, named_defs) {
                        let view_fn = self.get_or_declare_fn(
                            if *tested { "lin_view_records_tested" } else { "lin_view_records" },
                            ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false),
                        );
                        let viewed = self.builder
                            .call(view_fn, &[value.into(), layout.into()], "from_json")
                            .try_as_basic_value()
                            .unwrap_basic();
                        if let Some(narrowed) = narrowed {
                            self.builder.call(self.rt.tagged_release, &[narrowed.into()], "");
                        }
                        return viewed;
                    }
                }
                let from_json_fn = self.get_or_declare_fn(
                    if *view { "lin_view_as" } else { "lin_from_json" },
                    ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false),
                );
                let result = self.builder
                    .call(from_json_fn, &[value.into(), desc_ptr.into()], "from_json")
                    .try_as_basic_value()
                    .unwrap_basic();
                if let Some(narrowed) = narrowed {
                    self.builder.call(self.rt.tagged_release, &[narrowed.into()], "");
                }
                result
            }
            Intrinsic::JsonHold { file, names } => {
                let symbol = if *file { "lin_json_hold_file" } else { "lin_json_hold_text" };
                let i64_ty = self.context.i64_type();
                let hold_fn = self.get_or_declare_fn(symbol, ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), i64_ty.into()], false));
                let mut bytes = Vec::new();
                for name in names {
                    bytes.extend_from_slice(&(name.len() as u32).to_le_bytes());
                    bytes.extend_from_slice(name.as_bytes());
                }
                let constant = self.context.const_string(&bytes, false);
                let global = self.module.add_global(constant.get_type(), None, "json_held_names");
                global.set_initializer(&constant);
                global.set_constant(true);
                global.set_linkage(inkwell::module::Linkage::Private);
                let len = i64_ty.const_int(bytes.len() as u64, false);
                self.builder
                    .call(hold_fn, &[args[0].into(), global.as_pointer_value().into(), len.into()], "json_held")
                    .try_as_basic_value()
                    .unwrap_basic()
            }
            Intrinsic::JsonUnhold => {
                let unhold_fn = self.get_or_declare_fn("lin_json_unhold", self.context.void_type().fn_type(&[ptr_ty.into()], false));
                self.builder.call(unhold_fn, &[args[0].into()], "");
                ptr_ty.const_null().into()
            }
            Intrinsic::Retag(retags) => {
                let ptr_ty = self.context.ptr_type(AddressSpace::default());
                let i64_ty = self.context.i64_type();
                let retag = self.get_or_declare_fn("lin_tagged_retag", ptr_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
                let value = if args[0].is_pointer_value() { args[0] } else { self.box_value(args[0], &arg_tys[0]) };
                self.builder
                    .call(retag, &[value.into(), i64_ty.const_int(*retags, false).into()], "retag")
                    .try_as_basic_value()
                    .unwrap_basic()
            }
            Intrinsic::RetagList(retags) => {
                let ptr_ty = self.context.ptr_type(AddressSpace::default());
                let i64_ty = self.context.i64_type();
                let retag = self.get_or_declare_fn("lin_array_retag", ptr_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
                self.builder
                    .call(retag, &[args[0].into(), i64_ty.const_int(*retags, false).into()], "retag_list")
                    .try_as_basic_value()
                    .unwrap_basic()
            }
            Intrinsic::BoxSum => {
                use lin_ir::repr::{Layout, Repr};
                let boxer = match arg_reprs.first() {
                    Some(Repr::Packed(Layout::SumNode { .. } | Layout::NullableSumNode { .. })) => "lin_sumnode_box_retained",
                    // Held by value: there is no node to share, so it is copied into a map object.
                    Some(Repr::Copy(_)) => return self.box_value(args[0], &arg_tys[0]),
                    // Already a box of the value.
                    _ => "lin_tagged_clone",
                };
                let boxer = self.get_or_declare_fn(boxer, ptr_ty.fn_type(&[ptr_ty.into()], false));
                self.builder.call(boxer, &[args[0].into()], "box_sum").try_as_basic_value().unwrap_basic()
            }
            Intrinsic::ConvertContainer { target } => {
                let value = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let shape = self.shape_of(target).unwrap_or_else(|| ptr_ty.const_null());
                let name = if matches!(**target, Type::FixedArray(_)) { "lin_tuple_convert" } else { "lin_list_convert" };
                let convert = self.get_or_declare_fn(name, ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                self.builder
                    .call(convert, &[value.into(), shape.into()], "convert")
                    .try_as_basic_value()
                    .unwrap_basic()
            }
            Intrinsic::Narrow { target, boxed } => {
                let value = args.first().copied().unwrap_or_else(|| ptr_ty.const_null().into());
                let name = if *boxed { "lin_view_narrow_boxed" } else { "lin_view_narrow_list" };
                let shape = self.shape_of(target).unwrap_or_else(|| ptr_ty.const_null());
                let narrow = self.get_or_declare_fn(name, ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                self.builder
                    .call(narrow, &[value.into(), shape.into()], "narrow")
                    .try_as_basic_value()
                    .unwrap_basic()
            }
            Intrinsic::MarkCallCopy { target } => {
                if Self::is_sum_type(target) {
                    if let (Some(&copy), Some(&source), Some(source_ty)) = (args.first(), args.get(1), arg_tys.get(1)) {
                        let name = if Self::is_union_type(source_ty) && !Self::is_sum_type(source_ty) {
                            "lin_sumnode_mark_boxed_call_copy"
                        } else {
                            "lin_sumnode_mark_call_copy"
                        };
                        let mark = self.get_or_declare_fn(name, self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                        self.builder.call(mark, &[copy.into(), source.into()], "");
                    }
                } else if let (Some(&copy), Some(&source), Some(source_ty), true) =
                    (args.first(), args.get(1), arg_tys.get(1), Self::sealed_scalar_fields(target).is_some())
                {
                    let (name, source) = if Self::sealed_scalar_fields(source_ty).is_some() {
                        ("lin_record_mark_call_copy", source)
                    } else if Self::is_union_type(source_ty) {
                        ("lin_record_mark_boxed_call_copy", source)
                    } else {
                        ("lin_record_mark_call_copy", ptr_ty.const_null().into())
                    };
                    let mark = self.get_or_declare_fn(name, self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                    self.builder.call(mark, &[copy.into(), source.into()], "");
                }
                ptr_ty.const_null().into()
            }
            Intrinsic::CheckShape { target, named_defs } => {
                if let Some(value) = args.first().copied() {
                    let desc_ptr = self.emit_from_json_descriptor(target, named_defs);
                    let name = self.fault_named_site(&target.to_string());
                    let check = self.get_or_declare_fn(
                        "lin_anyval_check",
                        self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into(), ptr_ty.into()], false),
                    );
                    self.builder.call(check, &[value.into(), desc_ptr.into(), name.into()], "");
                }
                ptr_ty.const_null().into()
            }
            // The static descriptor of a sealed record, as an i64 address: a hidden argument of a
            // `lin-runtime` FFI call that builds that record (PERFORMANCE.md § Runtime-built records). The SAME globals the
            // record's own allocations use, so the runtime-built value takes the fast pointer-equal
            // descriptor path wherever it is narrowed or projected.
            Intrinsic::SealedDesc { record, heap } => {
                let desc = match Self::sealed_fields(record) {
                    Some(fields) => {
                        let fields = fields.clone();
                        if *heap { self.sealed_descriptor(&fields) } else { self.sealed_named_descriptor(&fields) }
                    }
                    None => ptr_ty.const_null(),
                };
                self.builder.ptr_to_int(desc, self.context.i64_type(), "sealed_desc").into()
            }
            _ => ptr_ty.const_null().into(),
        }
    }

    /// Emit the `fromJson` schema descriptor for `target` as a static, constant `i8` global and
    /// return a pointer to its first byte. The descriptor is a self-contained, position-relative
    /// bytecode the runtime `lin_from_json` walker interprets in lockstep with the value. Object
    /// keys are inlined (length-prefixed UTF-8); recursion uses absolute byte offsets into the
    /// same blob, so recursive/cyclic types terminate. `named_defs` supplies the resolved bodies
    /// of every `Named` type reachable from `target` (codegen has no type environment).
    pub(crate) fn emit_from_json_descriptor(
        &self,
        target: &Type,
        named_defs: &[(String, Type)],
    ) -> inkwell::values::PointerValue<'ctx> {
        let named: std::collections::HashMap<String, Type> =
            named_defs.iter().cloned().collect();
        let mut enc = DescEncoder::new(&named);
        enc.encode(target);
        let bytes = enc.finish();

        let i8_ty = self.context.i8_type();
        let arr_ty = i8_ty.array_type(bytes.len() as u32);
        let consts: Vec<_> = bytes.iter().map(|&b| i8_ty.const_int(b as u64, false)).collect();
        let const_arr = i8_ty.const_array(&consts);
        let global = self.module.add_global(arr_ty, None, "lin_from_json_desc");
        global.set_constant(true);
        global.set_initializer(&const_arr);
        global.as_pointer_value()
    }

    /// Box a raw `*LinPromise` (from a runtime spawn/combinator) into a TaggedVal*(TAG_PROMISE)
    /// so it round-trips through TypeVar slots and arrays like any other tagged value.
    fn box_promise(&mut self, raw: BasicValueEnum<'ctx>) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let f = self.get_or_declare_fn("lin_box_promise", ptr_ty.fn_type(&[ptr_ty.into()], false));
        self.builder.call(f, &[raw.into()], "ir_box_promise").try_as_basic_value().unwrap_basic()
    }

    /// Unbox a boxed promise (TAG_PROMISE) back to the raw `*LinPromise` for await/combinators.
    fn unbox_promise(&mut self, boxed: BasicValueEnum<'ctx>) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let f = self.get_or_declare_fn("lin_unbox_promise", ptr_ty.fn_type(&[ptr_ty.into()], false));
        self.builder.call(f, &[boxed.into()], "ir_unbox_promise").try_as_basic_value().unwrap_basic()
    }

    /// Extract `(fn_ptr, env_ptr, has_env)` from a (possibly boxed) closure value. A null/
    /// non-pointer value yields `(null, null, 0)`. Used by the Worker intrinsic to pull the
    /// handler and onClose closures apart for the runtime.
    fn extract_closure_fields(
        &mut self,
        cls: BasicValueEnum<'ctx>,
        cls_ty: &Type,
    ) -> (BasicValueEnum<'ctx>, BasicValueEnum<'ctx>, BasicValueEnum<'ctx>) {
        let (fp, ep, has, _cls_ptr) = self.extract_closure_fields_full(cls, cls_ty);
        (fp, ep, has)
    }

    /// Like `extract_closure_fields`, but also returns the underlying closure-struct pointer
    /// (`cls_ptr`) — the heap allocation whose refcount lives at offset 0 (layout
    /// `{ i32 rc, i32 pad, ptr fn, ptr env }`). The Worker intrinsic needs this exact pointer so
    /// it can hand the runtime an OWNING reference to the handler closure: a worker built in a
    /// function that RETURNS the worker would otherwise dereference the freed handler env (and
    /// captured `var` cells) once the building frame releases the closure (spec §24.6.4). The
    /// returned `cls_ptr` is null when `cls` is not a pointer value.
    fn extract_closure_fields_full(
        &mut self,
        cls: BasicValueEnum<'ctx>,
        cls_ty: &Type,
    ) -> (BasicValueEnum<'ctx>, BasicValueEnum<'ctx>, BasicValueEnum<'ctx>, BasicValueEnum<'ctx>) {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        if !cls.is_pointer_value() {
            let null = ptr_ty.const_null().into();
            return (null, null, i8_ty.const_zero().into(), ptr_ty.const_null().into());
        }
        let cls_ptr = if Self::is_union_type(cls_ty) {
            self.builder.call(self.rt.unbox_ptr, &[cls.into()], "ir_cls_unbox").try_as_basic_value().unwrap_basic().into_pointer_value()
        } else {
            cls.into_pointer_value()
        };
        let cls_struct_ty = self.closure_struct_type();
        let fn_f = self.builder.struct_gep(cls_struct_ty, cls_ptr, 2, "ir_cls_fn_f");
        let fp = self.builder.load(ptr_ty, fn_f, "ir_cls_fn");
        let env_f = self.builder.struct_gep(cls_struct_ty, cls_ptr, 3, "ir_cls_env_f");
        let ep = self.builder.load(ptr_ty, env_f, "ir_cls_env");
        (fp, ep, i8_ty.const_int(1, false).into(), cls_ptr.into())
    }

    /// Box an opaque runtime handle (ThreadPool/Worker) as TaggedVal*(TAG_HANDLE) so it
    /// round-trips through TypeVar slots / AnyVal params like any tagged value.
    fn box_handle(&mut self, raw: BasicValueEnum<'ctx>) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let f = self.get_or_declare_fn("lin_box_handle", ptr_ty.fn_type(&[ptr_ty.into()], false));
        self.builder.call(f, &[raw.into()], "ir_box_handle").try_as_basic_value().unwrap_basic()
    }

    /// Unbox a boxed handle (TAG_HANDLE) back to the raw ThreadPool/Worker pointer.
    fn unbox_handle(&mut self, boxed: BasicValueEnum<'ctx>) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let f = self.get_or_declare_fn("lin_unbox_handle", ptr_ty.fn_type(&[ptr_ty.into()], false));
        self.builder.call(f, &[boxed.into()], "ir_unbox_handle").try_as_basic_value().unwrap_basic()
    }

    /// Compile a `toString` call on a typed value (used by LinIR intrinsic path).
    /// Stringify a value for the IR path. Delegates to the type-driven
    /// `value_to_string_simple` so that Str returns as-is, numerics use the right
    /// width, and tagged/Array/Object values use the correct runtime dispatch.
    /// `ty` MUST be the input value's type, not the (always-Str) result type.
    /// `compile_to_string_value`, but a RAW nullable sealed record (repr `Packed(NullableRecord)`:
    /// a struct pointer or null, PERFORMANCE.md § Nullable records) is boxed (TAG_RECORD / TAG_NULL) first — the type alone
    /// (`P | Null`) cannot tell it from an already-boxed `TaggedVal*`, so the repr decides (#172).
    pub(crate) fn to_string_repr_aware(&mut self, val: BasicValueEnum<'ctx>, ty: &Type, repr: Option<&lin_ir::repr::Repr>) -> BasicValueEnum<'ctx> {
        let raw_nr = val.is_pointer_value()
            && repr.map_or(false, |r| r.nullable_record_fields().is_some())
            && (Self::nullable_sealed_record_type(ty).is_some() || Self::is_named_nullable_union(ty));
        if raw_nr {
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            let boxed = self.box_nullable_record(val.into_pointer_value(), llvm_fn);
            let s = self.builder.call(self.rt.tagged_to_string, &[boxed.into()], "nr_ttos")
                .try_as_basic_value().unwrap_basic();
            self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
            return s;
        }
        // A `*SumNode` operand (a sum value interpolated: `"${e}"`) is not a `TaggedVal*`: the
        // tagged formatter read its refcount word as a tag (`"true"`). Materialize it to a fresh
        // boxed map first and release the box after formatting.
        if val.is_pointer_value() {
            if let Some(sum_ty) = repr.and_then(|r| r.sumnode_sum_ty()).cloned() {
                let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                let map = self.sumnode_materialize_to_map(val, &sum_ty, llvm_fn);
                let boxed = self.box_map_of(map);
                let s = self.builder.call(self.rt.tagged_to_string, &[boxed.into()], "sn_ttos")
                    .try_as_basic_value().unwrap_basic();
                self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
                return s;
            }
        }
        self.compile_to_string_value(val, ty)
    }

    pub(crate) fn compile_to_string_value(&mut self, val: BasicValueEnum<'ctx>, ty: &Type) -> BasicValueEnum<'ctx> {
        self.value_to_string_simple(val, ty)
    }

}

// ---------------------------------------------------------------------------
// fromJson schema-descriptor encoding (ADR-028)
//
// The descriptor is a flat byte blob describing the target type tree. The runtime walker
// `lin_from_json` interprets it in lockstep with the AnyVal value. All multi-byte integers are
// little-endian. Offsets are absolute byte indices into the same blob (so recursion is just a
// back-edge to an already-emitted node). The encoding MUST match the runtime decoder in
// `crates/lin-runtime/src/decode.rs`.
//
//   KIND_JSON   (0)                            accept any value
//   KIND_NULL   (1)
//   KIND_BOOL   (2)
//   KIND_STRING (3)
//   KIND_INT    (4)  u8 width_bytes, u8 signed     1/2/4/8 ; signed 0|1|2 (2: signed, then the i64 the value must equal)
//   KIND_FLOAT  (5)  u8 width_bytes                4|8
//   KIND_ARRAY  (6)  u32 elem_offset
//   KIND_FIXED  (7)  u32 len, then len * u32 offsets
//   KIND_OBJECT (8)  u32 nfields, then nfields * { u16 key_len, key_bytes, u8 nullable, u32 off }
//   KIND_UNION  (9)  u32 nvariants, then nvariants * u32 offsets
//   KIND_MAP    (11) u32 value_offset, u8 value_needs_conv, u8 key_class [, u32 kind_flags, i128 lo, i128 hi, u32 nset, nset*i128]
//                    `{ K: T }`: key_class 0 = string-keyed (values validated + converted); 1 = integer-keyed (#247):
//                    each JSON key is parsed as an integer in [lo, hi] and an int-keyed map built with `kind_flags`
//   KIND_CONV   (12) u32 inner_offset          wraps a node whose subtree contains a string-keyed map
//   KIND_STRLIT (10) u16 lit_len, lit_bytes      value must be a string equal to this literal
const KIND_JSON: u8 = 0;
const KIND_NULL: u8 = 1;
const KIND_BOOL: u8 = 2;
const KIND_STRING: u8 = 3;
const KIND_INT: u8 = 4;
const KIND_FLOAT: u8 = 5;
const KIND_ARRAY: u8 = 6;
const KIND_FIXED: u8 = 7;
const KIND_OBJECT: u8 = 8;
const KIND_UNION: u8 = 9;
const KIND_STRLIT: u8 = 10;
const KIND_MAP: u8 = 11;
const KIND_CONV: u8 = 12;
const KIND_FUNCTION: u8 = 13;

/// Inclusive value range of an integer map-key type (`{ K: V }` with an integer `K`): the exact
/// range for a fixed-width integer, the literal min..max for a union of int literals.
fn int_key_range(key: &Type) -> (i128, i128) {
    match key {
        Type::Int8 => (i8::MIN as i128, i8::MAX as i128),
        Type::Int16 => (i16::MIN as i128, i16::MAX as i128),
        Type::Int32 => (i32::MIN as i128, i32::MAX as i128),
        Type::Int64 => (i64::MIN as i128, i64::MAX as i128),
        Type::UInt8 => (0, u8::MAX as i128),
        Type::UInt16 => (0, u16::MAX as i128),
        Type::UInt32 => (0, u32::MAX as i128),
        Type::UInt64 => (0, u64::MAX as i128),
        Type::IntLit(n) => (*n as i128, *n as i128),
        Type::Union(vs) if !vs.is_empty() => {
            let mut lo = i128::MAX;
            let mut hi = i128::MIN;
            for v in vs {
                let (l, h) = int_key_range(v);
                lo = lo.min(l);
                hi = hi.max(h);
            }
            (lo, hi)
        }
        _ => (i64::MIN as i128, i64::MAX as i128),
    }
}

/// The explicit allowed values of a map-key type that is a union made ONLY of int literals
/// (`1 | 3`); empty for every other key type (a plain range check applies).
fn int_key_literal_set(key: &Type) -> Vec<i128> {
    match key {
        Type::Union(vs) if !vs.is_empty() && vs.iter().all(|v| matches!(v, Type::IntLit(_))) => {
            let mut out: Vec<i128> = vs.iter().filter_map(|v| if let Type::IntLit(n) = v { Some(*n as i128) } else { None }).collect();
            out.sort();
            out.dedup();
            out
        }
        Type::IntLit(n) => vec![*n as i128],
        _ => Vec::new(),
    }
}

struct DescEncoder<'a> {
    buf: Vec<u8>,
    /// Memo: type Display string → byte offset of its already-emitted node. Lets recursive and
    /// repeated types share one node (and makes cycles terminate).
    memo: std::collections::HashMap<String, u32>,
    named: &'a std::collections::HashMap<String, Type>,
}

impl<'a> DescEncoder<'a> {
    fn new(named: &'a std::collections::HashMap<String, Type>) -> Self {
        Self { buf: Vec::new(), memo: std::collections::HashMap::new(), named }
    }

    fn finish(self) -> Vec<u8> {
        self.buf
    }

    fn put_u8(&mut self, b: u8) {
        self.buf.push(b);
    }
    fn put_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn put_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    /// Reserve a u32 slot, returning its byte offset so it can be back-patched once the referent
    /// node's offset is known.
    fn reserve_u32(&mut self) -> usize {
        let at = self.buf.len();
        self.buf.extend_from_slice(&[0, 0, 0, 0]);
        at
    }
    fn patch_u32(&mut self, at: usize, v: u32) {
        self.buf[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// Encode `ty` as a node, returning its byte offset. The node header is always written at the
    /// returned offset; container children are appended after the header and referenced by
    /// back-patched absolute offsets, so a recursive child can back-edge to this node. Memoised
    /// (by Named name, else by type display) so repeated/recursive types reuse one node.
    fn encode(&mut self, ty: &Type) -> u32 {
        // Resolve a Named reference to its body, keying the memo on the NAME so a recursive
        // back-edge resolves to the in-progress node's offset.
        if let Type::Named(n) = ty {
            if let Some(&off) = self.memo.get(n) {
                return off;
            }
            if let Some(body) = self.named.get(n).cloned() {
                let off = self.buf.len() as u32;
                self.memo.insert(n.clone(), off);
                self.write_node(&body);
                return off;
            }
            let off = self.buf.len() as u32;
            self.put_u8(KIND_JSON);
            return off;
        }

        let key = format!("{}", ty);
        if let Some(&off) = self.memo.get(&key) {
            return off;
        }
        let off = self.buf.len() as u32;
        self.memo.insert(key, off);
        self.write_node(ty);
        off
    }

    /// Write the node header for `ty` at the current buffer position (which the caller has
    /// already recorded as this node's offset), appending and back-patching any children.
    fn write_node(&mut self, ty: &Type) {
        // A subtree containing a string-keyed map may need its decoded value rebuilt (numeric
        // conversion, TAG_RECORD materialisation): mark it with a KIND_CONV wrapper so the
        // runtime decoder walks it; subtrees without maps stay on the zero-copy validate path.
        if self.needs_decode_walk(ty, &mut Vec::new()) {
            self.put_u8(KIND_CONV);
            let slot = self.reserve_u32();
            let inner = self.buf.len() as u32;
            self.write_node_inner(ty);
            self.patch_u32(slot, inner);
        } else {
            self.write_node_inner(ty);
        }
    }

    /// Does decoding `ty` possibly rebuild the value (so it takes the `KIND_CONV` decode walk rather than
    /// the zero-copy validate path)? True for a string-keyed `{ String: T }` map or any numeric leaf
    /// (an integral JSON number into a float target, a float into an integer target, a tagged numeric
    /// array into its flat form), cycle-guarded. Non-numeric subtrees stay zero-copy; at run time the
    /// decoder still returns `Ok(None)` (keep the original) when no element actually needs converting.
    fn needs_decode_walk(&self, ty: &Type, seen: &mut Vec<String>) -> bool {
        match ty {
            // A numeric leaf may need its decoded representation converted (#174: an integral JSON
            // `3` decoded into a `Float64` record field / array element / nullable must become a
            // float, a float-tagged `3.0` into an integer target an integer): such subtrees take
            // the decode (convert) walk, not the zero-copy validate path.
            Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::IntLit(_)
            | Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::UInt64
            | Type::Float32 | Type::Float64 => true,
            Type::Map { .. } => true,
            Type::Array(i) => self.needs_decode_walk(i, seen),
            Type::FixedArray(es) => es.iter().any(|e| self.needs_decode_walk(e, seen)),
            Type::Union(vs) => vs.iter().any(|v| self.needs_decode_walk(v, seen)),
            Type::Object { fields, .. } => fields.values().any(|f| self.needs_decode_walk(f, seen)),
            Type::Named(n) => {
                if seen.contains(n) { return false; }
                seen.push(n.clone());
                match self.named.get(n) {
                    Some(b) => self.needs_decode_walk(b, seen),
                    None => false,
                }
            }
            _ => false,
        }
    }

    /// Can decoding a map VALUE of type `ty` ever require a converted/rebuilt value? True when it
    /// reaches a numeric leaf (representation conversion) or a nested string-keyed map (record
    /// materialisation). `{ String: String | Null }` and friends need no per-value decode.
    fn value_needs_conv(&self, ty: &Type, seen: &mut Vec<String>) -> bool {
        match ty {
            Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::IntLit(_)
            | Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::UInt64
            | Type::Float32 | Type::Float64 => true,
            Type::Map { .. } => true,
            Type::Array(i) => self.value_needs_conv(i, seen),
            Type::FixedArray(es) => es.iter().any(|e| self.value_needs_conv(e, seen)),
            Type::Union(vs) => vs.iter().any(|v| self.value_needs_conv(v, seen)),
            Type::Object { fields, .. } => fields.values().any(|f| self.value_needs_conv(f, seen)),
            Type::Named(n) => {
                if seen.contains(n) { return false; }
                seen.push(n.clone());
                match self.named.get(n) {
                    Some(b) => self.value_needs_conv(b, seen),
                    None => false,
                }
            }
            _ => false,
        }
    }

    fn write_node_inner(&mut self, ty: &Type) {
        match ty {
            Type::Null => self.put_u8(KIND_NULL),
            Type::Bool => self.put_u8(KIND_BOOL),
            Type::Str => self.put_u8(KIND_STRING),
            // A string-literal type validates the JSON value is a string AND equals the exact
            // literal — this is what makes `Result.fromJson(...)` reject a wrong discriminant
            // tag at decode time, so union variants discriminate correctly (ADR-010).
            Type::StrLit(s) => {
                self.put_u8(KIND_STRLIT);
                let lb = s.as_bytes();
                self.put_u16(lb.len() as u16);
                self.buf.extend_from_slice(lb);
            }
            Type::Int8 => { self.put_u8(KIND_INT); self.put_u8(1); self.put_u8(1); }
            Type::Int16 => { self.put_u8(KIND_INT); self.put_u8(2); self.put_u8(1); }
            Type::Int32 => { self.put_u8(KIND_INT); self.put_u8(4); self.put_u8(1); }
            // An integer literal is held at the width of its storage type (`Type::int_lit_storage`).
            Type::IntLit(n) => {
                let width = if ty.int_lit_storage() == Some(Type::Int64) { 8 } else { 4 };
                self.put_u8(KIND_INT);
                self.put_u8(width);
                self.put_u8(2);
                self.buf.extend_from_slice(&(*n as i64).to_le_bytes());
            }
            Type::Int64 => { self.put_u8(KIND_INT); self.put_u8(8); self.put_u8(1); }
            Type::UInt8 => { self.put_u8(KIND_INT); self.put_u8(1); self.put_u8(0); }
            Type::UInt16 => { self.put_u8(KIND_INT); self.put_u8(2); self.put_u8(0); }
            Type::UInt32 => { self.put_u8(KIND_INT); self.put_u8(4); self.put_u8(0); }
            Type::UInt64 => { self.put_u8(KIND_INT); self.put_u8(8); self.put_u8(0); }
            Type::Float32 => { self.put_u8(KIND_FLOAT); self.put_u8(4); }
            Type::Float64 => { self.put_u8(KIND_FLOAT); self.put_u8(8); }
            // Only the tag is testable: the checker refuses a test that would claim more (is_proof.rs).
            Type::Function { .. } => self.put_u8(KIND_FUNCTION),
            // AnyVal / unconstrained TypeVar / opaque handles / iterators / Shared:
            // accept any. `Shared<T>` is an opaque mutable-state box (ADR-043), not a JSON shape,
            // so a `fromJson` target containing it imposes no structural check.
            Type::TypeVar(_)
            | Type::Iterator(_)
            | Type::Never
            | Type::Shared(_)
            // `Stream<T>` is opaque and never a `fromJson` target (not JSON-shaped, not
            // spellable in annotations); included only for match exhaustiveness — accept-any.
            | Type::Stream(_)
            // `Promise<T>` is likewise opaque and never a `fromJson` target — accept-any.
            | Type::Promise(_)
            // Opaque handles (e.g. `TarEntry`) are never `fromJson` targets — accept-any.
            | Type::Opaque(..) => self.put_u8(KIND_JSON),
            // String-keyed `{ String: T }` (#148): validate every value against `T` and convert.
            Type::Map { key, value, .. } => {
                self.put_u8(KIND_MAP);
                let slot = self.reserve_u32();
                let needs = self.value_needs_conv(value, &mut Vec::new());
                self.put_u8(needs as u8);
                if key.is_int_map_key() {
                    // #247: an integer-keyed `{ Int32: T }` map. JSON object keys are always
                    // strings, so the decoder parses each key as an integer (rejecting
                    // non-numeric / out-of-range ones) and rebuilds an int-keyed LinMap using the
                    // same key kind the map-literal path allocates. Layout after `needs`:
                    //   u8 key_class=1, u32 kind_flags, i128 lo, i128 hi (key range, LE).
                    self.put_u8(1);
                    let base: u32 = if key.is_dense_int_key() { 2 } else { 1 };
                    let kind = base | if key.is_unsigned_map_key() { 0x100 } else { 0 };
                    self.put_u32(kind);
                    let (lo, hi) = int_key_range(key);
                    self.buf.extend_from_slice(&lo.to_le_bytes());
                    self.buf.extend_from_slice(&hi.to_le_bytes());
                    // A union of int literals (`1 | 3`) admits exactly those keys: write the set
                    // (u32 count, then i128 each); count 0 means "any key within [lo, hi]".
                    let set = int_key_literal_set(key);
                    self.put_u32(set.len() as u32);
                    for v in set {
                        self.buf.extend_from_slice(&v.to_le_bytes());
                    }
                } else {
                    self.put_u8(0);
                }
                let off = self.encode(value);
                self.patch_u32(slot, off);
            }
            Type::Array(inner) => {
                self.put_u8(KIND_ARRAY);
                let slot = self.reserve_u32();
                let elem_off = self.encode(inner);
                self.patch_u32(slot, elem_off);
            }
            Type::FixedArray(elems) => {
                self.put_u8(KIND_FIXED);
                self.put_u32(elems.len() as u32);
                let mut slots = Vec::with_capacity(elems.len());
                for _ in elems {
                    slots.push(self.reserve_u32());
                }
                for (e, slot) in elems.iter().zip(slots) {
                    let off = self.encode(e);
                    self.patch_u32(slot, off);
                }
            }
            Type::Object { fields, .. } => {
                self.put_u8(KIND_OBJECT);
                self.put_u32(fields.len() as u32);
                // Header rows are variable-length (inline keys), so emit each row then its value
                // node right after the whole header is impossible to pre-size; instead emit all
                // rows with reserved value-offset slots, then encode value nodes and patch.
                let mut value_slots = Vec::with_capacity(fields.len());
                for (key, vty) in fields.iter() {
                    let kb = key.as_bytes();
                    self.put_u16(kb.len() as u16);
                    self.buf.extend_from_slice(kb);
                    let nullable = field_is_nullable(vty, self.named, &mut Vec::new());
                    self.put_u8(if nullable { 1 } else { 0 });
                    value_slots.push((self.reserve_u32(), vty.clone()));
                }
                for (slot, vty) in value_slots {
                    let off = self.encode(&vty);
                    self.patch_u32(slot, off);
                }
            }
            Type::Union(variants) => {
                self.put_u8(KIND_UNION);
                self.put_u32(variants.len() as u32);
                let mut slots = Vec::with_capacity(variants.len());
                for _ in variants {
                    slots.push(self.reserve_u32());
                }
                for (v, slot) in variants.iter().zip(slots) {
                    let off = self.encode(v);
                    self.patch_u32(slot, off);
                }
            }
            Type::Named(n) => {
                // Reached only if `encode` did not resolve it (no body provided): back-edge if
                // memoised, else opaque AnyVal.
                if let Some(&off) = self.memo.get(n) {
                    // Re-emit as an alias node is not supported; the simplest correct behaviour is
                    // to inline a back-edge via KIND_UNION-of-one is overkill. We instead duplicate
                    // by encoding AnyVal (safe, accept-any). Recursive named types always have a body
                    // in `named`, so this path is for truly-unknown names only.
                    let _ = off;
                    self.put_u8(KIND_JSON);
                } else {
                    self.put_u8(KIND_JSON);
                }
            }
        }
    }
}

/// A target object FIELD is "nullable" (its absence in the AnyVal is allowed) when its type
/// includes `Null`, possibly through an alias — mirrors the object compatibility rule in
/// `lin-check/src/compat.rs`.
fn field_is_nullable(t: &Type, named: &std::collections::HashMap<String, Type>, seen: &mut Vec<String>) -> bool {
    match t {
        Type::Null => true,
        Type::Union(variants) => variants.iter().any(|v| field_is_nullable(v, named, seen)),
        Type::Named(n) if !seen.contains(n) => {
            seen.push(n.clone());
            named.get(n).is_some_and(|body| field_is_nullable(body, named, seen))
        }
        _ => false,
    }
}

impl<'ctx> Codegen<'ctx> {
    /// `lin_string_length` with its cached case open-coded: a string whose hash word says it is all
    /// ASCII has as many code points as bytes (LinString: len at 4, hash word at 8).
    pub(crate) fn string_length_inline(&mut self, s: BasicValueEnum<'ctx>) -> BasicValueEnum<'ctx> {
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let sp = s.into_pointer_value();
        let is_ascii = self.string_is_ascii(sp);
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let fast_b = self.context.append_basic_block(llvm_fn, "slen_fast");
        let slow_b = self.context.append_basic_block(llvm_fn, "slen_slow");
        let merge_b = self.context.append_basic_block(llvm_fn, "slen_mrg");
        self.builder.conditional_branch(is_ascii, fast_b, slow_b);
        self.builder.position_at_end(fast_b);
        let len_p = unsafe { self.builder.gep(i8_ty, sp, &[i64_ty.const_int(4, false)], "slen_len_p") };
        let fast = self.builder.load(i32_ty, len_p, "slen_len");
        self.builder.unconditional_branch(merge_b);
        self.builder.position_at_end(slow_b);
        let slow = self.builder.call(self.rt.string_length, &[s.into()], "ir_slen").try_as_basic_value().unwrap_basic();
        self.builder.unconditional_branch(merge_b);
        self.builder.position_at_end(merge_b);
        let phi = self.builder.phi(i32_ty, "slen");
        phi.add_incoming(&[(&fast, fast_b), (&slow, slow_b)]);
        phi.as_basic_value()
    }
}
