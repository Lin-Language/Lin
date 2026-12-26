//! `std/math` functions emitted as LLVM operations in place of runtime calls, so that they cost no
//! call and vectorise. Each gives the runtime function's answer, or raises its error, for every
//! argument.

use inkwell::intrinsics::Intrinsic;
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum, FloatValue};
use inkwell::FloatPredicate;

use super::builder_ext::BuilderExt;
use super::Codegen;

/// The operation that replaces the runtime function `name` of `arity` `Float64` arguments: an LLVM
/// intrinsic, or the name of one `emit_float_op` builds itself.
pub(crate) fn float_op(name: &str, arity: usize) -> Option<&'static str> {
    let (op, takes) = match name {
        "lin_math_sqrt" => ("llvm.sqrt.f64", 1),
        "lin_math_abs_f64" => ("llvm.fabs.f64", 1),
        "lin_math_floor" => ("llvm.floor.f64", 1),
        "lin_math_ceil" => ("llvm.ceil.f64", 1),
        "lin_math_trunc" => ("llvm.trunc.f64", 1),
        // Halves go away from zero, as `f64::round` does.
        "lin_math_round" => ("llvm.round.f64", 1),
        // `f64::min` and `f64::max`: a NaN argument loses to the other.
        "lin_math_min_f64" => ("llvm.minnum.f64", 2),
        "lin_math_max_f64" => ("llvm.maxnum.f64", 2),
        "lin_math_clamp" => ("clamp", 3),
        "lin_math_sign" => ("sign", 1),
        "lin_math_is_nan" => ("is_nan", 1),
        "lin_math_is_finite" => ("is_finite", 1),
        _ => return None,
    };
    (takes == arity).then_some(op)
}

impl<'ctx> Codegen<'ctx> {
    pub(crate) fn emit_float_op(&mut self, op: &str, args: &[BasicValueEnum<'ctx>]) -> BasicValueEnum<'ctx> {
        // Which zero `f64::min` picks of `-0.0` and `0.0` is the target's: x86-64 takes the second
        // argument, where `llvm.minnum` may take either.
        if cfg!(target_arch = "x86_64") && matches!(op, "llvm.minnum.f64" | "llvm.maxnum.f64") {
            return self.emit_second_on_ties(op == "llvm.minnum.f64", args[0].into_float_value(), args[1].into_float_value());
        }
        let x = args[0].into_float_value();
        let f64_ty = self.context.f64_type();
        match op {
            "clamp" => return self.emit_clamp(x, args[1].into_float_value(), args[2].into_float_value()),
            "sign" => {
                let i64_ty = self.context.i64_type();
                let above = self.builder.float_compare(FloatPredicate::OGT, x, f64_ty.const_zero(), "above");
                let below = self.builder.float_compare(FloatPredicate::OLT, x, f64_ty.const_zero(), "below");
                let positive = self.builder.select(above, i64_ty.const_int(1, false), i64_ty.const_zero(), "positive").into_int_value();
                return self.builder.select(below, i64_ty.const_all_ones(), positive, "sign");
            }
            "is_nan" => return self.builder.float_compare(FloatPredicate::UNO, x, x, "is_nan").into(),
            "is_finite" => {
                let magnitude = self.emit_float_op("llvm.fabs.f64", args).into_float_value();
                let infinity = f64_ty.const_float(f64::INFINITY);
                return self.builder.float_compare(FloatPredicate::OLT, magnitude, infinity, "is_finite").into();
            }
            _ => {}
        }
        let types = [f64_ty.into()];
        let declaration = Intrinsic::find(op)
            .and_then(|i| i.get_declaration(&self.module, &types))
            .expect("a float intrinsic is declarable");
        let args: Vec<BasicMetadataValueEnum<'ctx>> = args.iter().map(|a| (*a).into()).collect();
        self.builder.call(declaration, &args, "math_op").try_as_basic_value().unwrap_basic()
    }

    /// `f64::clamp`, with `lin_math_clamp` called only to raise its error for bounds it refuses.
    fn emit_clamp(&mut self, x: FloatValue<'ctx>, lo: FloatValue<'ctx>, hi: FloatValue<'ctx>) -> BasicValueEnum<'ctx> {
        let function = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let fault = self.context.append_basic_block(function, "clamp_bounds");
        let go_on = self.context.append_basic_block(function, "clamp_ok");
        // Unordered or greater: also true for a NaN bound.
        let refused = self.builder.float_compare(FloatPredicate::UGT, lo, hi, "refused");
        self.builder.conditional_branch(refused, fault, go_on);
        self.builder.position_at_end(fault);
        let f64_ty = self.context.f64_type();
        let clamp = self.get_or_declare_fn("lin_math_clamp", f64_ty.fn_type(&[f64_ty.into(), f64_ty.into(), f64_ty.into()], false));
        self.builder.call(clamp, &[x.into(), lo.into(), hi.into()], "");
        self.builder.unreachable();
        self.builder.position_at_end(go_on);
        let under = self.builder.float_compare(FloatPredicate::OLT, x, lo, "under");
        let raised = self.builder.select(under, lo, x, "raised").into_float_value();
        let over = self.builder.float_compare(FloatPredicate::OGT, raised, hi, "over");
        self.builder.select(over, hi, raised, "clamped")
    }

    /// `a` where it is strictly the smaller (or larger) one or `b` is NaN, else `b`.
    fn emit_second_on_ties(&mut self, smaller: bool, a: FloatValue<'ctx>, b: FloatValue<'ctx>) -> BasicValueEnum<'ctx> {
        let wins = if smaller { FloatPredicate::OLT } else { FloatPredicate::OGT };
        let a_wins = self.builder.float_compare(wins, a, b, "a_wins");
        let b_is_nan = self.builder.float_compare(FloatPredicate::UNO, b, b, "b_nan");
        let take_a = self.builder.or(a_wins, b_is_nan, "take_a");
        self.builder.select(take_a, a, b, "math_pick")
    }
}
