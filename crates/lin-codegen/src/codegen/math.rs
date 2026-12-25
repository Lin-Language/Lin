//! `std/math` functions emitted as LLVM operations in place of runtime calls, so that they cost no
//! call and vectorise. Each gives the runtime function's answer for every argument.

use inkwell::intrinsics::Intrinsic;
use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum, FloatValue};
use inkwell::FloatPredicate;

use super::builder_ext::BuilderExt;
use super::Codegen;

/// The LLVM intrinsic for the runtime function `name` of `arity` `Float64` arguments.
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
        let types = [self.context.f64_type().into()];
        let declaration = Intrinsic::find(op)
            .and_then(|i| i.get_declaration(&self.module, &types))
            .expect("a float intrinsic is declarable");
        let args: Vec<BasicMetadataValueEnum<'ctx>> = args.iter().map(|a| (*a).into()).collect();
        self.builder.call(declaration, &args, "math_op").try_as_basic_value().unwrap_basic()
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
