use super::builder_ext::BuilderExt;
use inkwell::values::BasicValueEnum;
use inkwell::{AddressSpace, IntPredicate, FloatPredicate};

use lin_check::types::Type;
use lin_parse::ast::BinOp;
use lin_ir::ir as lir;
use super::Codegen;

impl<'ctx> Codegen<'ctx> {
    /// Reclaim a TaggedVal* operand shell that `box_rhs`/`box_lhs` FRESHLY allocated for a
    /// concrete operand before passing it to a tagged runtime helper (`lin_tagged_eq` /
    /// `lin_tagged_cmp` / `lin_tagged_arith`). Those helpers only READ their operands, so the
    /// shell is otherwise leaked. Frees the 16-byte shell ONLY (`lin_tagged_free_box`), never the
    /// inner payload — the inner is a scalar (no heap) or, for a string literal, a borrowed string
    /// the box does not own. A no-op when the operand's static type was a union: `box_*` then
    /// returned the value unchanged and it is owned elsewhere (must not be freed). Cached-box-safe.
    fn free_fresh_operand_box(&mut self, operand: BasicValueEnum<'ctx>, operand_ty: &Type) {
        if Self::is_union_type(operand_ty) || !operand.is_pointer_value() {
            return;
        }
        let ptr_t = self.context.ptr_type(AddressSpace::default());
        let free_fn = self.get_or_declare_fn(
            "lin_tagged_free_box",
            self.context.void_type().fn_type(&[ptr_t.into()], false));
        self.builder.call(free_fn, &[operand.into()], "");
    }

    /// True when the value's runtime kind is not known statically: an `AnyVal`, alone or in a union.
    fn is_dynamic(ty: &Type) -> bool {
        matches!(ty, Type::TypeVar(_))
            || matches!(ty, Type::Union(members) if members.iter().any(|m| matches!(m, Type::TypeVar(_))))
    }

    /// A float, or a union with a float member.
    fn may_hold_float(ty: &Type) -> bool {
        ty.is_float() || matches!(ty, Type::Union(members) if members.iter().any(Type::is_float))
    }

