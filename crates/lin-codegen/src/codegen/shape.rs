//! The [`Shape`](lin_common::shape::Shape) constants of typed containers: what a store made through an
//! `AnyVal` name is checked against (issue #1082).

use super::*;
use lin_common::shape as bits;
use lin_common::tags::*;

impl<'ctx> Codegen<'ctx> {
    /// The shape of a value of type `ty`, or `None` when anything may stand there.
    pub(crate) fn shape_of(&mut self, ty: &Type) -> Option<inkwell::values::PointerValue<'ctx>> {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        format!("{ty:?}").hash(&mut hasher);
        let name = format!("__shape_{:x}", hasher.finish());
        if let Some(global) = self.module.get_global(&name) {
            return Some(global.as_pointer_value());
        }
        let members: &[Type] = match ty {
            _ if Type::sum_type_eligible(ty) => return None,
            Type::Union(members) => members,
            single => std::slice::from_ref(single),
        };
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let null = ptr_ty.const_null();
        let (mut accepts, mut numbers, mut number) = (0u32, 0u32, 0u8);
        let (mut lists, mut list) = (0u32, null);
        let (mut maps, mut map) = (0u32, null);
        let (mut records, mut record) = (0u32, null);
        for member in members {
            match member {
                Type::Null => accepts |= bits::NULL,
                Type::Bool => accepts |= bits::BOOL,
                Type::Str | Type::StrLit(_) => accepts |= bits::STRING,
                Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::UInt8 | Type::UInt16 | Type::UInt32
                | Type::UInt64 | Type::Float32 | Type::Float64 | Type::IntLit(_) => {
                    accepts |= bits::NUMBER;
                    let tag = match member {
                        Type::Int8 => TAG_INT8,
                        Type::Int16 => TAG_INT16,
                        Type::Int32 | Type::IntLit(_) => TAG_INT32,
                        Type::Int64 => TAG_INT64,
                        Type::UInt8 => TAG_UINT8,
                        Type::UInt16 => TAG_UINT16,
                        Type::UInt32 => TAG_UINT32,
                        Type::UInt64 => TAG_UINT64,
                        Type::Float32 => TAG_FLOAT32,
                        _ => TAG_FLOAT64,
                    };
                    if number != tag {
                        numbers += 1;
                        number = tag;
                    }
                }
                Type::Array(element) => {
                    accepts |= bits::LIST;
                    lists += 1;
                    list = self.shape_of(element).unwrap_or(null);
                }
                Type::FixedArray(_) => {
                    accepts |= bits::LIST;
                    lists += 2;
                }
                Type::Map { value, .. } => {
                    accepts |= bits::OBJECT;
                    maps += 1;
                    map = self.shape_of(value).unwrap_or(null);
                }
                Type::Object { .. } => {
                    accepts |= bits::OBJECT;
                    records += 1;
                    if let Some(fields) = Self::sealed_fields(member).cloned() {
                        record = self.sealed_named_descriptor(&fields);
                    }
                }
                Type::Function { .. } => accepts |= bits::FUNCTION,
                _ => return None,
            }
        }
        let i32_ty = self.context.i32_type();
        let value = self.context.const_struct(
            &[
                i32_ty.const_int(accepts as u64, false).into(),
                i32_ty.const_int(if numbers == 1 { number as u64 } else { 0 }, false).into(),
                (if lists == 1 { list } else { null }).into(),
                (if maps == 1 { map } else { null }).into(),
                (if records == 1 { record } else { null }).into(),
            ],
            false,
        );
        let global = self.module.add_global(value.get_type(), None, &name);
        global.set_initializer(&value);
        global.set_constant(true);
        global.set_alignment(8);
        Some(global.as_pointer_value())
    }

    /// Whether [`Self::shape_of`] has a shape for `ty`.
    fn has_shape(ty: &Type) -> bool {
        let known = |member: &Type| {
            member.is_flat_scalar()
                || matches!(member, Type::Bool | Type::Null | Type::Str | Type::StrLit(_) | Type::IntLit(_))
                || matches!(member, Type::Array(_) | Type::FixedArray(_) | Type::Map { .. } | Type::Object { .. } | Type::Function { .. })
        };
        !Type::sum_type_eligible(ty)
            && match ty {
                Type::Union(members) => members.iter().all(known),
                single => known(single),
            }
    }

    /// Whether a value of type `ty` holds, as a list or a map, a container that needs to know the
    /// shape of its elements. A list of packed numbers states it already, and a list of records
    /// carries their descriptor.
    fn takes_a_shape(ty: &Type) -> bool {
        match ty {
            Type::Array(element) => {
                !element.is_flat_scalar()
                    && !matches!(**element, Type::Bool)
                    && Self::sealed_fields(element).is_none()
                    && Self::has_shape(element)
            }
            Type::Map { value, .. } => Self::has_shape(value),
            Type::Union(members) => !Type::sum_type_eligible(ty) && members.iter().any(Self::takes_a_shape),
            _ => false,
        }
    }

    /// `boxed` with any container declared wider than `ty` allows replaced by a read-only copy, as
    /// an owned box, or `None` when a value of `ty` holds no container that can be.
    pub(crate) fn emit_view_narrow(
        &mut self,
        boxed: BasicValueEnum<'ctx>,
        ty: &Type,
    ) -> Option<inkwell::values::PointerValue<'ctx>> {
        if !boxed.is_pointer_value() || !Self::takes_a_shape(ty) {
            return None;
        }
        let shape = self.shape_of(ty)?;
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let narrow = self.get_or_declare_fn("lin_view_narrow", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        let out = self.builder.call(narrow, &[boxed.into(), shape.into()], "view_narrow");
        Some(out.try_as_basic_value().unwrap_basic().into_pointer_value())
    }

    /// Stamp the shape of `ty` on the boxed value `boxed`, a `ty` crossing between typed code and a
    /// dynamic value.
    pub(crate) fn emit_shape_stamp(&mut self, boxed: BasicValueEnum<'ctx>, ty: &Type) {
        if !boxed.is_pointer_value() || !Self::takes_a_shape(ty) {
            return;
        }
        let Some(shape) = self.shape_of(ty) else { return };
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let stamp = self.get_or_declare_fn(
            "lin_shape_stamp",
            self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false),
        );
        self.builder.call(stamp, &[boxed.into(), shape.into()], "");
    }
}
