//! The explicit number casts behind `std/number`, emitted as instructions. Each has the `as`-cast
//! semantics of the `lin-runtime` function of the same name.

use inkwell::types::BasicTypeEnum;
use inkwell::values::BasicValueEnum;

use super::builder_ext::BuilderExt;
use super::Codegen;

#[derive(Clone, Copy)]
pub(crate) enum Conversion {
    /// Keep the low `bits` of a 64-bit integer.
    Truncate { bits: u32 },
    Int32ToFloat64,
    Float64ToFloat32,
    /// Toward zero, clamped to the `Int32` range; NaN is 0.
    Float64ToInt32,
}

impl Conversion {
    pub(crate) fn of(symbol: &str) -> Option<Self> {
        let kind = symbol.strip_prefix("lin_to_").or_else(|| symbol.strip_prefix("lin_narrow_"))?;
        let from_wide_int = |bits| Some(Self::Truncate { bits });
        match (symbol, kind) {
            ("lin_to_int32", _) => Some(Self::Float64ToInt32),
            ("lin_to_float64", _) => Some(Self::Int32ToFloat64),
            ("lin_to_float32", _) => Some(Self::Float64ToFloat32),
            (_, "int8" | "uint8") => from_wide_int(8),
            (_, "int16" | "uint16") => from_wide_int(16),
            (_, "int32" | "uint32") => from_wide_int(32),
            (_, "int64" | "uint64") => from_wide_int(64),
            _ => None,
        }
    }

    /// Whether `value` has the machine type the cast reads.
    pub(crate) fn accepts(self, value: BasicValueEnum<'_>) -> bool {
        match (self, value.get_type()) {
            (Self::Truncate { .. }, BasicTypeEnum::IntType(t)) => t.get_bit_width() == 64,
            (Self::Int32ToFloat64, BasicTypeEnum::IntType(t)) => t.get_bit_width() == 32,
            (Self::Float64ToFloat32 | Self::Float64ToInt32, BasicTypeEnum::FloatType(_)) => true,
            _ => false,
        }
    }
}

impl<'ctx> Codegen<'ctx> {
    pub(crate) fn emit_number_conversion(&mut self, conversion: Conversion, value: BasicValueEnum<'ctx>) -> BasicValueEnum<'ctx> {
        match conversion {
            Conversion::Truncate { bits: 64 } => value,
            Conversion::Truncate { bits } => {
                let to = self.context.custom_width_int_type(std::num::NonZeroU32::new(bits).expect("a cast has a width")).expect("LLVM integer width");
                self.builder.int_truncate(value.into_int_value(), to, "conv_trunc").into()
            }
            Conversion::Int32ToFloat64 => {
                let to = self.context.f64_type();
                self.builder.signed_int_to_float(value.into_int_value(), to, "conv_sitofp").into()
            }
            Conversion::Float64ToFloat32 => {
                let to = self.context.f32_type();
                self.builder.float_trunc(value.into_float_value(), to, "conv_fptrunc").into()
            }
            Conversion::Float64ToInt32 => {
                let types = [self.context.i32_type().into(), self.context.f64_type().into()];
                let saturating = inkwell::intrinsics::Intrinsic::find("llvm.fptosi.sat")
                    .and_then(|i| i.get_declaration(&self.module, &types))
                    .expect("llvm.fptosi.sat.i32.f64 is declarable");
                self.builder.call(saturating, &[value.into()], "conv_fptosi").try_as_basic_value().unwrap_basic()
            }
        }
    }
}