    /// An ordering decided by a runtime function, for operands a three-way comparison cannot answer:
    /// an `AnyVal`, whose kinds may have no order, and a float, whose NaN is unordered.
    fn emit_runtime_order(
        &mut self,
        order_fn: &str,
        lv: BasicValueEnum<'ctx>,
        rv: BasicValueEnum<'ctx>,
        op: &BinOp,
    ) -> BasicValueEnum<'ctx> {
        let i8_ty = self.context.i8_type();
        let ptr_t = self.context.ptr_type(AddressSpace::default());
        let order_fn = self.get_or_declare_fn(
            order_fn,
            i8_ty.fn_type(&[ptr_t.into(), ptr_t.into(), i8_ty.into()], false));
        let code = match op {
            BinOp::Lt => 0, BinOp::LtEq => 1, BinOp::Gt => 2, _ => 3,
        };
        let ordered = self.builder.call(order_fn, &[lv.into(), rv.into(), i8_ty.const_int(code, false).into()], "ir_order")
            .try_as_basic_value().unwrap_basic().into_int_value();
        self.builder.int_truncate(ordered, self.context.bool_type(), "ir_order_b").into()
    }

    pub(crate) fn compile_add(
        &mut self,
        lv: BasicValueEnum<'ctx>,
        rv: BasicValueEnum<'ctx>,
        lty: &Type,
        _rty: &Type,
        _result_type: &Type,
    ) -> BasicValueEnum<'ctx> {
        if lty.is_float() {
            self.builder
                .build_float_add(lv.into_float_value(), rv.into_float_value(), "fadd")
                .unwrap()
                .into()
        } else {
            self.builder
                .build_int_add(lv.into_int_value(), rv.into_int_value(), "add")
                .unwrap()
                .into()
        }
    }

    pub(crate) fn compile_arith_op(
        &mut self,
        lv: BasicValueEnum<'ctx>,
        rv: BasicValueEnum<'ctx>,
        ty: &Type,
        op: &str,
    ) -> BasicValueEnum<'ctx> {
        if ty.is_float() {
            match op {
                "sub" => self.builder.float_sub(lv.into_float_value(), rv.into_float_value(), "fsub").into(),
                "mul" => self.builder.float_mul(lv.into_float_value(), rv.into_float_value(), "fmul").into(),
                _ => unreachable!(),
            }
        } else {
            match op {
                "sub" => self.builder.int_sub(lv.into_int_value(), rv.into_int_value(), "sub").into(),
                "mul" => self.builder.int_mul(lv.into_int_value(), rv.into_int_value(), "mul").into(),
                _ => unreachable!(),
            }
        }
    }

    pub(crate) fn compile_div(
        &mut self,
        lv: BasicValueEnum<'ctx>,
        rv: BasicValueEnum<'ctx>,
        ty: &Type,
    ) -> BasicValueEnum<'ctx> {
        if ty.is_float() {
            self.builder.float_div(lv.into_float_value(), rv.into_float_value(), "fdiv").into()
        } else {
            self.emit_int_zero_check(rv, "division by zero");
            if ty.is_signed() {
                // `MIN / -1` is LLVM UB (#112): wrap to `0 - x` (= MIN for x == MIN) when the
                // divisor is -1, via select so no branch is emitted. The `sdiv` is fed a safe
                // divisor (1) in that case so LLVM never sees the overflowing operands.
                let (l, r) = (lv.into_int_value(), rv.into_int_value());
                let ity = r.get_type();
                let is_m1 = self.builder.int_compare(IntPredicate::EQ, r, ity.const_all_ones(), "sdiv_m1");
                let safe_r = self.builder.select(is_m1, ity.const_int(1, false), r, "sdiv_r").into_int_value();
                let q = self.builder.int_signed_div(l, safe_r, "sdiv");
                let neg = self.builder.int_neg(l, "sdiv_neg");
                self.builder.select(is_m1, neg, q, "sdiv_w").into()
            } else {
                self.builder.int_unsigned_div(lv.into_int_value(), rv.into_int_value(), "udiv").into()
            }
        }
    }

    pub(crate) fn compile_mod(
        &mut self,
        lv: BasicValueEnum<'ctx>,
        rv: BasicValueEnum<'ctx>,
        ty: &Type,
    ) -> BasicValueEnum<'ctx> {
        if ty.is_float() {
            self.builder.float_rem(lv.into_float_value(), rv.into_float_value(), "frem").into()
        } else {
            self.emit_int_zero_check(rv, "modulo by zero");
            if ty.is_signed() {
                // `MIN % -1` is LLVM UB (#112): the result is 0 whenever the divisor is -1.
                let (l, r) = (lv.into_int_value(), rv.into_int_value());
                let ity = r.get_type();
                let is_m1 = self.builder.int_compare(IntPredicate::EQ, r, ity.const_all_ones(), "srem_m1");
                let safe_r = self.builder.select(is_m1, ity.const_int(1, false), r, "srem_r").into_int_value();
                let m = self.builder.int_signed_rem(l, safe_r, "srem");
                self.builder.select(is_m1, ity.const_zero(), m, "srem_w").into()
            } else {
                self.builder.int_unsigned_rem(lv.into_int_value(), rv.into_int_value(), "urem").into()
            }
        }
    }

    /// Emit a runtime panic if the integer value `val` is zero.
    /// The static `path:line:col` string of the instruction being compiled, as a `LinString*`
    /// constant, or null when the instruction has no tracked source location. Only ever passed to
    /// cold fault calls.
    pub(crate) fn fault_loc_arg(&self) -> inkwell::values::PointerValue<'ctx> {
        match self.fault_loc_text() {
            Some(loc) => self.compile_string_lit(&loc).into_pointer_value(),
            None => self.context.ptr_type(inkwell::AddressSpace::default()).const_null(),
        }
    }

    fn fault_loc_text(&self) -> Option<String> {
        let (Some((owner, span)), Some((path, text))) = (self.fault_span, self.fault_source.as_ref()) else {
            return None;
        };
        if self.builder.get_insert_block().and_then(|b| b.get_parent()) != Some(owner) {
            return None;
        }
        let (line, col) = span.line_col(text);
        Some(format!("{path}:{line}:{col}"))
    }

    /// The name a checked conversion reports, with this site's location after a NUL: one constant,
    /// so that naming the site costs the passing path nothing.
    pub(crate) fn fault_named_site(&mut self, name: &str) -> BasicValueEnum<'ctx> {
        let loc = self.fault_loc_text().unwrap_or_default();
        self.compile_string_lit(&format!("{name}\0{loc}"))
    }

    /// The runtime parser to call for `name`, a `std/number` `parse*` or one of its fused forms, when
    /// the call has a location for its fault to name.
    pub(crate) fn located_parse(&self, name: &str) -> Option<String> {
        const TYPES: [(&str, &str); 8] = [
            ("Int32", "int32"),
            ("Int64", "int64"),
            ("UInt8", "uint8"),
            ("UInt16", "uint16"),
            ("UInt32", "uint32"),
            ("UInt64", "uint64"),
            ("Float32", "float32"),
            ("Float64", "float64"),
        ];
        let symbol = if let Some(ty) = name.strip_prefix("std_number_parse") {
            let (_, ty) = TYPES.iter().find(|(lin, _)| *lin == ty)?;
            format!("lin_parse_{ty}_at")
        } else {
            let (ty, form) = name.strip_prefix("lin_parse_")?.split_once('_')?;
            if !TYPES.iter().any(|(_, rt)| *rt == ty) || !matches!(form, "range" | "field") {
                return None;
            }
            format!("{name}_at")
        };
        (!self.fault_loc_arg().is_null()).then_some(symbol)
    }

    pub(crate) fn emit_int_zero_check(&mut self, val: BasicValueEnum<'ctx>, msg: &str) {
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let zero = val.into_int_value().get_type().const_zero();
        let is_zero = self.builder.int_compare(inkwell::IntPredicate::EQ, val.into_int_value(), zero, "divzero_chk");
        let panic_bb = self.context.append_basic_block(llvm_fn, "divzero_panic");
        let ok_bb = self.context.append_basic_block(llvm_fn, "divzero_ok");
        self.builder.conditional_branch(is_zero, panic_bb, ok_bb);
        self.builder.position_at_end(panic_bb);
        let panic_msg = self.compile_string_lit(msg);
        let loc = self.fault_loc_arg();
        self.builder.call(self.rt.panic, &[panic_msg.into(), loc.into()], "");
        self.builder.unreachable();
        self.builder.position_at_end(ok_bb);
    }

    /// `startsWith` (`endsWith` with `at_end`) as a length test and a `memcmp` of the affix's bytes.
    /// Once the std wrapper is inlined into a caller passing a literal, LLVM knows the length and
    /// expands the compare into integer loads.
    pub(crate) fn emit_string_affix_test(
        &mut self,
        s: inkwell::values::PointerValue<'ctx>,
        affix: inkwell::values::PointerValue<'ctx>,
        at_end: bool,
    ) -> inkwell::values::IntValue<'ctx> {
        use inkwell::IntPredicate::{EQ, ULE};
        let ctx = self.context;
        let (bool_ty, i8_ty, i32_ty, i64_ty) = (ctx.bool_type(), ctx.i8_type(), ctx.i32_type(), ctx.i64_type());
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let entry_bb = self.builder.get_insert_block().unwrap();
        let bytes_bb = ctx.append_basic_block(llvm_fn, "affix_bytes");
        let done_bb = ctx.append_basic_block(llvm_fn, "affix_done");
        let offset = |this: &Self, p, at| unsafe { this.builder.gep(i8_ty, p, &[at], "affix_p") };

        let len = self.builder.load(i32_ty, offset(self, s, i64_ty.const_int(4, false)), "affix_slen").into_int_value();
        let n = self.builder.load(i32_ty, offset(self, affix, i64_ty.const_int(4, false)), "affix_len").into_int_value();
        let fits = self.builder.int_compare(ULE, n, len, "affix_fits");
        self.builder.conditional_branch(fits, bytes_bb, done_bb);

        self.builder.position_at_end(bytes_bb);
        let mut data = offset(self, s, i64_ty.const_int(16, false));
        if at_end {
            let skip = self.builder.int_sub(len, n, "affix_skip");
            let skip = self.builder.int_z_extend(skip, i64_ty, "affix_skip64");
            data = offset(self, data, skip);
        }
        let affix_data = offset(self, affix, i64_ty.const_int(16, false));
        let ptr_ty = s.get_type();
        let memcmp = self.get_or_declare_fn("memcmp", i32_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), i64_ty.into()], false));
        let n64 = self.builder.int_z_extend(n, i64_ty, "affix_len64");
        let order = self.builder
            .call(memcmp, &[data.into(), affix_data.into(), n64.into()], "affix_memcmp")
            .try_as_basic_value()
            .unwrap_basic()
            .into_int_value();
        let same = self.builder.int_compare(EQ, order, i32_ty.const_zero(), "affix_same");
        let bytes_end_bb = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(done_bb);

        self.builder.position_at_end(done_bb);
        let phi = self.builder.phi(bool_ty, "affix_res");
        phi.add_incoming(&[(&bool_ty.const_zero(), entry_bb), (&same, bytes_end_bb)]);
        phi.as_basic_value().into_int_value()
    }

    /// The types [`Self::emit_tagged_eq_value`] compares with a union.
    fn compares_unboxed(ty: &Type) -> bool {
        ty.is_string_ish() || ty.is_numeric() || matches!(ty, Type::Bool)
    }

    /// `lin_tagged_eq(boxed, box(value))` without allocating the box. The same kind of value is
    /// compared in the caller. A number of another kind may still be equal, so numbers go on to the
    /// runtime with a box on the stack; nothing else equals a string or a `Boolean`.
    fn emit_tagged_eq_value(
        &mut self,
        boxed: inkwell::values::PointerValue<'ctx>,
        value: BasicValueEnum<'ctx>,
        ty: &Type,
    ) -> inkwell::values::IntValue<'ctx> {
        use inkwell::IntPredicate::EQ;
        let ctx = self.context;
        let (bool_ty, i8_ty, i64_ty) = (ctx.bool_type(), ctx.i8_type(), ctx.i64_type());
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let [same_bb, other_bb, done_bb] = ["teqv_same", "teqv_other", "teqv_done"].map(|n| ctx.append_basic_block(llvm_fn, n));
        let safe = self.tagged_or_null_box(boxed);
        let tag = self.builder.load(i8_ty, safe, "teqv_tag").into_int_value();
        // A float is left to the runtime whole.
        let tag_matches = if ty.is_float() {
            bool_ty.const_zero()
        } else {
            self.builder.int_compare(EQ, tag, i8_ty.const_int(Self::type_tag(ty) as u64, false), "teqv_kind")
        };
        self.builder.conditional_branch(tag_matches, same_bb, other_bb);

        self.builder.position_at_end(same_bb);
        let payload_ptr = unsafe { self.builder.gep(i8_ty, safe, &[i64_ty.const_int(8, false)], "teqv_payp") };
        let same = if ty.is_float() {
            bool_ty.const_zero()
        } else if ty.is_string_ish() {
            let ptr_t = ctx.ptr_type(AddressSpace::default());
            let held = self.builder.load(ptr_t, payload_ptr, "teqv_str").into_pointer_value();
            self.emit_string_eq(held, value.into_pointer_value())
        } else {
            let held = self.builder.load(i64_ty, payload_ptr, "teqv_int").into_int_value();
            let wanted = self.tagged_payload_i64(&value, ty);
            self.builder.int_compare(EQ, held, wanted, "teqv_eq")
        };
        let same_end = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(done_bb);

        self.builder.position_at_end(other_bb);
        let other = if ty.is_numeric() {
            let ptr_t = ctx.ptr_type(AddressSpace::default());
            let view = self.build_tagged_val_alloca(&value, ty);
            let eq_fn = self.get_or_declare_fn("lin_tagged_eq", i8_ty.fn_type(&[ptr_t.into(), ptr_t.into()], false));
            let eq = self.builder.call(eq_fn, &[boxed.into(), view.into()], "teqv_call")
                .try_as_basic_value().unwrap_basic().into_int_value();
            self.builder.int_truncate(eq, bool_ty, "teqv_other_b")
        } else {
            bool_ty.const_zero()
        };
        let other_end = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(done_bb);

        self.builder.position_at_end(done_bb);
        let phi = self.builder.phi(bool_ty, "teqv_res");
        phi.add_incoming(&[(&same, same_end), (&other, other_end)]);
        phi.as_basic_value().into_int_value()
    }

    /// `lin_string_eq(a, b)`, answering here when the pointers are the same or the lengths or last
    /// bytes differ. Either side may be null.
    fn emit_string_eq(
        &mut self,
        a: inkwell::values::PointerValue<'ctx>,
        b: inkwell::values::PointerValue<'ctx>,
    ) -> inkwell::values::IntValue<'ctx> {
        use inkwell::IntPredicate::EQ;
        let ctx = self.context;
        let bool_ty = ctx.bool_type();
        let i8_ty = ctx.i8_type();
        let i32_ty = ctx.i32_type();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let entry_bb = self.builder.get_insert_block().unwrap();
        let [null_bb, len_bb, some_bb, last_bb, call_bb, done_bb] =
            ["seq_null", "seq_len", "seq_some", "seq_last", "seq_call", "seq_done"].map(|n| ctx.append_basic_block(llvm_fn, n));

        let same = self.builder.int_compare(EQ, a, b, "seq_same");
        self.builder.conditional_branch(same, done_bb, null_bb);

        self.builder.position_at_end(null_bb);
        let a_null = self.builder.int_compare(EQ, a, a.get_type().const_null(), "seq_anull");
        let b_null = self.builder.int_compare(EQ, b, b.get_type().const_null(), "seq_bnull");
        let either = self.builder.or(a_null, b_null, "seq_isnull");
        self.builder.conditional_branch(either, done_bb, len_bb);

        self.builder.position_at_end(len_bb);
        let len_of = |this: &mut Self, p: inkwell::values::PointerValue<'ctx>| {
            let ptr = unsafe { this.builder.gep(i8_ty, p, &[i32_ty.const_int(4, false)], "seq_lenp") };
            this.builder.load(i32_ty, ptr, "seq_n").into_int_value()
        };
        // One branch per question, so that each constant answer reaches the caller's own branch.
        let (len, b_len) = (len_of(self, a), len_of(self, b));
        let len_same = self.builder.int_compare(EQ, len, b_len, "seq_lenok");
        self.builder.conditional_branch(len_same, some_bb, done_bb);

        self.builder.position_at_end(some_bb);
        let empty = self.builder.int_compare(EQ, len, i32_ty.const_zero(), "seq_empty");
        self.builder.conditional_branch(empty, done_bb, last_bb);

        self.builder.position_at_end(last_bb);
        let offset = self.builder.int_add(len, i32_ty.const_int(15, false), "seq_off");
        let last_of = |this: &mut Self, p: inkwell::values::PointerValue<'ctx>| {
            let ptr = unsafe { this.builder.gep(i8_ty, p, &[offset], "seq_lastp") };
            this.builder.load(i8_ty, ptr, "seq_lastb").into_int_value()
        };
        let (x, y) = (last_of(self, a), last_of(self, b));
        let last_same = self.builder.int_compare(EQ, x, y, "seq_lasteq");
        self.builder.conditional_branch(last_same, call_bb, done_bb);

        self.builder.position_at_end(call_bb);
        let called = self.builder
            .call(self.rt.string_eq, &[a.into(), b.into()], "seq")
            .try_as_basic_value()
            .unwrap_basic()
            .into_int_value();
        let call_end_bb = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(done_bb);

        self.builder.position_at_end(done_bb);
        let phi = self.builder.phi(bool_ty, "seq_res");
        phi.add_incoming(&[
            (&bool_ty.const_int(1, false), entry_bb),
            (&bool_ty.const_zero(), null_bb),
            (&bool_ty.const_zero(), len_bb),
            (&bool_ty.const_int(1, false), some_bb),
            (&bool_ty.const_zero(), last_bb),
            (&called, call_end_bb),
        ]);
        phi.as_basic_value().into_int_value()
    }

    /// Inline `lin_string_eq(p, lit)` for a constant literal: pointer identity, null, length, then a
    /// constant-width byte compare (one or two integer loads up to 16 bytes, `memcmp` beyond).
    /// `p` may be null (a null never equals a string), exactly as in `lin_string_eq`.
    pub(crate) fn emit_string_eq_literal(
        &mut self,
        p: inkwell::values::PointerValue<'ctx>,
        lit: inkwell::values::PointerValue<'ctx>,
        bytes: &[u8],
    ) -> inkwell::values::IntValue<'ctx> {
        use inkwell::IntPredicate::EQ;
        let ctx = self.context;
        let bool_ty = ctx.bool_type();
        let i8_ty = ctx.i8_type();
        let i32_ty = ctx.i32_type();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let entry_bb = self.builder.get_insert_block().unwrap();
        let null_bb = ctx.append_basic_block(llvm_fn, "seql_null");
        let len_bb = ctx.append_basic_block(llvm_fn, "seql_len");
        let done_bb = ctx.append_basic_block(llvm_fn, "seql_done");

        let same = self.builder.int_compare(EQ, p, lit, "seql_same");
        self.builder.conditional_branch(same, done_bb, null_bb);

        self.builder.position_at_end(null_bb);
        let is_null = self.builder.int_compare(EQ, p, p.get_type().const_null(), "seql_isnull");
        self.builder.conditional_branch(is_null, done_bb, len_bb);

        self.builder.position_at_end(len_bb);
        let len_ptr = unsafe { self.builder.gep(i8_ty, p, &[i32_ty.const_int(4, false)], "seql_lenp") };
        let len = self.builder.load(i32_ty, len_ptr, "seql_len").into_int_value();
        let len_ok = self.builder.int_compare(EQ, len, i32_ty.const_int(bytes.len() as u64, false), "seql_lenok");
        if bytes.is_empty() {
            self.builder.unconditional_branch(done_bb);
            self.builder.position_at_end(done_bb);
            let phi = self.builder.phi(bool_ty, "seql_res");
            phi.add_incoming(&[
                (&bool_ty.const_int(1, false), entry_bb),
                (&bool_ty.const_zero(), null_bb),
                (&len_ok, len_bb),
            ]);
            return phi.as_basic_value().into_int_value();
        }
        let bytes_bb = ctx.append_basic_block(llvm_fn, "seql_bytes");
        self.builder.conditional_branch(len_ok, bytes_bb, done_bb);

        self.builder.position_at_end(bytes_bb);
        let data = unsafe { self.builder.gep(i8_ty, p, &[i32_ty.const_int(16, false)], "seql_data") };
        let n = bytes.len();
        let chunk = |this: &Self, off: usize, width: usize| {
            let int_ty = match width {
                1 => ctx.i8_type(),
                2 => ctx.i16_type(),
                4 => ctx.i32_type(),
                _ => ctx.i64_type(),
            };
            let mut v: u64 = 0;
            for (i, b) in bytes[off..off + width].iter().enumerate() {
                v |= (*b as u64) << (8 * i);
            }
            let ptr = unsafe { this.builder.gep(i8_ty, data, &[i32_ty.const_int(off as u64, false)], "seql_cp") };
            let load = this.builder.build_load(int_ty, ptr, "seql_w").unwrap();
            inkwell::values::BasicValue::as_instruction_value(&load).unwrap().set_alignment(1).unwrap();
            this.builder.int_compare(EQ, load.into_int_value(), int_ty.const_int(v, false), "seql_weq")
        };
        let bytes_ok = if n > 16 {
            let i64_ty = ctx.i64_type();
            let memcmp_ty = i32_ty.fn_type(&[p.get_type().into(), p.get_type().into(), i64_ty.into()], false);
            let memcmp = self.get_or_declare_fn("memcmp", memcmp_ty);
            let lit_data = unsafe { self.builder.gep(i8_ty, lit, &[i32_ty.const_int(16, false)], "seql_ldata") };
            let r = self.builder
                .call(memcmp, &[data.into(), lit_data.into(), i64_ty.const_int(n as u64, false).into()], "seql_memcmp")
                .try_as_basic_value()
                .unwrap_basic()
                .into_int_value();
            self.builder.int_compare(EQ, r, i32_ty.const_zero(), "seql_mcz")
        } else {
            let width = match n { 1 => 1, 2..=3 => 2, 4..=7 => 4, _ => 8 };
            let first = chunk(self, 0, width);
            if n == width {
                first
            } else {
                let second = chunk(self, n - width, width);
                self.builder.and(first, second, "seql_both")
            }
        };
        let bytes_end_bb = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(done_bb);

        self.builder.position_at_end(done_bb);
        let phi = self.builder.phi(bool_ty, "seql_res");
        phi.add_incoming(&[
            (&bool_ty.const_int(1, false), entry_bb),
            (&bool_ty.const_zero(), null_bb),
            (&bool_ty.const_zero(), len_bb),
            (&bytes_ok, bytes_end_bb),
        ]);
        phi.as_basic_value().into_int_value()
    }

    /// True when `t` is a plain boxed `TaggedVal*` union value (not a flat nullable, packed record,
    /// nullable record or sum node): the operand shapes `emit_tagged_eq_str_literal` can test.
    pub(crate) fn plain_boxed_union_operand(func: &lir::LinFunction, t: lir::Temp) -> bool {
        func.temp_types.get(&t).is_some_and(|ty| Self::is_union_type(ty))
            && !func.repr_of(t).is_flat_nullable()
            && !func.repr_of(t).is_packed()
            && func.repr_of(t).nullable_record_fields().is_none()
            && func.repr_of(t).nullable_sumnode_sum_ty().is_none()
            && func.repr_of(t).sumnode_sum_ty().is_none()
    }

    /// `lin_tagged_eq(boxed, box_str(lit))` without boxing: a null or non-string box is unequal, a
    /// string box compares its payload with the literal inline.
    pub(crate) fn emit_tagged_eq_str_literal(
        &mut self,
        boxed: inkwell::values::PointerValue<'ctx>,
        lit: inkwell::values::PointerValue<'ctx>,
        bytes: &[u8],
    ) -> inkwell::values::IntValue<'ctx> {
        let ctx = self.context;
        let bool_ty = ctx.bool_type();
        let i8_ty = ctx.i8_type();
        let i64_ty = ctx.i64_type();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let entry_bb = self.builder.get_insert_block().unwrap();
        let str_bb = ctx.append_basic_block(llvm_fn, "teql_str");
        let done_bb = ctx.append_basic_block(llvm_fn, "teql_done");
        let safe = self.tagged_or_null_box(boxed);
        let tag = self.builder.load(i8_ty, safe, "teql_tag").into_int_value();
        let is_str = self.builder.int_compare(
            inkwell::IntPredicate::EQ, tag, i8_ty.const_int(lin_common::tags::TAG_STR as u64, false), "teql_isstr");
        self.builder.conditional_branch(is_str, str_bb, done_bb);
        self.builder.position_at_end(str_bb);
        let payload_p = unsafe { self.builder.gep(i8_ty, safe, &[i64_ty.const_int(8, false)], "teql_pp") };
        let sp = self.builder.load(lit.get_type(), payload_p, "teql_sp").into_pointer_value();
        let eq = self.emit_string_eq_literal(sp, lit, bytes);
        let end_bb = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(done_bb);
        self.builder.position_at_end(done_bb);
        let phi = self.builder.phi(bool_ty, "teql_res");
        phi.add_incoming(&[(&bool_ty.const_zero(), entry_bb), (&eq, end_bb)]);
        phi.as_basic_value().into_int_value()
    }

    pub(crate) fn compile_eq(
        &mut self,
        lv: BasicValueEnum<'ctx>,
        rv: BasicValueEnum<'ctx>,
        ty: &Type,
        rty: &Type,
        negate: bool,
    ) -> BasicValueEnum<'ctx> {
        let i64_ty = self.context.i64_type();
        // Values of different kinds are never equal, and have no common representation to compare.
        let kind = |t: &Type| match t {
            t if t.is_numeric() => Some(0),
            t if t.is_string_ish() => Some(1),
            Type::Bool => Some(2),
            Type::Object { .. } | Type::Map { .. } => Some(3),
            Type::Array(_) | Type::FixedArray(_) => Some(4),
            _ => None,
        };
        let result = if matches!((kind(ty), kind(rty)), (Some(l), Some(r)) if l != r) {
            self.context.bool_type().const_zero()
        } else if ty.is_string_ish() {
            let lit_of = |this: &Self, v: BasicValueEnum<'ctx>| {
                v.is_pointer_value()
                    .then(|| this.str_literal_contents.borrow().get(&v.into_pointer_value()).cloned())
                    .flatten()
            };
            if let Some(bytes) = lit_of(self, rv) {
                self.emit_string_eq_literal(lv.into_pointer_value(), rv.into_pointer_value(), bytes.as_bytes())
            } else if let Some(bytes) = lit_of(self, lv) {
                self.emit_string_eq_literal(rv.into_pointer_value(), lv.into_pointer_value(), bytes.as_bytes())
            } else {
                self.emit_string_eq(lv.into_pointer_value(), rv.into_pointer_value())
            }
        } else if matches!(ty, Type::Object { .. } | Type::Map { .. }) {
            // Structural object/map equality via runtime (order-independent). Phase 2: open objects
            // are LinMap* (TAG_MAP) so use lin_map_eq.
            let eq_i8 = self.builder
                .call(self.rt.map_eq, &[lv.into(), rv.into()], "meq")
                .try_as_basic_value()
                .unwrap_basic()
                .into_int_value();
            self.builder.int_truncate(eq_i8, self.context.bool_type(), "meq_b")
        } else if Self::sealed_array_elem(ty).is_some_and(|f| {
            Self::record_eq_supported(f)
                && Self::sealed_array_elem(rty).is_some_and(|rf| Type::same_layout(f, rf))
        }) {
            let fields = Self::sealed_array_elem(ty).unwrap().clone();
            let ef = self.get_or_build_record_array_eq(&fields);
            self.builder.call(ef, &[lv.into(), rv.into()], "saeq").try_as_basic_value().unwrap_basic().into_int_value()
        } else if Self::sealed_array_elem(ty).is_some() {
            // Sealed-record array equality (Stage 3): materialize both to the tagged Object[] view
            // and compare structurally (deep, order-independent per element). Fail-safe; equality is
            // a rare op for these arrays. The two materialized tagged arrays are released after.
            let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
            let fn_ty = self.context.i8_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false);
            let la = self.sealed_array_to_tagged(lv, ty);
            let ra = self.sealed_array_to_tagged(rv, ty);
            let eq_fn = self.get_or_declare_fn("lin_array_eq", fn_ty);
            let eq_i8 = self.builder.call(eq_fn, &[la.into(), ra.into()], "saeq")
                .try_as_basic_value().unwrap_basic().into_int_value();
            self.builder.call(self.rt.array_release, &[la.into()], "");
            self.builder.call(self.rt.array_release, &[ra.into()], "");
            self.builder.int_truncate(eq_i8, self.context.bool_type(), "saeq_b")
        } else if matches!(ty, Type::FixedArray(_)) && matches!(rty, Type::FixedArray(_) | Type::Array(_)) {
            // A tuple is an array at runtime, flat or tagged by its element types; `lin_array_eq` compares either
            // element by element. Without this the comparison fell through to a pointer compare.
            let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
            let fn_ty = self.context.i8_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false);
            let eq_fn = self.get_or_declare_fn("lin_array_eq", fn_ty);
            let eq_i8 = self.builder.call(eq_fn, &[lv.into(), rv.into()], "teq")
                .try_as_basic_value().unwrap_basic().into_int_value();
            self.builder.int_truncate(eq_i8, self.context.bool_type(), "teq_b")
        } else if let Type::Array(elem) = ty {
            let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
            let fn_ty = self.context.i8_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false);
            // The flat comparisons read both lists at one element type.
            let same_elem = matches!(rty, Type::Array(other) if other == elem || matches!(**other, Type::Never));
            let eq_i8 = if Self::is_flat_scalar(elem) && same_elem {
                let suffix = Self::flat_suffix(elem);
                let eq_fn = self.get_or_declare_fn(&format!("lin_flat_array_eq_{}", suffix), fn_ty);
                self.builder.call(eq_fn, &[lv.into(), rv.into()], "aeq")
                    .try_as_basic_value().unwrap_basic().into_int_value()
            } else {
                let eq_fn = self.get_or_declare_fn("lin_array_eq", fn_ty);
                self.builder.call(eq_fn, &[lv.into(), rv.into()], "aeq")
                    .try_as_basic_value().unwrap_basic().into_int_value()
            };
            self.builder.int_truncate(eq_i8, self.context.bool_type(), "aeq_b")
        } else if ty.is_float() {
            self.builder.float_compare(FloatPredicate::OEQ, lv.into_float_value(), rv.into_float_value(), "feq")
        } else if lv.is_pointer_value() || rv.is_pointer_value() {
            // Pointer comparison (closures, etc.) — compare addresses.
            let lp = if lv.is_pointer_value() {
                self.builder.ptr_to_int(lv.into_pointer_value(), i64_ty, "lpi")
            } else {
                self.builder.int_s_extend_or_bit_cast(lv.into_int_value(), i64_ty, "lpx")
            };
            let rp = if rv.is_pointer_value() {
                self.builder.ptr_to_int(rv.into_pointer_value(), i64_ty, "rpi")
            } else {
                self.builder.int_s_extend_or_bit_cast(rv.into_int_value(), i64_ty, "rpx")
            };
            self.builder.int_compare(IntPredicate::EQ, lp, rp, "peq")
        } else {
            self.builder.int_compare(IntPredicate::EQ, lv.into_int_value(), rv.into_int_value(), "ieq")
        };

        if negate {
            self.builder.not(result, "neq").into()
        } else {
            result.into()
        }
    }

    pub(crate) fn compile_cmp(
        &mut self,
        lv: BasicValueEnum<'ctx>,
        rv: BasicValueEnum<'ctx>,
        ty: &Type,
        signed_pred: IntPredicate,
        unsigned_pred: IntPredicate,
        float_pred: FloatPredicate,
    ) -> BasicValueEnum<'ctx> {
        // String comparison via runtime — pointer comparison is wrong.
        if ty.is_string_ish() {
            let i32_ty = self.context.i32_type();
            let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
            let cmp_fn_ty = i32_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false);
            let cmp_fn = self.get_or_declare_fn("lin_string_cmp", cmp_fn_ty);
            let result = self.builder
                .call(cmp_fn, &[lv.into(), rv.into()], "scmp_result")
                .try_as_basic_value()
                .unwrap_basic()
                .into_int_value();
            let zero = i32_ty.const_zero();
            return self.builder.int_compare(signed_pred, result, zero, "scmp").into();
        }

        let i64_ty = self.context.i64_type();
        // Normalize operand types: if either is a pointer, convert both to i64. Such a compare
        // is an ADDRESS comparison and must use the UNSIGNED predicate (addresses are unsigned;
        // a high-half address would otherwise read as negative).
        let is_ptr_cmp = lv.is_pointer_value() || rv.is_pointer_value();
        let (lv, rv) = if is_ptr_cmp {
            let l = if lv.is_pointer_value() {
                self.builder.ptr_to_int(lv.into_pointer_value(), i64_ty, "lpc").into()
            } else {
                self.builder.int_s_extend_or_bit_cast(lv.into_int_value(), i64_ty, "lext").into()
            };
            let r = if rv.is_pointer_value() {
                self.builder.ptr_to_int(rv.into_pointer_value(), i64_ty, "rpc").into()
            } else {
                self.builder.int_s_extend_or_bit_cast(rv.into_int_value(), i64_ty, "rext").into()
            };
            (l, r)
        } else {
            (lv, rv)
        };

        if ty.is_float() {
            self.builder.float_compare(float_pred, lv.into_float_value(), rv.into_float_value(), "fcmp").into()
        } else if is_ptr_cmp {
            // Address comparison — unsigned (see normalization above).
            self.builder.int_compare(unsigned_pred, lv.into_int_value(), rv.into_int_value(), "pcmp").into()
        } else if ty.is_signed() {
            // Signedness is determined SOLELY by the operand type. The old `bit_width == 64`
            // fallback forced signed predicates for any 64-bit operand, which made a UInt64
            // >= 2^63 (high bit set) compare as negative. UInt64 is unsigned → unsigned predicate.
            self.builder.int_compare(signed_pred, lv.into_int_value(), rv.into_int_value(), "scmp").into()
        } else {
            self.builder.int_compare(unsigned_pred, lv.into_int_value(), rv.into_int_value(), "ucmp").into()
        }
    }

    pub(crate) fn compile_ir_unary(&mut self, val: BasicValueEnum<'ctx>, op: &lir::UnaryOp, _ty: &Type) -> BasicValueEnum<'ctx> {
        match op {
            lir::UnaryOp::Neg => {
                if val.is_int_value() {
                    let iv = val.into_int_value();
                    self.builder.int_neg(iv, "ir_neg").into()
                } else if val.is_float_value() {
                    let fv = val.into_float_value();
                    self.builder.float_neg(fv, "ir_fneg").into()
                } else { val }
            }
            lir::UnaryOp::Not => {
                if val.is_int_value() {
                    let iv = val.into_int_value();
                    self.builder.not(iv, "ir_not").into()
                } else { val }
            }
        }
    }

    pub(crate) fn compile_binary_op_values(
        &mut self,
        lv: BasicValueEnum<'ctx>,
        rv: BasicValueEnum<'ctx>,
        op: &BinOp,
        lty: &Type,
        rty: &Type,
        result_ty: &Type,
    ) -> BasicValueEnum<'ctx> {
        // Box the rhs to a TaggedVal* when comparing against a boxed (union) lhs: a concrete
        // rhs value must be boxed by its STATIC type. A raw `LinString*` (a string literal)
        // is a pointer but NOT a TaggedVal — passing it to lin_tagged_eq/_cmp would read its
        // bytes as a tag/payload and overflow. `box_value` is a no-op when rty is already a
        // union, so this is safe to apply whenever rty is concrete.
        let box_rhs = |s: &mut Self, v: BasicValueEnum<'ctx>| -> BasicValueEnum<'ctx> {
            if Self::is_union_type(rty) { v } else { s.box_value(v, rty) }
        };
        let box_lhs = |s: &mut Self, v: BasicValueEnum<'ctx>| -> BasicValueEnum<'ctx> {
            if Self::is_union_type(lty) { v } else { s.box_value(v, lty) }
        };
        // Spec §9: `==` across unrelated runtime kinds is `false` (`!=` is `true`). When both
        // static types are concrete and fall in different kind classes (Null / Boolean / Number /
        // String), the answer is a compile-time constant. Without this, `null == 0` compared
        // representations (true), `String == Int` mis-called `lin_string_eq`, and `null == 0.5`
        // hit the int/float widening arm. Cross-numeric (Int vs Float) is the same class.
        if matches!(op, BinOp::Eq | BinOp::NotEq) {
            let kind = |t: &Type| -> Option<u8> {
                match t {
                    Type::Null => Some(0),
                    Type::Bool => Some(1),
                    Type::Str | Type::StrLit(_) => Some(3),
                    Type::IntLit(_) => Some(2),
                    t if t.is_numeric() => Some(2),
                    _ => None,
                }
            };
            if let (Some(lk), Some(rk)) = (kind(lty), kind(rty)) {
                if lk != rk {
                    let ne = matches!(op, BinOp::NotEq);
                    return self.context.bool_type().const_int(ne as u64, false).into();
                }
            }
        }
        // Mixed int/float arithmetic (e.g. `5 + 3.0`, or `x % 2` in a `Number`→Float64 specialization
        // where the literal stays Int32): widen the integer operand to float so both sides agree, and
        // dispatch on the float type. The checker permits these numeric combinations without inserting
        // explicit Coerce nodes on both operands. `Mod` is included so a `Number` body's `x % 2`
        // lowers to a native `frem` at Float64 (ADR-008, reversed).
        if matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod
            | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq | BinOp::Eq | BinOp::NotEq)
            && lv.is_int_value() != rv.is_int_value()
            && (lv.is_float_value() || rv.is_float_value())
            && (lv.is_int_value() || lv.is_float_value())
            && (rv.is_int_value() || rv.is_float_value())
        {
            // The computation type follows the checker's `widen_int_float` (spec §21): an int of at
            // most 24 bits (exactly representable in an f32 mantissa) with a Float32 stays Float32;
            // anything else is Float64. Arithmetic must land in the RESULT type the checker chose,
            // or `Int8 * Float32` computes a double and boxes it with `lin_box_float32(float)`
            // (an LLVM signature mismatch). A float result type is authoritative for arithmetic.
            let (int_v, int_ty, float_v) = if lv.is_int_value() { (lv, lty, rv) } else { (rv, rty, lv) };
            let float_w = float_v.into_float_value().get_type().get_bit_width();
            let int_w = int_ty
                .bit_width()
                .map(|b| b as u32)
                .unwrap_or_else(|| int_v.into_int_value().get_type().get_bit_width());
            let is_arith = matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod);
            let use_f32 = match result_ty {
                Type::Float32 if is_arith => true,
                Type::Float64 if is_arith => false,
                _ => float_w == 32 && int_w <= 24,
            };
            let (fty, fstatic) = if use_f32 {
                (self.context.f32_type(), Type::Float32)
            } else {
                (self.context.f64_type(), Type::Float64)
            };
            let int_unsigned = int_ty.is_unsigned();
            let to_f = |s: &Self, v: BasicValueEnum<'ctx>| -> BasicValueEnum<'ctx> {
                if v.is_int_value() {
                    if int_unsigned {
                        s.builder.unsigned_int_to_float(v.into_int_value(), fty, "ir_u2f").into()
                    } else {
                        s.builder.signed_int_to_float(v.into_int_value(), fty, "ir_i2f").into()
                    }
                } else {
                    s.builder.float_cast(v.into_float_value(), fty, "ir_fwiden").into()
                }
            };
            let lf = to_f(self, lv);
            let rf = to_f(self, rv);
            return self.compile_binary_op_values(lf, rf, op, &fstatic, &fstatic, result_ty);
        }
        // Mismatched float widths (Float32 op Float64): widen the narrower operand to the
        // wider with fpext, then dispatch on the wider float type. Without this, `f32 + f64`
        // hit "Both operands to a binary operator are not of the same type".
        if lv.is_float_value() && rv.is_float_value() {
            let lw = lv.into_float_value().get_type().get_bit_width();
            let rw = rv.into_float_value().get_type().get_bit_width();
            if lw != rw {
                let wide_is_left = lw > rw;
                let wide = if wide_is_left { lv.into_float_value().get_type() } else { rv.into_float_value().get_type() };
                let wide_ty = if wide_is_left { lty } else { rty };
                let lf = if lw < wide.get_bit_width() { self.builder.float_ext(lv.into_float_value(), wide, "ir_fpext").into() } else { lv };
                let rf = if rw < wide.get_bit_width() { self.builder.float_ext(rv.into_float_value(), wide, "ir_fpext").into() } else { rv };
                return self.compile_binary_op_values(lf, rf, op, wide_ty, wide_ty, result_ty);
            }
        }
        // A signed and an unsigned integer compare by value (spec §28.10). Where the unsigned side is
        // at least as wide, neither width holds both, so compare at twice the unsigned width. A wider
        // signed side holds both and takes the common path below.
        if lv.is_int_value() && rv.is_int_value() && lty.is_integer() && rty.is_integer() && lty.is_unsigned() != rty.is_unsigned() {
            let predicates = match op {
                BinOp::Eq => Some((IntPredicate::EQ, IntPredicate::EQ)),
                BinOp::NotEq => Some((IntPredicate::NE, IntPredicate::NE)),
                BinOp::Lt => Some((IntPredicate::SLT, IntPredicate::ULT)),
                BinOp::LtEq => Some((IntPredicate::SLE, IntPredicate::ULE)),
                BinOp::Gt => Some((IntPredicate::SGT, IntPredicate::UGT)),
                BinOp::GtEq => Some((IntPredicate::SGE, IntPredicate::UGE)),
                _ => None,
            };
            let width = |t: &Type| u32::from(t.bit_width().unwrap_or(64));
            let (unsigned_w, signed_w, signed) = if lty.is_unsigned() {
                (width(lty), width(rty), rv)
            } else {
                (width(rty), width(lty), lv)
            };
            if let Some((signed_pred, unsigned_pred)) = predicates.filter(|_| unsigned_w >= signed_w) {
                // A constant that is not negative (a literal) needs no extra width.
                let plain = signed.into_int_value().get_sign_extended_constant().is_some_and(|c| c >= 0);
                let (wide, predicate) = match unsigned_w {
                    8 if plain => (self.context.i8_type(), unsigned_pred),
                    16 if plain => (self.context.i16_type(), unsigned_pred),
                    32 if plain => (self.context.i32_type(), unsigned_pred),
                    _ if plain => (self.context.i64_type(), unsigned_pred),
                    8 => (self.context.i16_type(), signed_pred),
                    16 => (self.context.i32_type(), signed_pred),
                    32 => (self.context.i64_type(), signed_pred),
                    _ => (self.context.i128_type(), signed_pred),
                };
                let resize = |s: &Self, v: inkwell::values::IntValue<'ctx>, t: &Type| {
                    let have = v.get_type().get_bit_width();
                    if have == wide.get_bit_width() {
                        v
                    } else if have > wide.get_bit_width() {
                        s.builder.int_truncate(v, wide, "ir_cmp_trunc")
                    } else if t.is_unsigned() || plain {
                        s.builder.int_z_extend(v, wide, "ir_cmp_zext")
                    } else {
                        s.builder.int_s_extend(v, wide, "ir_cmp_sext")
                    }
                };
                let l = resize(self, lv.into_int_value(), lty);
                let r = resize(self, rv.into_int_value(), rty);
                return self.builder.int_compare(predicate, l, r, "ir_mixed_cmp").into();
            }
        }
        // Reconcile integer operand widths before the op. Both operands must share a width;
        // we extend the narrower(s) up to a common TARGET width, choosing sign- vs zero-extend
        // per each SOURCE operand's signedness (so an unsigned UInt8 250 widens to 250, not -6).
        //
        // The target is usually just the wider operand — EXCEPT for ARITHMETIC, where the checker
        // can widen the RESULT type past BOTH operands. Under the mixed-signedness widening rule,
        // neither operand's type can represent every value of the other, so e.g. `Int32 + UInt8`
        // and even `Int32 + UInt32` (both 32-bit) yield `Int64`. The op and its result slot must
        // then be at that result width — otherwise we emit `add i32 …` straight into an `i64`
        // box/return slot (an LLVM type mismatch / miscompile). So for arithmetic, fold the result
        // type's width into the target. Comparisons (Bool result), bitwise, and shift keep their
        // result at the operand width, so they reconcile only the two operands, as before.
        //
        // `wide` is built from the WIDTH, not from a Type: an operand's LLVM value width can
        // legitimately differ from its static type's width (a transient over-wide representation),
        // so deriving the target LLVM type from a `Type` could disagree with `target_w` and make
        // the recursive call fail to converge. Building it from `target_w` guarantees both extended
        // operands are exactly `target_w` bits, so the recursion always terminates.
        // Shifts are exempt: the result has the LEFT operand's width and the amount is
        // resized (and masked) separately in `masked_shift_operands`.
        if lv.is_int_value() && rv.is_int_value() && !matches!(op, BinOp::Shl | BinOp::Shr) {
            let lw = lv.into_int_value().get_type().get_bit_width();
            let rw = rv.into_int_value().get_type().get_bit_width();
            let is_arith = matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod);
            let result_w = if is_arith && result_ty.is_integer() {
                result_ty.bit_width().map(|b| b as u32).unwrap_or(0)
            } else {
                0
            };
            let target_w = lw.max(rw).max(result_w);
            if (lw != target_w || rw != target_w) && lw > 1 && rw > 1 {
                // target_w is always a real Lin integer width (8/16/32/64), the max of the two
                // operand widths and (for arithmetic) the result width.
                let wide = match target_w {
                    8 => self.context.i8_type(),
                    16 => self.context.i16_type(),
                    32 => self.context.i32_type(),
                    _ => self.context.i64_type(),
                };
                // The static type passed to the recursive dispatch (drives div/mod signedness):
                // the result type when it sets the width (it carries the signedness the checker
                // chose — mixed-sign widens to a signed type), else the wider operand's type.
                let target_ty = if result_w == target_w && result_ty.is_integer() {
                    result_ty
                } else if lw >= rw {
                    lty
                } else {
                    rty
                };
                let ext = |s: &Self, v: BasicValueEnum<'ctx>, src_ty: &Type| -> BasicValueEnum<'ctx> {
                    if src_ty.is_signed() {
                        s.builder.int_s_extend(v.into_int_value(), wide, "ir_sext").into()
                    } else {
                        s.builder.int_z_extend(v.into_int_value(), wide, "ir_zext").into()
                    }
                };
                let lext = if lw < target_w { ext(self, lv, lty) } else { lv };
                let rext = if rw < target_w { ext(self, rv, rty) } else { rv };
                return self.compile_binary_op_values(lext, rext, op, target_ty, target_ty, result_ty);
            }
        }
        // Sealed scalar-record equality (sealed-records Stage 1). MUST come before the boxed-union
        // arms below: a sealed Object is not `is_union_type`, but boxing it via `box_value`
        // (Type::Object → box_map) would treat its packed-struct ptr as a LinMap and corrupt.
        // Order-independent per spec §3.4 (a sealed value == a same-shape boxed AnyVal/object).
        if matches!(op, BinOp::Eq | BinOp::NotEq) {
            let l_sealed = Self::sealed_scalar_fields(lty).is_some();
            let r_sealed = Self::sealed_scalar_fields(rty).is_some();
            if l_sealed || r_sealed {
                // Fast path: both the SAME sealed type whose fields are ALL SCALARS → field-wise
                // compare by offset (a direct scalar compare). A record with HEAP fields CANNOT use
                // this — `sealed_eq` would compare field POINTERS, not values — so it falls through
                // to the materialize-both-to-boxed + tagged (deep, order-independent) equality below,
                // which is correct for String/Array/nested-sealed fields.
                let all_scalar = |t: &Type| Self::sealed_scalar_fields(t)
                    .map(|f| f.values().all(Self::is_sealed_scalar_field)).unwrap_or(false);
                if l_sealed && r_sealed && lty.layout_eq(rty) && all_scalar(lty) && lv.is_pointer_value() && rv.is_pointer_value() {
                    let fields = Self::sealed_scalar_fields(lty).unwrap().clone();
                    let eq = self.sealed_eq(lv, rv, &fields);
                    return if matches!(op, BinOp::NotEq) { self.builder.not(eq, "sealed_ne").into() } else { eq.into() };
                }
                // Same layout with heap fields: a generated per-layout equality function compares the
                // slots in place (no materialised maps). Mixed or unsupported shapes fall through.
                if l_sealed && r_sealed && lty.layout_eq(rty) && !all_scalar(lty) && lv.is_pointer_value() && rv.is_pointer_value() {
                    let fields = Self::sealed_scalar_fields(lty).unwrap().clone();
                    if Self::record_eq_supported(&fields) {
                        let ef = self.get_or_build_record_eq(&fields);
                        let eq = self.builder.call(ef, &[lv.into(), rv.into()], "rec_eq").try_as_basic_value().unwrap_basic().into_int_value();
                        return if matches!(op, BinOp::NotEq) { self.builder.not(eq, "rec_ne").into() } else { eq.into() };
                    }
                }
                // Same field set and types in a DIFFERENT layout (field order), all scalar: compare by name.
                if l_sealed && r_sealed && lty == rty && all_scalar(lty) && all_scalar(rty)
                    && lv.is_pointer_value() && rv.is_pointer_value()
                {
                    let lf = Self::sealed_scalar_fields(lty).unwrap().clone();
                    let rf = Self::sealed_scalar_fields(rty).unwrap().clone();
                    let eq = self.sealed_eq_cross(lv, rv, &lf, &rf);
                    return if matches!(op, BinOp::NotEq) { self.builder.not(eq, "sealed_cne").into() } else { eq.into() };
                }
                // Mixed (sealed vs AnyVal/unsealed, or two different sealed shapes): box BOTH sides
                // to a TaggedVal* and use the order-independent tagged equality. A MATERIALIZED
                // (sealed) side wraps a FRESH +1 LinMap owned by the box — reclaim it fully
                // afterwards (shell + inner). A NON-materialized (unsealed/AnyVal) side wraps a
                // BORROWED value — its owner (the enclosing scope) frees it, so reclaim only the
                // 16-byte box SHELL here, never the inner (the historical UAF, ASan-caught).
                let ptr_t = self.context.ptr_type(AddressSpace::default());
                let (lboxed, l_materialized) = if l_sealed {
                    let f = Self::sealed_scalar_fields(lty).unwrap().clone();
                    let obj = self.sealed_materialize_to_map(lv, &f);
                    (self.box_value(obj, &Type::object(f)), true)
                } else { (self.box_value(lv, lty), false) };
                let (rboxed, r_materialized) = if r_sealed {
                    let f = Self::sealed_scalar_fields(rty).unwrap().clone();
                    let obj = self.sealed_materialize_to_map(rv, &f);
                    (self.box_value(obj, &Type::object(f)), true)
                } else { (self.box_value(rv, rty), false) };
                let i8_ty = self.context.i8_type();
                let eq_fn = self.get_or_declare_fn("lin_tagged_eq", i8_ty.fn_type(&[ptr_t.into(), ptr_t.into()], false));
                let eq_u8 = self.builder.call(eq_fn, &[lboxed.into(), rboxed.into()], "sealed_teq").try_as_basic_value().unwrap_basic().into_int_value();
                let eq = self.builder.int_truncate(eq_u8, self.context.bool_type(), "sealed_teq_b");
                let free_box_shell = self.get_or_declare_fn("lin_tagged_free_box", self.context.void_type().fn_type(&[ptr_t.into()], false));
                // Materialized box: full release (drops fresh inner +1). A box freshly created by
                // box_value over a CONCRETE side (a fresh shell wrapping a borrowed inner): free the
                // SHELL only. An already-union side passed through box_value unchanged: it is owned
                // elsewhere — touch nothing.
                if l_materialized { self.builder.call(self.rt.tagged_release, &[lboxed.into()], ""); }
                else if !Self::is_union_type(lty) && lboxed.is_pointer_value() { self.builder.call(free_box_shell, &[lboxed.into()], ""); }
                if r_materialized { self.builder.call(self.rt.tagged_release, &[rboxed.into()], ""); }
                else if !Self::is_union_type(rty) && rboxed.is_pointer_value() { self.builder.call(free_box_shell, &[rboxed.into()], ""); }
                return if matches!(op, BinOp::NotEq) { self.builder.not(eq, "sealed_tne").into() } else { eq.into() };
            }
        }
        // `x == null` / `x != null` on a boxed union: `lin_tagged_eq` against null reduces to
        // "null pointer or TAG_NULL tag", so test the tag inline instead of boxing a null and
        // calling the runtime.
        if matches!(op, BinOp::Eq | BinOp::NotEq) {
            let boxed_operand = if matches!(rty, Type::Null) && Self::is_union_type(lty) && lv.is_pointer_value() {
                Some(lv.into_pointer_value())
            } else if matches!(lty, Type::Null) && Self::is_union_type(rty) && rv.is_pointer_value() {
                Some(rv.into_pointer_value())
            } else {
                None
            };
            if let Some(p) = boxed_operand {
                let is_null = self.emit_tagged_is_null(p);
                return if matches!(op, BinOp::NotEq) {
                    self.builder.not(is_null, "ir_nne").into()
                } else { is_null.into() };
            }
        }
        // Two boxed values of the SAME sum type: when both boxes hold a `TAG_SUMNODE` node, compare
        // the nodes with the generated equality function; any other box content (a materialised map,
        // null) goes through `lin_tagged_eq`.
        if matches!(op, BinOp::Eq | BinOp::NotEq) && lv.is_pointer_value() && rv.is_pointer_value()
            && Self::is_union_type(lty) && Self::is_union_type(rty)
        {
            let sum_of = |t: &Type| if Self::is_sum_type(t) { Some(t.clone()) } else { Self::nullable_sum_type(t) };
            if let (Some(ls), Some(rs)) = (sum_of(lty), sum_of(rty)) {
                if ls.layout_eq(&rs) && Self::sum_eq_supported(&ls) {
                    let i8_ty = self.context.i8_type();
                    let i64_ty = self.context.i64_type();
                    let ptr_ty = self.context.ptr_type(AddressSpace::default());
                    let bool_ty = self.context.bool_type();
                    let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                    let lsafe = self.tagged_or_null_box(lv.into_pointer_value());
                    let rsafe = self.tagged_or_null_box(rv.into_pointer_value());
                    let ltag = self.builder.load(i8_ty, lsafe, "bse_ltag").into_int_value();
                    let rtag = self.builder.load(i8_ty, rsafe, "bse_rtag").into_int_value();
                    let sn = i8_ty.const_int(lin_common::tags::TAG_SUMNODE as u64, false);
                    let lis = self.builder.int_compare(IntPredicate::EQ, ltag, sn, "bse_lsn");
                    let ris = self.builder.int_compare(IntPredicate::EQ, rtag, sn, "bse_rsn");
                    let both = self.builder.and(lis, ris, "bse_both");
                    let fast_bb = self.context.append_basic_block(llvm_fn, "bse_fast");
                    let slow_bb = self.context.append_basic_block(llvm_fn, "bse_slow");
                    let join_bb = self.context.append_basic_block(llvm_fn, "bse_join");
                    self.builder.conditional_branch(both, fast_bb, slow_bb);
                    self.builder.position_at_end(fast_bb);
                    let off8 = i64_ty.const_int(8, false);
                    let lpp = unsafe { self.builder.gep(i8_ty, lsafe, &[off8], "bse_lpp") };
                    let rpp = unsafe { self.builder.gep(i8_ty, rsafe, &[off8], "bse_rpp") };
                    let ln = self.builder.load(ptr_ty, lpp, "bse_ln");
                    let rn = self.builder.load(ptr_ty, rpp, "bse_rn");
                    let fast = self.emit_sum_eq_call(&ls, ln, rn);
                    let fast_end = self.builder.get_insert_block().unwrap();
                    self.builder.unconditional_branch(join_bb);
                    self.builder.position_at_end(slow_bb);
                    let eq_fn = self.get_or_declare_fn("lin_tagged_eq", i8_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                    let slow = self.emit_u8_call_is_true(eq_fn, lv, rv, "bse_slow_eq");
                    let slow_end = self.builder.get_insert_block().unwrap();
                    self.builder.unconditional_branch(join_bb);
                    self.builder.position_at_end(join_bb);
                    let phi = self.builder.phi(bool_ty, "bse_res");
                    phi.add_incoming(&[(&fast, fast_end), (&slow, slow_end)]);
                    let eq = phi.as_basic_value().into_int_value();
                    return if matches!(op, BinOp::NotEq) { self.builder.not(eq, "bse_ne").into() } else { eq.into() };
                }
            }
        }
        // `boxed == "literal"` / `boxed != "literal"`: test the tag and compare the string payload
        // inline; the literal is never boxed and `lin_tagged_eq` is not called.
        if matches!(op, BinOp::Eq | BinOp::NotEq) {
            let lit_of = |this: &Self, v: BasicValueEnum<'ctx>, ty: &Type| {
                (ty.is_string_ish() && v.is_pointer_value())
                    .then(|| this.str_literal_contents.borrow().get(&v.into_pointer_value()).cloned())
                    .flatten()
            };
            let pair = if Self::is_union_type(lty) && lv.is_pointer_value() {
                lit_of(self, rv, rty).map(|b| (lv.into_pointer_value(), rv.into_pointer_value(), b))
            } else if Self::is_union_type(rty) && rv.is_pointer_value() {
                lit_of(self, lv, lty).map(|b| (rv.into_pointer_value(), lv.into_pointer_value(), b))
            } else {
                None
            };
            if let Some((boxed, lit, bytes)) = pair {
                let eq = self.emit_tagged_eq_str_literal(boxed, lit, bytes.as_bytes());
                return if matches!(op, BinOp::NotEq) {
                    self.builder.not(eq, "ir_tlne").into()
                } else { eq.into() };
            }
        }
        // Equality / ordering where EITHER operand is a boxed union (AnyVal/TypeVar). These
        // must be ORDER-SYMMETRIC: `lit == proj` and `proj == lit` have to agree. The boxed
        // operand is a TaggedVal* whose representation differs from a concrete value (e.g. a
        // raw `LinString*` literal, or an i64), so routing through the typed `compile_eq` /
        // `compile_cmp` would misread it (it dispatches on the static `lty` and calls
        // `lin_string_eq`/etc. expecting a raw pointer). Instead box BOTH sides by their
        // STATIC type (a no-op for the already-boxed union side) and dispatch via the tagged
        // runtime ops, which tolerate boxed/null payloads of mixed shapes. The earlier
        // lhs-only branch below handled `proj == lit` but not `lit == proj` — that asymmetry
        // produced order-dependent string equality for boxed-key projections.
        if matches!(op, BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq)
            && ((Self::is_union_type(lty) && lv.is_pointer_value())
                || (Self::is_union_type(rty) && rv.is_pointer_value()))
        {
            // A union against a scalar or a string is compared as that member, without boxing it.
            if matches!(op, BinOp::Eq | BinOp::NotEq) {
                let pair = if Self::is_union_type(lty) && lv.is_pointer_value() && Self::compares_unboxed(rty) {
                    Some((lv.into_pointer_value(), rv, rty))
                } else if Self::is_union_type(rty) && rv.is_pointer_value() && Self::compares_unboxed(lty) {
                    Some((rv.into_pointer_value(), lv, lty))
                } else {
                    None
                };
                if let Some((boxed, value, value_ty)) = pair {
                    let eq = self.emit_tagged_eq_value(boxed, value, value_ty);
                    return if matches!(op, BinOp::NotEq) { self.builder.not(eq, "ir_tne").into() } else { eq.into() };
                }
            }
            let lv_tagged = box_lhs(self, lv);
            let rv_tagged = box_rhs(self, rv);
            // box_lhs/box_rhs FRESHLY allocate a 16-byte TaggedVal shell only when the static
            // operand type is concrete (a union operand is passed through unchanged and is owned
            // elsewhere — must NOT be freed). The tagged eq/cmp helpers only READ their operands,
            // so each freshly created shell must be reclaimed (shell-only; the inner payload is a
            // scalar with no heap, or — for a string literal — a borrowed string the shell does
            // not own). `free_fresh_operand_box` is shell-only, union-aware, and cached-box-safe.
            match op {
                BinOp::Eq | BinOp::NotEq => {
                    let i8_ty = self.context.i8_type();
                    let eq_fn = self.get_or_declare_fn("lin_tagged_eq",
                        i8_ty.fn_type(
                            &[self.context.ptr_type(AddressSpace::default()).into(),
                              self.context.ptr_type(AddressSpace::default()).into()], false));
                    let eq_u8 = self.builder.call(eq_fn, &[lv_tagged.into(), rv_tagged.into()], "ir_teq").try_as_basic_value().unwrap_basic().into_int_value();
                    let eq = self.builder.int_truncate(eq_u8, self.context.bool_type(), "ir_teq_b");
                    self.free_fresh_operand_box(lv_tagged, lty);
                    self.free_fresh_operand_box(rv_tagged, rty);
                    return if matches!(op, BinOp::NotEq) {
                        self.builder.not(eq, "ir_tne").into()
                    } else { eq.into() };
                }
                _ if Self::is_dynamic(lty) || Self::is_dynamic(rty)
                    || Self::may_hold_float(lty) || Self::may_hold_float(rty) =>
                {
                    let order_fn = if Self::is_dynamic(lty) || Self::is_dynamic(rty) {
                        "lin_anyval_order"
                    } else {
                        "lin_union_float_order"
                    };
                    let ordered = self.emit_runtime_order(order_fn, lv_tagged, rv_tagged, op);
                    self.free_fresh_operand_box(lv_tagged, lty);
                    self.free_fresh_operand_box(rv_tagged, rty);
                    return ordered;
                }
                _ => {
                    let i32_ty = self.context.i32_type();
                    let ptr_t = self.context.ptr_type(AddressSpace::default());
                    let cmp_fn = self.get_or_declare_fn("lin_tagged_cmp",
                        i32_ty.fn_type(&[ptr_t.into(), ptr_t.into()], false));
                    let ord = self.builder.call(cmp_fn, &[lv_tagged.into(), rv_tagged.into()], "ir_tcmp").try_as_basic_value().unwrap_basic().into_int_value();
                    self.free_fresh_operand_box(lv_tagged, lty);
                    self.free_fresh_operand_box(rv_tagged, rty);
                    let zero = i32_ty.const_zero();
                    let pred = match op {
                        BinOp::Lt => IntPredicate::SLT, BinOp::LtEq => IntPredicate::SLE,
                        BinOp::Gt => IntPredicate::SGT, _ => IntPredicate::SGE,
                    };
                    return self.builder.int_compare(pred, ord, zero, "ir_tcmp_b").into();
                }
            }
        }
        // When operands are boxed (AnyVal/union), use tagged runtime ops for equality and
        // ordering (which tolerate mixed/null payloads), and unbox to a concrete numeric
        // type for arithmetic. Mirrors the AST path's TypeVar handling in compile_binary_op.
        if Self::is_union_type(lty) && lv.is_pointer_value() {
            match op {
                BinOp::Eq | BinOp::NotEq => {
                    // lin_tagged_eq returns u8 (i8), not i1 — declare it as i8 and
                    // truncate, else the call reads garbage bits and compares as always-true.
                    let i8_ty = self.context.i8_type();
                    let eq_fn = self.get_or_declare_fn("lin_tagged_eq",
                        i8_ty.fn_type(
                            &[self.context.ptr_type(AddressSpace::default()).into(),
                              self.context.ptr_type(AddressSpace::default()).into()], false));
                    // Box the rhs to a TaggedVal* by its STATIC type. A concrete rhs (incl. a
                    // raw LinString* from a string literal) must be boxed; a union rhs is
                    // already a TaggedVal*. `x == 3` boxes 3 as int; `t == "pass"` boxes the
                    // string. (box_rhs is a no-op for union rty.)
                    let rv_tagged = box_rhs(self, rv);
                    let eq_u8 = self.builder.call(eq_fn, &[lv.into(), rv_tagged.into()], "ir_teq").try_as_basic_value().unwrap_basic().into_int_value();
                    let eq = self.builder.int_truncate(eq_u8, self.context.bool_type(), "ir_teq_b");
                    // box_rhs FRESHLY boxed a concrete rhs into a shell that lin_tagged_eq only
                    // read — reclaim the shell (shell-only; inner is a scalar or a borrowed string
                    // the box does not own). A union rhs was passed through unchanged: do NOT free
                    // it (owned elsewhere). `lv` is the incoming union operand — never freed here.
                    self.free_fresh_operand_box(rv_tagged, rty);
                    return if matches!(op, BinOp::NotEq) {
                        self.builder.not(eq, "ir_tne").into()
                    } else { eq.into() };
                }
                BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq => {
                    // Boxed operands may be strings or numbers — use lin_tagged_cmp (returns
                    // -1/0/1) which dispatches on the runtime tag, then compare to 0.
                    let i32_ty = self.context.i32_type();
                    let ptr_t = self.context.ptr_type(AddressSpace::default());
                    let cmp_fn = self.get_or_declare_fn("lin_tagged_cmp",
                        i32_ty.fn_type(&[ptr_t.into(), ptr_t.into()], false));
                    let rv_tagged = box_rhs(self, rv);
                    let ord = self.builder.call(cmp_fn, &[lv.into(), rv_tagged.into()], "ir_tcmp").try_as_basic_value().unwrap_basic().into_int_value();
                    // Reclaim the freshly boxed rhs shell (lin_tagged_cmp only reads it). `lv` is
                    // the incoming union operand owned elsewhere — never freed here.
                    self.free_fresh_operand_box(rv_tagged, rty);
                    let zero = i32_ty.const_zero();
                    let pred = match op {
                        BinOp::Lt => IntPredicate::SLT, BinOp::LtEq => IntPredicate::SLE,
                        BinOp::Gt => IntPredicate::SGT, _ => IntPredicate::SGE,
                    };
                    return self.builder.int_compare(pred, ord, zero, "ir_tcmp_b").into();
                }
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => {
                    // Arithmetic on a boxed union/AnyVal operand: the concrete numeric type
                    // (Int32/Int64/Float64/…) is only known at runtime, so unboxing to a
                    // fixed type here would reinterpret e.g. a Float64's bits as an integer.
                    // Dispatch on the runtime tags via lin_tagged_arith, which returns a
                    // freshly boxed numeric result (Float64 if either operand is a float).
                    let ptr_t = self.context.ptr_type(AddressSpace::default());
                    let i32_ty = self.context.i32_type();
                    let arith_fn = self.get_or_declare_fn("lin_tagged_arith",
                        ptr_t.fn_type(&[ptr_t.into(), ptr_t.into(), i32_ty.into()], false));
                    let rv_tagged = box_rhs(self, rv);
                    let op_code = match op {
                        BinOp::Add => 0, BinOp::Sub => 1, BinOp::Mul => 2,
                        BinOp::Div => 3, _ => 4, // Mod
                    };
                    let boxed = self.builder.call(
                        arith_fn,
                        &[lv.into(), rv_tagged.into(), i32_ty.const_int(op_code, false).into()],
                        "ir_tarith",
                    ).try_as_basic_value().unwrap_basic();
                    // lin_tagged_arith only READS its operands; reclaim the freshly boxed rhs
                    // OPERAND shell (distinct from the result box freed below). `lv` is the
                    // incoming union operand owned elsewhere — never freed here. This is the
                    // dominant RAPTOR query-phase leak: `acc = acc + stop` boxes a non-cached
                    // (large) operand every iteration that was previously never reclaimed.
                    self.free_fresh_operand_box(rv_tagged, rty);
                    // The helper hands back a freshly boxed (union) value. If the surrounding
                    // context wants a concrete scalar, unbox it and reclaim the box shell —
                    // the payload is a scalar (no inner heap), so freeing the 16-byte shell is
                    // safe and avoids leaking one box per arithmetic op.
                    return if Self::is_union_type(result_ty) {
                        boxed
                    } else {
                        let concrete = self.unbox_tagged_val_to_type(boxed, result_ty);
                        let free_fn = self.get_or_declare_fn(
                            "lin_tagged_free_box",
                            self.context.void_type().fn_type(&[ptr_t.into()], false));
                        self.builder.call(free_fn, &[boxed.into()], "");
                        concrete
                    };
                }
                BinOp::BAnd | BinOp::BOr | BinOp::BXor | BinOp::Shl | BinOp::Shr => {
                    // Bitwise/shift ops are integer-only (checker-enforced); a boxed union
                    // operand (e.g. a TypeVar reduce-lambda param) must be unboxed to the
                    // concrete integer type before the LLVM int op.
                    let lconc = self.unbox_tagged_val_to_type(lv, &Type::Int32);
                    let rconc = if rv.is_pointer_value() { self.unbox_tagged_val_to_type(rv, &Type::Int32) } else { rv };
                    let concrete = self.compile_binary_op_values(lconc, rconc, op, &Type::Int32, &Type::Int32, &Type::Int32);
                    // If the surrounding context expects a union/AnyVal value, re-box the
                    // concrete result (heap) so it can be stored/returned uniformly.
                    return if Self::is_union_type(result_ty) {
                        self.box_value(concrete, &Type::Int32)
                    } else {
                        concrete
                    };
                }
                _ => {}
            }
        }
        match op {
            BinOp::Add => self.compile_add(lv, rv, lty, lty, result_ty),
            BinOp::Sub => self.compile_arith_op(lv, rv, lty, "sub"),
            BinOp::Mul => self.compile_arith_op(lv, rv, lty, "mul"),
            BinOp::Div => self.compile_div(lv, rv, lty),
            BinOp::Mod => self.compile_mod(lv, rv, lty),
            BinOp::Eq => self.compile_eq(lv, rv, lty, rty, false),
            BinOp::NotEq => self.compile_eq(lv, rv, lty, rty, true),
            BinOp::Lt => self.compile_cmp(lv, rv, lty, IntPredicate::SLT, IntPredicate::ULT, FloatPredicate::OLT),
            BinOp::LtEq => self.compile_cmp(lv, rv, lty, IntPredicate::SLE, IntPredicate::ULE, FloatPredicate::OLE),
            BinOp::Gt => self.compile_cmp(lv, rv, lty, IntPredicate::SGT, IntPredicate::UGT, FloatPredicate::OGT),
            BinOp::GtEq => self.compile_cmp(lv, rv, lty, IntPredicate::SGE, IntPredicate::UGE, FloatPredicate::OGE),
            BinOp::And => self.builder.and(lv.into_int_value(), rv.into_int_value(), "ir_and").into(),
            BinOp::Or => self.builder.or(lv.into_int_value(), rv.into_int_value(), "ir_or").into(),
            // Bitwise integer operators (§27.2). Operands are integers (checker-enforced)
            // and widths have been reconciled above.
            BinOp::BAnd => self.builder.and(lv.into_int_value(), rv.into_int_value(), "ir_band").into(),
            BinOp::BOr => self.builder.or(lv.into_int_value(), rv.into_int_value(), "ir_bor").into(),
            BinOp::BXor => self.builder.xor(lv.into_int_value(), rv.into_int_value(), "ir_bxor").into(),
            BinOp::Shl => {
                let (l, r) = self.masked_shift_operands(lv, rv);
                self.builder.left_shift(l, r, "ir_shl").into()
            }
            // `>>` is arithmetic for signed types and logical for unsigned types.
            BinOp::Shr => {
                let sign_extend = lty.is_signed();
                let (l, r) = self.masked_shift_operands(lv, rv);
                self.builder.right_shift(l, r, sign_extend, "ir_shr").into()
            }
        }
    }

    /// Shift amounts wrap like Rust's `wrapping_shl`/`wrapping_shr` (#178): the amount is
    /// brought to the value's width (low bits preserved, so a negative amount is its unsigned
    /// reinterpretation) and masked with `bits - 1`, so LLVM never sees an oversized shift.
    fn masked_shift_operands(
        &mut self,
        lv: BasicValueEnum<'ctx>,
        rv: BasicValueEnum<'ctx>,
    ) -> (inkwell::values::IntValue<'ctx>, inkwell::values::IntValue<'ctx>) {
        let l = lv.into_int_value();
        let mut r = rv.into_int_value();
        let lt = l.get_type();
        let (lb, rb) = (lt.get_bit_width(), r.get_type().get_bit_width());
        if rb > lb {
            r = self.builder.int_truncate(r, lt, "sh_amt_t");
        } else if rb < lb {
            r = self.builder.int_z_extend_or_bit_cast(r, lt, "sh_amt_z");
        }
        let mask = lt.const_int((lb - 1) as u64, false);
        (l, self.builder.and(r, mask, "sh_amt"))
    }

}