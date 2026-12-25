use inkwell::values::{BasicMetadataValueEnum, BasicValueEnum};
use lin_ir::bignum_fuse::Rewrite;
use lin_ir::ir::Temp;
use std::collections::HashMap;

use super::*;

impl<'ctx> Codegen<'ctx> {
    /// The call `lin_ir::bignum_fuse` puts in place of a `std/bignum` operator.
    pub(crate) fn compile_bignum_rewrite(
        &mut self,
        rewrite: &Rewrite,
        temps: &HashMap<Temp, BasicValueEnum<'ctx>>,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i32_ty = self.context.i32_type();
        let mut args: Vec<BasicMetadataValueEnum<'ctx>> = rewrite.operands.iter().map(|t| temps[t].into()).collect();
        if let Some(take) = rewrite.take {
            args.push(i32_ty.const_int(take as u64, false).into());
        }
        let params: Vec<_> = rewrite.operands.iter().map(|t| temps[t].get_type().into()).chain(rewrite.take.map(|_| i32_ty.into())).collect();
        let ty = match rewrite.take {
            Some(_) => ptr_ty.fn_type(&params, false),
            None => i32_ty.fn_type(&params, false),
        };
        let f = self.get_or_declare_fn(&rewrite.symbol, ty);
        self.builder.call(f, &args, "bignum").try_as_basic_value().unwrap_basic()
    }
}
