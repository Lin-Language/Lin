//! The check and vectorised search put in front of a loop matched by `lin_ir::arg_extreme`.
//!
//! The search is emitted into the program's own module, so it is compiled for the same CPU as the
//! rest of the generated code; the runtime library is built for the baseline target.

use super::*;
use inkwell::intrinsics::Intrinsic;
use inkwell::values::{IntValue, VectorValue};
use inkwell::IntPredicate;
use lin_ir::arg_extreme::{ArgExtreme, Limit, Source};

/// Accumulators of the extreme pass over a long range, to run independent of each other's latency.
const WAYS: u32 = 4;
/// Elements compared per step. A shorter range is left to the loop itself, whose predicted branches
/// beat a search there.
const LANES: u32 = 16;

impl<'ctx> Codegen<'ctx> {
    /// Emit the length and bounds checks for the loop `spec` and, when they hold, the search. Returns the counter
    /// and best index to enter the loop with, as i64: the final ones after a search, otherwise `c0`
    /// and `b0`. `source` yields the value of an invariant other than a constant or a global.
    pub(super) fn emit_arg_extreme_guard(
        &mut self,
        spec: &ArgExtreme,
        c0: IntValue<'ctx>,
        b0: IntValue<'ctx>,
        source: &dyn Fn(&mut Self, &Source) -> BasicValueEnum<'ctx>,
        globals: &mut HashMap<usize, inkwell::values::GlobalValue<'ctx>>,
    ) -> (IntValue<'ctx>, IntValue<'ctx>) {
        let i64_ty = self.context.i64_type();
        let int_max = i64_ty.const_int(i32::MAX as u64, false);
        let c0 = self.arg_extreme_widen(c0);
        let b0 = self.arg_extreme_widen(b0);

        let mut load = |cg: &mut Self, s: &Source| -> BasicValueEnum<'ctx> {
            match s {
                Source::Const(c) => cg.context.i64_type().const_int(*c as u64, true).into(),
                Source::Global { slot, .. } if cg.static_arrays.slots.contains_key(slot) => {
                    cg.static_array_storage(*slot).0.into()
                }
                Source::Global { slot, ty, immutable } => {
                    let llvm_ty = cg.llvm_type(ty);
                    let debug = cg.debug;
                    let glob = *globals
                        .entry(*slot)
                        .or_insert_with(|| Self::add_module_global(&cg.module, llvm_ty, *slot, *immutable, debug));
                    cg.builder.load(llvm_ty, glob.as_pointer_value(), "arg_gv")
                }
                s => source(cg, s),
            }
        };

        let function = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let entry = self.builder.get_insert_block().unwrap();
        let search_b = self.context.append_basic_block(function, "arg_search");
        let join_b = self.context.append_basic_block(function, "arg_join");

        let array = load(self, &spec.array).into_pointer_value();
        let limit = match &spec.limit {
            Limit::Value(s) => {
                let v = load(self, s).into_int_value();
                self.arg_extreme_widen(v)
            }
            Limit::ArrayLength => self.arg_extreme_header(array, 8, i64_ty.into()).into_int_value(),
        };
        let base = match &spec.base {
            Some(s) => {
                let v = load(self, s).into_int_value();
                self.arg_extreme_widen(v)
            }
            None => i64_ty.const_zero(),
        };
        let end = self.builder.int_add(limit, i64_ty.const_int(spec.inclusive as u64, false), "arg_end");
        let first_idx = self.builder.int_add(base, c0, "arg_first");
        let end_idx = self.builder.int_add(base, end, "arg_end_idx");
        let remaining = self.builder.int_sub(end, c0, "arg_remaining");
        let checks = [
            self.builder.int_compare(IntPredicate::SLT, c0, end, "arg_nonempty"),
            self.builder.int_compare(IntPredicate::UGE, remaining, i64_ty.const_int(LANES as u64, false), "arg_long"),
            self.builder.int_compare(IntPredicate::SLE, end, int_max, "arg_end_fits"),
        ];
        let ok = checks.into_iter().reduce(|a, b| self.builder.and(a, b, "arg_ok")).unwrap();
        self.builder.conditional_branch(ok, search_b, join_b);

