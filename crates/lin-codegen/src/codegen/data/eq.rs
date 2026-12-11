use super::super::builder_ext::BuilderExt;
use super::super::types::{FieldSlot, PtrSlot};
use super::super::Codegen;
use inkwell::values::{BasicValueEnum, FunctionValue, IntValue, PointerValue};
use inkwell::{AddressSpace, IntPredicate};
use lin_check::types::Type;

/// Recursion depth of a generated sum equality function before a non-tail child is compared
/// through the runtime (materialising) path. That path recurses natively without a bound of its
/// own, so a very deep tree that is not a linear chain of last children can still exhaust the stack.
const EQ_MAX_DEPTH: u64 = 64;

/// How one slot of a record or sum variant is compared by a generated equality function.
#[derive(Clone)]
pub(crate) enum EqKind {
    Int,
    Float,
    Str,
    Array,
    Map,
    Tagged,
    Record(indexmap::IndexMap<String, Type>),
    NullableRecord(indexmap::IndexMap<String, Type>),
    Sum(Type),
    NullableSum(Type),
    SelfChild { nullable: bool },
}

/// The enclosing generated sum equality function: its sum type, itself, and the current depth.
type SumEqCtx<'ctx> = Option<(Type, FunctionValue<'ctx>, IntValue<'ctx>)>;

impl<'ctx> Codegen<'ctx> {
    fn eq_kind(fty: &Type, self_name: Option<&str>) -> Option<EqKind> {
        if let Some(n) = self_name {
            if Self::is_sum_recursive_child(fty, n) {
                return Some(EqKind::SelfChild { nullable: Self::is_sum_nullable_child(fty, n) });
            }
        }
        match Self::field_slot(fty) {
            FieldSlot::Scalar => {
                if fty.is_float() {
                    Some(EqKind::Float)
                } else if (matches!(fty, Type::Bool) || fty.is_integer()) && !fty.is_pure_int_lit_union() {
                    Some(EqKind::Int)
                } else {
                    None
                }
            }
            FieldSlot::Ptr(PtrSlot::Str) => Some(EqKind::Str),
            FieldSlot::Ptr(PtrSlot::Array) => Some(EqKind::Array),
            FieldSlot::Ptr(PtrSlot::Map) => Some(EqKind::Map),
            FieldSlot::Ptr(PtrSlot::Sealed) => {
                if let Some(f) = Self::sealed_fields(fty) {
                    Some(EqKind::Record(f.clone()))
                } else {
                    Self::nullable_sealed_record_type(fty).map(|f| EqKind::NullableRecord(f.clone()))
                }
            }
            FieldSlot::Ptr(PtrSlot::SumNode) => {
                if Self::is_sum_type(fty) {
                    Some(EqKind::Sum(fty.clone()))
                } else {
                    Self::nullable_sum_type(fty).map(EqKind::NullableSum)
                }
            }
            FieldSlot::Tagged => Some(EqKind::Tagged),
        }
    }

    fn eq_kind_supported(kind: &EqKind) -> bool {
        match kind {
            EqKind::Record(f) | EqKind::NullableRecord(f) => Self::record_eq_supported(f),
            EqKind::Sum(t) | EqKind::NullableSum(t) => Self::sum_eq_supported(t),
            _ => true,
        }
    }

    /// True when every slot of the record `fields` can be compared by a generated function.
    pub(crate) fn record_eq_supported(fields: &indexmap::IndexMap<String, Type>) -> bool {
        fields.values().all(|fty| {
            Self::eq_kind(fty, None).is_some_and(|k| Self::eq_kind_supported(&k))
        })
    }

    /// True when every payload slot of every variant of `sum_ty` can be compared by a generated function.
    pub(crate) fn sum_eq_supported(sum_ty: &Type) -> bool {
        let canon = Type::sum_canon(sum_ty);
        let sum_ty = &canon;
        let Some(disc_key) = Self::sum_type_discriminant(sum_ty) else { return false };
        let self_name = Self::sum_recursive_self_name(sum_ty);
        let Type::Union(variants) = sum_ty else { return false };
        variants.iter().all(|v| match v {
            Type::Object { fields, .. } => Self::sumnode_variant_payload_fields(fields, &disc_key)
                .values()
                .all(|fty| {
                    Self::eq_kind(fty, self_name.as_deref())
                        .is_some_and(|k| Self::eq_kind_supported(&k))
                }),
            _ => false,
        })
    }