        self.builder.position_at_end(search_b);
        let search = self.arg_extreme_fn(&spec.elem, spec.max, spec.last);
        // A plain call: the search cannot unwind, and `join_b`'s phis name this block.
        let found = self
            .builder
            .build_call(search, &[array.into(), first_idx.into(), end_idx.into(), b0.into()], "arg_found")
            .unwrap()
            .try_as_basic_value()
            .unwrap_basic()
            .into_int_value();
        let hit = self.builder.int_compare(IntPredicate::SGE, found, i64_ty.const_zero(), "arg_hit");
        let counter_hit = self.builder.select(hit, end, c0, "arg_counter_hit").into_int_value();
        let best_hit = self.builder.select(hit, found, b0, "arg_best_hit").into_int_value();
        self.builder.unconditional_branch(join_b);

        self.builder.position_at_end(join_b);
        let counter = self.builder.phi(i64_ty, "arg_counter");
        let best = self.builder.phi(i64_ty, "arg_best");
        counter.add_incoming(&[(&c0, entry), (&counter_hit, search_b)]);
        best.add_incoming(&[(&b0, entry), (&best_hit, search_b)]);
        (counter.as_basic_value().into_int_value(), best.as_basic_value().into_int_value())
    }

    fn arg_extreme_header(
        &mut self,
        array: PointerValue<'ctx>,
        offset: u64,
        ty: inkwell::types::BasicTypeEnum<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        let offset = self.context.i64_type().const_int(offset, false);
        let p = unsafe { self.builder.gep(self.context.i8_type(), array, &[offset], "arg_hdr_p") };
        let v = self.builder.load(ty, p, "arg_hdr");
        self.tbaa_tag_hdr(v);
        v
    }

    fn arg_extreme_widen(&mut self, v: IntValue<'ctx>) -> IntValue<'ctx> {
        let i64_ty = self.context.i64_type();
        if v.get_type().get_bit_width() == 64 {
            v
        } else {
            self.builder.int_s_extend(v, i64_ty, "arg_wide")
        }
    }

    /// `i64 (ptr array, i64 start, i64 end, i64 best)`: the index the loop
    /// `for j in start..end { if a[j] R a[best] { best = j } }` ends with, or -1 when an index it
    /// would read is out of bounds. The caller guarantees `end - start >= LANES` (modulo 2^64).
    fn arg_extreme_fn(&mut self, elem: &Type, max: bool, last: bool) -> FunctionValue<'ctx> {
        let int_ty = self.llvm_type(elem).into_int_type();
        let signed = !elem.is_unsigned();
        let name = format!(
            "__lin_arg{}_{}_{}{}",
            if max { "max" } else { "min" },
            if last { "last" } else { "first" },
            if signed { "i" } else { "u" },
            int_ty.get_bit_width(),
        );
        if let Some(f) = self.module.get_function(&name) {
            return f;
        }
        use IntPredicate::*;
        let beats = match (max, last, signed) {
            (false, false, true) => SLT,
            (false, false, false) => ULT,
            (false, true, true) => SLE,
            (false, true, false) => ULE,
            (true, false, true) => SGT,
            (true, false, false) => UGT,
            (true, true, true) => SGE,
            (true, true, false) => UGE,
        };
        let extreme = match (max, signed) {
            (false, true) => "smin",
            (false, false) => "umin",
            (true, true) => "smax",
            (true, false) => "umax",
        };

        let saved = self.builder.get_insert_block();
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i1_ty = self.context.bool_type();
        let i16_ty = self.context.i16_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let vec_ty = int_ty.vec_type(LANES);
        let fn_ty = i64_ty.fn_type(&[ptr_ty.into(), i64_ty.into(), i64_ty.into(), i64_ty.into()], false);
        let f = self.module.add_function(&name, fn_ty, Some(inkwell::module::Linkage::Internal));
        // Kept out of line so the loop's function stays as small as it was for the inliner.
        self.add_fn_attrs(f, &["nounwind", "noinline"]);
        let array = f.get_nth_param(0).unwrap().into_pointer_value();
        let start = f.get_nth_param(1).unwrap().into_int_value();
        let end = f.get_nth_param(2).unwrap().into_int_value();
        let best = f.get_nth_param(3).unwrap().into_int_value();
        let intrinsic = |cg: &Self, name: &str, ty: inkwell::types::BasicTypeEnum<'ctx>| {
            Intrinsic::find(name)
                .and_then(|i| i.get_declaration(&cg.module, &[ty]))
                .unwrap_or_else(|| panic!("missing LLVM intrinsic {name}"))
        };
        let extreme_vec = intrinsic(self, &format!("llvm.{extreme}"), vec_ty.into());
        let reduce = intrinsic(self, &format!("llvm.vector.reduce.{extreme}"), vec_ty.into());
        let cttz = intrinsic(self, "llvm.cttz", i16_ty.into());
        let ctlz = intrinsic(self, "llvm.ctlz", i16_ty.into());

        let block = |cg: &Self, name: &str| cg.context.append_basic_block(f, name);
        let entry_b = block(self, "entry");
        let search_b = block(self, "search");
        let out_b = block(self, "out_of_bounds");
        let unrolled_b = block(self, "unrolled");
        let unrolled_head_b = block(self, "unrolled_head");
        let unrolled_body_b = block(self, "unrolled_body");
        let unrolled_done_b = block(self, "unrolled_done");
        let reduce_b = block(self, "reduce");
        let reduce_body_b = block(self, "reduce_body");
        let reduced_b = block(self, "reduced");
        let kept_b = block(self, "kept");
        let find_b = block(self, "find");
        let next_b = block(self, "next");
        let tail_b = block(self, "tail");
        let found_b = block(self, "found");

        self.builder.position_at_end(entry_b);
        let int_max = i64_ty.const_int(i32::MAX as u64, false);
        let len = self.arg_extreme_header(array, 8, i64_ty.into()).into_int_value();
        let len_small = self.builder.int_compare(ULT, len, int_max, "len_small");
        let bound = self.builder.select(len_small, len, int_max, "bound").into_int_value();
        let checks = [
            self.builder.int_compare(SGE, start, i64_ty.const_zero(), "start_ok"),
            self.builder.int_compare(SLT, start, end, "ordered"),
            self.builder.int_compare(SLE, end, bound, "end_ok"),
            self.builder.int_compare(ULT, best, bound, "best_ok"),
        ];
        let ok = checks.into_iter().reduce(|a, b| self.builder.and(a, b, "ok")).unwrap();
        self.builder.conditional_branch(ok, search_b, out_b);
        self.builder.position_at_end(out_b);
        self.builder.r#return(Some(&i64_ty.const_all_ones()));

        self.builder.position_at_end(search_b);
        let data = self.arg_extreme_header(array, 24, ptr_ty.into()).into_pointer_value();
        let elem_ptr = |cg: &Self, i: IntValue<'ctx>| unsafe { cg.builder.in_bounds_gep(int_ty, data, &[i], "p") };
        let load_elem = |cg: &Self, i: IntValue<'ctx>| {
            let v = cg.builder.load(int_ty, elem_ptr(cg, i), "v");
            cg.tbaa_tag_elem(v, elem);
            v.into_int_value()
        };
        let load_vec = |cg: &Self, i: IntValue<'ctx>| -> VectorValue<'ctx> {
            let v = cg.builder.load(vec_ty, elem_ptr(cg, i), "vv");
            v.as_instruction_value()
                .expect("a load is an instruction")
                .set_alignment(int_ty.get_bit_width() / 8)
                .expect("element alignment is a power of two");
            cg.tbaa_tag_elem(v, elem);
            v.into_vector_value()
        };
        let lanes = i64_ty.const_int(LANES as u64, false);

        // The extreme of the range. The last block overlaps the one before it, so there is no tail.
        let best_value = load_elem(self, best);
        let last_block = self.builder.int_sub(end, lanes, "last_block");
        let head = load_vec(self, start);
        let second = self.builder.int_add(start, lanes, "second");
        let stride = i64_ty.const_int((LANES * WAYS) as u64, false);
        let length = self.builder.int_sub(end, start, "length");
        let long = self.builder.int_compare(SGE, length, stride, "long");
        self.builder.conditional_branch(long, unrolled_b, reduce_b);

        let fold = |cg: &Self, a: VectorValue<'ctx>, b: VectorValue<'ctx>| {
            cg.builder
                .call(extreme_vec, &[a.into(), b.into()], "extreme")
                .try_as_basic_value()
                .unwrap_basic()
                .into_vector_value()
        };
        let way = |cg: &Self, from: IntValue<'ctx>, k: u32| {
            let at = cg.builder.int_add(from, i64_ty.const_int((LANES * k) as u64, false), "way");
            load_vec(cg, at)
        };
        self.builder.position_at_end(unrolled_b);
        let heads: Vec<VectorValue<'ctx>> = (1..WAYS).map(|k| way(self, start, k)).collect();
        let heads: Vec<VectorValue<'ctx>> = std::iter::once(head).chain(heads).collect();
        let after_heads = self.builder.int_add(start, stride, "after_heads");
        let last_stride = self.builder.int_sub(end, stride, "last_stride");
        self.builder.unconditional_branch(unrolled_head_b);
        self.builder.position_at_end(unrolled_head_b);
        let uj = self.builder.phi(i64_ty, "uj");
        let accs: Vec<_> = (0..WAYS).map(|_| self.builder.phi(vec_ty, "way_acc")).collect();
        let ujv = uj.as_basic_value().into_int_value();
        let whole = self.builder.int_compare(SLE, ujv, last_stride, "whole");
        self.builder.conditional_branch(whole, unrolled_body_b, unrolled_done_b);
        self.builder.position_at_end(unrolled_body_b);
        let uj_next = self.builder.int_add(ujv, stride, "uj_next");
        uj.add_incoming(&[(&after_heads, unrolled_b), (&uj_next, unrolled_body_b)]);
        for (k, (acc, head)) in accs.iter().zip(&heads).enumerate() {
            let chunk = way(self, ujv, k as u32);
            let next = fold(self, acc.as_basic_value().into_vector_value(), chunk);
            acc.add_incoming(&[(head, unrolled_b), (&next, unrolled_body_b)]);
        }
        self.builder.unconditional_branch(unrolled_head_b);
        self.builder.position_at_end(unrolled_done_b);
        let merged = accs
            .iter()
            .map(|a| a.as_basic_value().into_vector_value())
            .reduce(|a, b| fold(self, a, b))
            .expect("at least one accumulator");
        self.builder.unconditional_branch(reduce_b);

        self.builder.position_at_end(reduce_b);
        let j = self.builder.phi(i64_ty, "j");
        let acc = self.builder.phi(vec_ty, "acc");
        let jv = j.as_basic_value().into_int_value();
        let inside = self.builder.int_compare(SLT, jv, last_block, "inside");
        self.builder.conditional_branch(inside, reduce_body_b, reduced_b);
        self.builder.position_at_end(reduce_body_b);
        let chunk = load_vec(self, jv);
        let acc_next = self
            .builder
            .call(extreme_vec, &[acc.as_basic_value().into(), chunk.into()], "acc_next")
            .try_as_basic_value()
            .unwrap_basic();
        let j_next = self.builder.int_add(jv, lanes, "j_next");
        j.add_incoming(&[(&second, search_b), (&ujv, unrolled_done_b), (&j_next, reduce_body_b)]);
        acc.add_incoming(&[(&head, search_b), (&merged, unrolled_done_b), (&acc_next, reduce_body_b)]);
        self.builder.unconditional_branch(reduce_b);
        self.builder.position_at_end(reduced_b);
        let chunk = load_vec(self, last_block);
        let all = self
            .builder
            .call(extreme_vec, &[acc.as_basic_value().into(), chunk.into()], "all")
            .try_as_basic_value()
            .unwrap_basic();
        let target = self.builder.call(reduce, &[all.into()], "target").try_as_basic_value().unwrap_basic().into_int_value();
        let undef = vec_ty.get_undef();
        let one_lane = self.builder.build_insert_element(undef, target, i32_ty.const_zero(), "lane").unwrap();
        let splat = self.builder.build_shuffle_vector(one_lane, undef, i32_ty.vec_type(LANES).const_zero(), "splat").unwrap();
        let improves = self.builder.int_compare(beats, target, best_value, "improves");
        let from = if last { last_block } else { start };
        self.builder.conditional_branch(improves, find_b, kept_b);
        self.builder.position_at_end(kept_b);
        self.builder.r#return(Some(&best));

        // Its first (or last) occurrence, which exists. The overlapping block at the far end is a
        // separate exit so the loop's index advances by a constant, with no select in its chain.
        let matches = |cg: &Self, at: IntValue<'ctx>| {
            let chunk = load_vec(cg, at);
            let eq = cg.builder.build_int_compare(EQ, chunk, splat, "eq").unwrap();
            cg.builder.build_bit_cast(eq, i16_ty, "mask").unwrap().into_int_value()
        };
        self.builder.position_at_end(find_b);
        let j = self.builder.phi(i64_ty, "j");
        let jv = j.as_basic_value().into_int_value();
        let mask = matches(self, jv);
        let any = self.builder.int_compare(NE, mask, i16_ty.const_zero(), "any");
        self.builder.conditional_branch(any, found_b, next_b);
        self.builder.position_at_end(next_b);
        let (stepped, far, keep) = if last {
            (self.builder.int_sub(jv, lanes, "stepped"), start, SGT)
        } else {
            (self.builder.int_add(jv, lanes, "stepped"), last_block, SLT)
        };
        let within = self.builder.int_compare(keep, stepped, far, "within");
        j.add_incoming(&[(&from, reduced_b), (&stepped, next_b)]);
        self.builder.conditional_branch(within, find_b, tail_b);
        self.builder.position_at_end(tail_b);
        let tail_mask = matches(self, far);
        self.builder.unconditional_branch(found_b);

        self.builder.position_at_end(found_b);
        let found_at = self.builder.phi(i64_ty, "found_at");
        found_at.add_incoming(&[(&jv, find_b), (&far, tail_b)]);
        let found_mask = self.builder.phi(i16_ty, "found_mask");
        found_mask.add_incoming(&[(&mask, find_b), (&tail_mask, tail_b)]);
        let mask = found_mask.as_basic_value().into_int_value();
        let jv = found_at.as_basic_value().into_int_value();
        let zeros = self
            .builder
            .call(if last { ctlz } else { cttz }, &[mask.into(), i1_ty.const_int(1, false).into()], "zeros")
            .try_as_basic_value()
            .unwrap_basic()
            .into_int_value();
        let zeros = self.builder.int_z_extend(zeros, i64_ty, "zeros64");
        let lane = if last {
            self.builder.int_sub(i64_ty.const_int(LANES as u64 - 1, false), zeros, "lane")
        } else {
            zeros
        };
        let at = self.builder.int_add(jv, lane, "at");
        self.builder.r#return(Some(&at));

        if let Some(saved) = saved {
            self.builder.position_at_end(saved);
        }
        f
    }
}