    /// The generated equality function memoised under `key`, if any.
    fn eq_fn_lookup(&self, key: &str) -> Option<FunctionValue<'ctx>> {
        self.eq_fns.borrow().get(key).copied()
    }

    /// Declare an internal equality function named `<prefix>_<n>` and memoise it under `key`.
    fn eq_fn_declare(&self, prefix: &str, key: String, fn_ty: inkwell::types::FunctionType<'ctx>) -> FunctionValue<'ctx> {
        let n = self.eq_fns.borrow().len();
        let func = self.module.add_function(&format!("{prefix}_{n}"), fn_ty, Some(inkwell::module::Linkage::Internal));
        self.eq_fns.borrow_mut().insert(key, func);
        func
    }

    fn emit_is_null(&mut self, p: BasicValueEnum<'ctx>) -> IntValue<'ctx> {
        let i64_ty = self.context.i64_type();
        let pi = self.builder.ptr_to_int(p.into_pointer_value(), i64_ty, "eq_p2i");
        self.builder.int_compare(IntPredicate::EQ, pi, i64_ty.const_zero(), "eq_isnull")
    }

    /// Equality of two nullable pointers: both null is equal, exactly one null is unequal, otherwise
    /// `body` compares the pointees.
    fn emit_nullable_pair(
        &mut self,
        f: FunctionValue<'ctx>,
        a: BasicValueEnum<'ctx>,
        b: BasicValueEnum<'ctx>,
        body: impl FnOnce(&mut Self) -> IntValue<'ctx>,
    ) -> IntValue<'ctx> {
        let an = self.emit_is_null(a);
        let bn = self.emit_is_null(b);
        let both = self.builder.and(an, bn, "eq_bothnull");
        let either = self.builder.or(an, bn, "eq_eithernull");
        let entry_bb = self.builder.get_insert_block().unwrap();
        let body_bb = self.context.append_basic_block(f, "eq_nn");
        let join_bb = self.context.append_basic_block(f, "eq_nnjoin");
        self.builder.conditional_branch(either, join_bb, body_bb);
        self.builder.position_at_end(body_bb);
        let r = body(self);
        let body_end = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(join_bb);
        self.builder.position_at_end(join_bb);
        let phi = self.builder.phi(self.context.bool_type(), "eq_nnres");
        phi.add_incoming(&[(&both, entry_bb), (&r, body_end)]);
        phi.as_basic_value().into_int_value()
    }

    pub(crate) fn emit_u8_call_is_true(&mut self, callee: FunctionValue<'ctx>, a: BasicValueEnum<'ctx>, b: BasicValueEnum<'ctx>, name: &str) -> IntValue<'ctx> {
        let r = self.builder.call(callee, &[a.into(), b.into()], name).try_as_basic_value().unwrap_basic().into_int_value();
        self.builder.int_compare(IntPredicate::NE, r, r.get_type().const_zero(), "eq_u8nz")
    }

    /// Compare the remaining subtree of two sum nodes through the runtime path (materialise both,
    /// structural map compare, release), used at the depth bound.
    fn emit_sum_eq_materialized(&mut self, sum_ty: &Type, a: BasicValueEnum<'ctx>, b: BasicValueEnum<'ctx>) -> IntValue<'ctx> {
        let mat = self.get_or_build_sumnode_materializer(sum_ty, false);
        let ma = self.builder.call(mat, &[a.into()], "eq_mat_a").try_as_basic_value().unwrap_basic();
        let mb = self.builder.call(mat, &[b.into()], "eq_mat_b").try_as_basic_value().unwrap_basic();
        let eq = self.emit_u8_call_is_true(self.rt.map_eq, ma, mb, "eq_mat_eq");
        self.builder.call(self.rt.map_release, &[ma.into()], "");
        self.builder.call(self.rt.map_release, &[mb.into()], "");
        eq
    }

    fn emit_kind_eq(
        &mut self,
        f: FunctionValue<'ctx>,
        kind: &EqKind,
        a: BasicValueEnum<'ctx>,
        b: BasicValueEnum<'ctx>,
        ctx: &SumEqCtx<'ctx>,
    ) -> IntValue<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        match kind {
            EqKind::Int => self.builder.int_compare(IntPredicate::EQ, a.into_int_value(), b.into_int_value(), "eq_i"),
            EqKind::Float => self.builder.float_compare(inkwell::FloatPredicate::OEQ, a.into_float_value(), b.into_float_value(), "eq_f"),
            EqKind::Str => self.builder.call(self.rt.string_eq, &[a.into(), b.into()], "eq_s").try_as_basic_value().unwrap_basic().into_int_value(),
            EqKind::Array => {
                let ef = self.get_or_declare_fn("lin_array_eq", i8_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                self.emit_u8_call_is_true(ef, a, b, "eq_arr")
            }
            EqKind::Map => self.emit_u8_call_is_true(self.rt.map_eq, a, b, "eq_map"),
            EqKind::Tagged => {
                let ef = self.get_or_declare_fn("lin_tagged_eq", i8_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                self.emit_u8_call_is_true(ef, a, b, "eq_tag")
            }
            EqKind::Record(fields) => {
                let ef = self.get_or_build_record_eq(fields);
                self.builder.call(ef, &[a.into(), b.into()], "eq_rec").try_as_basic_value().unwrap_basic().into_int_value()
            }
            EqKind::NullableRecord(fields) => {
                let fields = fields.clone();
                self.emit_nullable_pair(f, a, b, |s| {
                    let ef = s.get_or_build_record_eq(&fields);
                    s.builder.call(ef, &[a.into(), b.into()], "eq_nrec").try_as_basic_value().unwrap_basic().into_int_value()
                })
            }
            EqKind::Sum(t) => self.emit_sum_eq_call(t, a, b),
            EqKind::NullableSum(t) => {
                let t = t.clone();
                self.emit_nullable_pair(f, a, b, |s| s.emit_sum_eq_call(&t, a, b))
            }
            EqKind::SelfChild { nullable } => {
                let (sum_ty, self_fn, depth) = ctx.clone().expect("self-child equality outside a sum function");
                let i32_ty = self.context.i32_type();
                let body = move |s: &mut Self| -> IntValue<'ctx> {
                    let rec_bb = s.context.append_basic_block(f, "eq_rec");
                    let deep_bb = s.context.append_basic_block(f, "eq_deep");
                    let join_bb = s.context.append_basic_block(f, "eq_cjoin");
                    let below = s.builder.int_compare(IntPredicate::ULT, depth, i32_ty.const_int(EQ_MAX_DEPTH, false), "eq_below");
                    s.builder.conditional_branch(below, rec_bb, deep_bb);
                    s.builder.position_at_end(rec_bb);
                    let next = s.builder.int_add(depth, i32_ty.const_int(1, false), "eq_depth1");
                    let r1 = s.builder.call(self_fn, &[a.into(), b.into(), next.into()], "eq_child").try_as_basic_value().unwrap_basic().into_int_value();
                    let rec_end = s.builder.get_insert_block().unwrap();
                    s.builder.unconditional_branch(join_bb);
                    s.builder.position_at_end(deep_bb);
                    let r2 = s.emit_sum_eq_materialized(&sum_ty, a, b);
                    let deep_end = s.builder.get_insert_block().unwrap();
                    s.builder.unconditional_branch(join_bb);
                    s.builder.position_at_end(join_bb);
                    let phi = s.builder.phi(s.context.bool_type(), "eq_cres");
                    phi.add_incoming(&[(&r1, rec_end), (&r2, deep_end)]);
                    phi.as_basic_value().into_int_value()
                };
                if *nullable { self.emit_nullable_pair(f, a, b, body) } else { body(self) }
            }
        }
    }

    /// `a == b` for two `*SumNode` of sum type `sum_ty` through the generated equality function.
    pub(crate) fn emit_sum_eq_call(&mut self, sum_ty: &Type, a: BasicValueEnum<'ctx>, b: BasicValueEnum<'ctx>) -> IntValue<'ctx> {
        let ef = self.get_or_build_sum_eq(sum_ty);
        let zero = self.context.i32_type().const_zero();
        self.builder.call(ef, &[a.into(), b.into(), zero.into()], "eq_sum").try_as_basic_value().unwrap_basic().into_int_value()
    }

    /// `a == b` for two nullable `*SumNode` (null-aware) of sum type `sum_ty`.
    pub(crate) fn emit_nullable_sum_eq_call(&mut self, sum_ty: &Type, a: BasicValueEnum<'ctx>, b: BasicValueEnum<'ctx>) -> IntValue<'ctx> {
        let f = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let t = sum_ty.clone();
        self.emit_nullable_pair(f, a, b, |s| s.emit_sum_eq_call(&t, a, b))
    }

    /// Build (and memoize) `__eq_<layout>(a: ptr, b: ptr) -> i1`, field-wise equality of two packed
    /// records of the SAME layout. Scalar slots are compared first so a mismatch exits early.
    pub(crate) fn get_or_build_record_eq(&mut self, fields: &indexmap::IndexMap<String, Type>) -> FunctionValue<'ctx> {
        let key = format!("rec:{:?}", fields);
        if let Some(f) = self.eq_fn_lookup(&key) {
            return f;
        }
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let bool_ty = self.context.bool_type();
        let i64_ty = self.context.i64_type();
        let i8_ty = self.context.i8_type();
        let saved_block = self.builder.get_insert_block();
        let saved_dbg = self.enter_helper_fn_dbg();
        let func = self.eq_fn_declare("__eq", key, bool_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        let entry = self.context.append_basic_block(func, "entry");
        let fail_bb = self.context.append_basic_block(func, "fail");
        self.builder.position_at_end(fail_bb);
        self.builder.r#return(Some(&bool_ty.const_zero()));
        self.builder.position_at_end(entry);
        let a: BasicValueEnum<'ctx> = func.get_nth_param(0).unwrap();
        let b: BasicValueEnum<'ctx> = func.get_nth_param(1).unwrap();
        let mut order: Vec<(&String, &Type, EqKind)> = fields
            .iter()
            .map(|(k, t)| (k, t, Self::eq_kind(t, None).expect("unsupported record equality slot")))
            .collect();
        order.sort_by_key(|(_, _, kind)| !matches!(kind, EqKind::Int | EqKind::Float));
        for (k, fty, kind) in order {
            let (offset, _) = Self::sealed_field_layout(fields, k);
            let (av, bv): (BasicValueEnum<'ctx>, BasicValueEnum<'ctx>) = match kind {
                EqKind::Int | EqKind::Float => (
                    self.sealed_field_get(a, k, fields, fty),
                    self.sealed_field_get(b, k, fields, fty),
                ),
                EqKind::Tagged => {
                    let off = i64_ty.const_int(offset, false);
                    let pa = unsafe { self.builder.gep(i8_ty, a.into_pointer_value(), &[off], "eq_slot_a") };
                    let pb = unsafe { self.builder.gep(i8_ty, b.into_pointer_value(), &[off], "eq_slot_b") };
                    (pa.into(), pb.into())
                }
                _ => {
                    let off = i64_ty.const_int(offset, false);
                    let pa = unsafe { self.builder.gep(i8_ty, a.into_pointer_value(), &[off], "eq_pslot_a") };
                    let pb = unsafe { self.builder.gep(i8_ty, b.into_pointer_value(), &[off], "eq_pslot_b") };
                    (self.builder.load(ptr_ty, pa, "eq_pa"), self.builder.load(ptr_ty, pb, "eq_pb"))
                }
            };
            let eq = self.emit_kind_eq(func, &kind, av, bv, &None);
            let next_bb = self.context.append_basic_block(func, "next");
            self.builder.conditional_branch(eq, next_bb, fail_bb);
            self.builder.position_at_end(next_bb);
        }
        self.builder.r#return(Some(&bool_ty.const_int(1, false)));
        if let Some(blk) = saved_block {
            self.builder.position_at_end(blk);
        }
        self.leave_helper_fn_dbg(saved_dbg);
        func
    }

    /// Build (and memoize) `__eqS_<layout>(a: ptr, b: ptr, depth: i32) -> i1`, structural equality of
    /// two `*SumNode` of sum type `sum_ty`: the tags must match, then the matching variant's payload
    /// slots are compared. A self-recursive child recurses to `EQ_MAX_DEPTH`, then the remainder is
    /// compared through the materialising runtime path.
    pub(crate) fn get_or_build_sum_eq(&mut self, sum_ty: &Type) -> FunctionValue<'ctx> {
        let canon = Type::sum_canon(sum_ty);
        let sum_ty = &canon;
        let key = format!("sum:{:?}", sum_ty.erase_lambda_sets());
        if let Some(f) = self.eq_fn_lookup(&key) {
            return f;
        }
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let bool_ty = self.context.bool_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let i8_ty = self.context.i8_type();
        let disc_key = Self::sum_type_discriminant(sum_ty).expect("sum equality: not a sum type");
        let self_name = Self::sum_recursive_self_name(sum_ty);
        let variants = match sum_ty {
            Type::Union(vs) => vs.clone(),
            _ => unreachable!(),
        };
        let saved_block = self.builder.get_insert_block();
        let saved_dbg = self.enter_helper_fn_dbg();
        let func = self.eq_fn_declare("__eqS", key, bool_ty.fn_type(&[ptr_ty.into(), ptr_ty.into(), i32_ty.into()], false));
        let entry = self.context.append_basic_block(func, "entry");
        let fail_bb = self.context.append_basic_block(func, "fail");
        self.builder.position_at_end(fail_bb);
        self.builder.r#return(Some(&bool_ty.const_zero()));
        let head_bb = self.context.append_basic_block(func, "head");
        self.builder.position_at_end(entry);
        self.builder.unconditional_branch(head_bb);
        self.builder.position_at_end(head_bb);
        let a_phi = self.builder.phi(ptr_ty, "eq_a");
        let b_phi = self.builder.phi(ptr_ty, "eq_b");
        a_phi.add_incoming(&[(&func.get_nth_param(0).unwrap().into_pointer_value(), entry)]);
        b_phi.add_incoming(&[(&func.get_nth_param(1).unwrap().into_pointer_value(), entry)]);
        let a: BasicValueEnum<'ctx> = a_phi.as_basic_value();
        let b: BasicValueEnum<'ctx> = b_phi.as_basic_value();
        let depth = func.get_nth_param(2).unwrap().into_int_value();
        let ctx: SumEqCtx<'ctx> = Some((sum_ty.clone(), func, depth));
        let ta = self.sumnode_tag_load(a);
        let tb = self.sumnode_tag_load(b);
        let tags_eq = self.builder.int_compare(IntPredicate::EQ, ta, tb, "eq_tags");
        let dispatch_bb = self.context.append_basic_block(func, "dispatch");
        self.builder.conditional_branch(tags_eq, dispatch_bb, fail_bb);
        self.builder.position_at_end(dispatch_bb);
        let mut bodies: Vec<(u64, indexmap::IndexMap<String, Type>, inkwell::basic_block::BasicBlock<'ctx>)> = Vec::new();
        for (i, v) in variants.iter().enumerate() {
            if let Type::Object { fields, .. } = v {
                if !matches!(fields.get(&disc_key), Some(Type::StrLit(_))) {
                    continue;
                }
                let payload = Self::sumnode_variant_payload_fields(fields, &disc_key);
                bodies.push((i as u64, payload, self.context.append_basic_block(func, "variant")));
            }
        }
        let cases: Vec<(IntValue<'ctx>, inkwell::basic_block::BasicBlock<'ctx>)> =
            bodies.iter().map(|(i, _, bb)| (i32_ty.const_int(*i, false), *bb)).collect();
        self.builder.switch(ta, fail_bb, &cases);
        for (_, payload, bb) in &bodies {
            self.builder.position_at_end(*bb);
            let mut order: Vec<(&String, &Type, EqKind)> = payload
                .iter()
                .map(|(k, t)| (k, t, Self::eq_kind(t, self_name.as_deref()).expect("unsupported sum equality slot")))
                .collect();
            order.sort_by_key(|(_, _, kind)| match kind {
                EqKind::Int | EqKind::Float => 0,
                EqKind::SelfChild { .. } => 2,
                _ => 1,
            });
            let last = order.len().saturating_sub(1);
            let mut ends_in_tail_call = false;
            for (idx, (k, fty, kind)) in order.into_iter().enumerate() {
                let (av, bv): (BasicValueEnum<'ctx>, BasicValueEnum<'ctx>) = match kind {
                    EqKind::Int | EqKind::Float => (
                        self.sumnode_field_get(a, k, payload, fty),
                        self.sumnode_field_get(b, k, payload, fty),
                    ),
                    EqKind::Tagged => {
                        let off = i64_ty.const_int(Self::sumnode_field_offset(payload, k), false);
                        let pa = unsafe { self.builder.gep(i8_ty, a.into_pointer_value(), &[off], "eq_tslot_a") };
                        let pb = unsafe { self.builder.gep(i8_ty, b.into_pointer_value(), &[off], "eq_tslot_b") };
                        (pa.into(), pb.into())
                    }
                    _ => {
                        let off = i64_ty.const_int(Self::sumnode_field_offset(payload, k), false);
                        let pa = unsafe { self.builder.gep(i8_ty, a.into_pointer_value(), &[off], "eq_sslot_a") };
                        let pb = unsafe { self.builder.gep(i8_ty, b.into_pointer_value(), &[off], "eq_sslot_b") };
                        (self.builder.load(ptr_ty, pa, "eq_sa"), self.builder.load(ptr_ty, pb, "eq_sb"))
                    }
                };
                if let (true, EqKind::SelfChild { nullable }) = (idx == last, &kind) {
                    // The last self-child of a variant is compared by jumping back to the entry
                    // with the children as the new operands, so a linear chain runs in constant
                    // stack at any optimisation level.
                    let call_bb = self.context.append_basic_block(func, "tail");
                    if *nullable {
                        let an = self.emit_is_null(av);
                        let bn = self.emit_is_null(bv);
                        let both = self.builder.and(an, bn, "eq_tbothnull");
                        let either = self.builder.or(an, bn, "eq_teithernull");
                        let either_bb = self.context.append_basic_block(func, "tail_null");
                        self.builder.conditional_branch(either, either_bb, call_bb);
                        self.builder.position_at_end(either_bb);
                        self.builder.r#return(Some(&both));
                    } else {
                        self.builder.unconditional_branch(call_bb);
                    }
                    self.builder.position_at_end(call_bb);
                    a_phi.add_incoming(&[(&av.into_pointer_value(), call_bb)]);
                    b_phi.add_incoming(&[(&bv.into_pointer_value(), call_bb)]);
                    self.builder.unconditional_branch(head_bb);
                    ends_in_tail_call = true;
                    continue;
                }
                let eq = self.emit_kind_eq(func, &kind, av, bv, &ctx);
                let next_bb = self.context.append_basic_block(func, "next");
                self.builder.conditional_branch(eq, next_bb, fail_bb);
                self.builder.position_at_end(next_bb);
            }
            if !ends_in_tail_call {
                self.builder.r#return(Some(&bool_ty.const_int(1, false)));
            }
        }
        if let Some(blk) = saved_block {
            self.builder.position_at_end(blk);
        }
        self.leave_helper_fn_dbg(saved_dbg);
        func
    }

    /// Build (and memoize) `__eqA_<layout>(a: ptr, b: ptr) -> i1`, equality of two arrays of the packed
    /// record `fields`. A pointer-backed (0xFD) pair is compared element by element with the record
    /// equality function; any other representation (e.g. a frozen inline 0xFE array) is compared by
    /// `lin_array_eq`, which has the same identity and length rules.
    pub(crate) fn get_or_build_record_array_eq(&mut self, fields: &indexmap::IndexMap<String, Type>) -> FunctionValue<'ctx> {
        let key = format!("arr:{:?}", fields);
        if let Some(f) = self.eq_fn_lookup(&key) {
            return f;
        }
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let bool_ty = self.context.bool_type();
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let rec_eq = self.get_or_build_record_eq(fields);
        let saved_block = self.builder.get_insert_block();
        let saved_dbg = self.enter_helper_fn_dbg();
        let func = self.eq_fn_declare("__eqA", key, bool_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        let entry = self.context.append_basic_block(func, "entry");
        let true_bb = self.context.append_basic_block(func, "true");
        let false_bb = self.context.append_basic_block(func, "false");
        let nonnull_bb = self.context.append_basic_block(func, "nonnull");
        let tags_bb = self.context.append_basic_block(func, "tags");
        let slow_bb = self.context.append_basic_block(func, "slow");
        let fast_bb = self.context.append_basic_block(func, "fast");
        let loop_bb = self.context.append_basic_block(func, "loop");
        let body_bb = self.context.append_basic_block(func, "body");
        let step_bb = self.context.append_basic_block(func, "step");
        self.builder.position_at_end(true_bb);
        self.builder.r#return(Some(&bool_ty.const_int(1, false)));
        self.builder.position_at_end(false_bb);
        self.builder.r#return(Some(&bool_ty.const_zero()));
        self.builder.position_at_end(entry);
        let a: BasicValueEnum<'ctx> = func.get_nth_param(0).unwrap();
        let b: BasicValueEnum<'ctx> = func.get_nth_param(1).unwrap();
        let (ap, bp) = (a.into_pointer_value(), b.into_pointer_value());
        let ai = self.builder.ptr_to_int(ap, i64_ty, "eqa_ai");
        let bi = self.builder.ptr_to_int(bp, i64_ty, "eqa_bi");
        let same = self.builder.int_compare(IntPredicate::EQ, ai, bi, "eqa_same");
        self.builder.conditional_branch(same, true_bb, nonnull_bb);
        self.builder.position_at_end(nonnull_bb);
        let an = self.emit_is_null(a);
        let bn = self.emit_is_null(b);
        let either = self.builder.or(an, bn, "eqa_null");
        self.builder.conditional_branch(either, false_bb, tags_bb);
        self.builder.position_at_end(tags_bb);
        let off = |s: &Self, n: u64| s.context.i64_type().const_int(n, false);
        let ta_p = unsafe { self.builder.gep(i8_ty, ap, &[off(self, 4)], "eqa_tap") };
        let tb_p = unsafe { self.builder.gep(i8_ty, bp, &[off(self, 4)], "eqa_tbp") };
        let ta = self.builder.load(i8_ty, ta_p, "eqa_ta").into_int_value();
        let tb = self.builder.load(i8_ty, tb_p, "eqa_tb").into_int_value();
        let fd = i8_ty.const_int(0xFD, false);
        let a_fd = self.builder.int_compare(IntPredicate::EQ, ta, fd, "eqa_afd");
        let b_fd = self.builder.int_compare(IntPredicate::EQ, tb, fd, "eqa_bfd");
        let both_fd = self.builder.and(a_fd, b_fd, "eqa_bothfd");
        self.builder.conditional_branch(both_fd, fast_bb, slow_bb);
        self.builder.position_at_end(slow_bb);
        let ef = self.get_or_declare_fn("lin_array_eq", i8_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        let slow = self.emit_u8_call_is_true(ef, a, b, "eqa_slow");
        self.builder.r#return(Some(&slow));
        self.builder.position_at_end(fast_bb);
        let la_p = unsafe { self.builder.gep(i8_ty, ap, &[off(self, 8)], "eqa_lap") };
        let lb_p = unsafe { self.builder.gep(i8_ty, bp, &[off(self, 8)], "eqa_lbp") };
        let la = self.builder.load(i64_ty, la_p, "eqa_la").into_int_value();
        let lb = self.builder.load(i64_ty, lb_p, "eqa_lb").into_int_value();
        let da_p = unsafe { self.builder.gep(i8_ty, ap, &[off(self, 24)], "eqa_dap") };
        let db_p = unsafe { self.builder.gep(i8_ty, bp, &[off(self, 24)], "eqa_dbp") };
        let da = self.builder.load(ptr_ty, da_p, "eqa_da").into_pointer_value();
        let db = self.builder.load(ptr_ty, db_p, "eqa_db").into_pointer_value();
        let len_eq = self.builder.int_compare(IntPredicate::EQ, la, lb, "eqa_leneq");
        self.builder.conditional_branch(len_eq, loop_bb, false_bb);
        self.builder.position_at_end(loop_bb);
        let i = self.builder.phi(i64_ty, "eqa_i");
        i.add_incoming(&[(&i64_ty.const_zero(), fast_bb)]);
        let iv = i.as_basic_value().into_int_value();
        let more = self.builder.int_compare(IntPredicate::ULT, iv, la, "eqa_more");
        self.builder.conditional_branch(more, body_bb, true_bb);
        self.builder.position_at_end(body_bb);
        let ea_p = unsafe { self.builder.gep(ptr_ty, da, &[iv], "eqa_eap") };
        let eb_p = unsafe { self.builder.gep(ptr_ty, db, &[iv], "eqa_ebp") };
        let ea = self.builder.load(ptr_ty, ea_p, "eqa_ea");
        let eb = self.builder.load(ptr_ty, eb_p, "eqa_eb");
        let eq = self.builder.call(rec_eq, &[ea.into(), eb.into()], "eqa_elem").try_as_basic_value().unwrap_basic().into_int_value();
        self.builder.conditional_branch(eq, step_bb, false_bb);
        self.builder.position_at_end(step_bb);
        let next = self.builder.int_add(iv, i64_ty.const_int(1, false), "eqa_next");
        i.add_incoming(&[(&next, step_bb)]);
        self.builder.unconditional_branch(loop_bb);
        if let Some(blk) = saved_block {
            self.builder.position_at_end(blk);
        }
        self.leave_helper_fn_dbg(saved_dbg);
        func
    }
}
