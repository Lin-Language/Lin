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
        if Self::refers_to_itself(ty) {
            return Some(self.recursive_shape(ty, &name));
        }
        let members: &[Type] = match ty {
            _ if Type::sum_type_eligible(ty) => return Some(self.undescribed_shape(ty, false)),
            Type::Union(members) => members,
            single => std::slice::from_ref(single),
        };
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let null = ptr_ty.const_null();
        let (mut accepts, mut numbers, mut number) = (0u32, 0u32, 0u8);
        let (mut lists, mut list) = (0u32, null);
        let (mut maps, mut map) = (0u32, null);
        let (mut records, mut record) = (0u32, null);
        let mut slots = null;
        for member in members {
            match member {
                Type::Null => accepts |= bits::NULL,
                Type::Bool => accepts |= bits::BOOL,
                Type::Str => accepts |= bits::STRING,
                Type::StrLit(_) => accepts |= bits::STRING | bits::LITERAL,
                Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::UInt8 | Type::UInt16 | Type::UInt32
                | Type::UInt64 | Type::Float32 | Type::Float64 | Type::IntLit(_) => {
                    if matches!(member, Type::IntLit(_)) {
                        accepts |= bits::LITERAL;
                    }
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
                // A tuple is stamped with its own identity in the place of an element shape.
                Type::FixedArray(_) => {
                    accepts |= bits::LIST | bits::UNDESCRIBED | bits::OPAQUE;
                    lists += 1;
                    list = self.undescribed_shape(member, true);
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
                    } else if let Type::Object { fields, .. } = member {
                        if fields.values().any(Self::holds_container) {
                            accepts |= bits::UNDESCRIBED | bits::OPAQUE;
                        }
                        // Unsealed though it could have been packed is a literal written for an `AnyVal`,
                        // which binds no write.
                        let layout_boxed = !fields.values().all(|f| f.is_sealed_field() && !f.mentions_generic_or_named());
                        if matches!(member, Type::Object { sealed: true, .. }) {
                            slots = self.slot_table(fields.iter().map(|(k, t)| (Some(k.as_str()), t)));
                        } else if layout_boxed {
                            // An inferred `null` or `{}` says nothing of what the field may later
                            // hold.
                            let inferred: Vec<(&str, Type)> = fields
                                .iter()
                                .filter_map(|(k, t)| match t {
                                    Type::Null => None,
                                    Type::Object { fields, .. } if fields.is_empty() => None,
                                    _ => Some((k.as_str(), t.clone())),
                                })
                                .collect();
                            slots = self.slot_table(inferred.iter().map(|(k, t)| (Some(*k), t)));
                        }
                    }
                }
                Type::Function { .. } => accepts |= bits::FUNCTION,
                Type::TypeVar(_) => return None,
                _ => return Some(self.undescribed_shape(ty, true)),
            }
        }
        if lists > 1 || maps > 1 || records > 1 {
            accepts |= bits::UNDESCRIBED;
        }
        let i32_ty = self.context.i32_type();
        let value = self.context.const_struct(
            &[
                i32_ty.const_int(accepts as u64, false).into(),
                i32_ty.const_int(if numbers == 1 { number as u64 } else { 0 }, false).into(),
                (if lists == 1 { list } else { null }).into(),
                (if maps == 1 { map } else { null }).into(),
                (if records == 1 { record } else { null }).into(),
                self.context.i64_type().const_int(Self::type_identity(ty), false).into(),
                (if records == 1 { slots } else { null }).into(),
                (if records > 1 || accepts & bits::LITERAL != 0 { self.shape_schema(ty) } else { null }).into(),
                null.into(),
                (if records > 1 { self.scalar_members(members) } else { null }).into(),
            ],
            false,
        );
        let global = self.module.add_global(value.get_type(), None, &name);
        global.set_initializer(&value);
        global.set_constant(true);
        global.set_alignment(8);
        Some(global.as_pointer_value())
    }

    /// The table of descriptors of the records among `members` that hold only numbers, Booleans and
    /// strings of no particular value, or null when there is none.
    fn scalar_members(&mut self, members: &[Type]) -> inkwell::values::PointerValue<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let plain = |t: &Type| !matches!(t, Type::IntLit(_)) && (t.is_numeric() || matches!(t, Type::Bool | Type::Str));
        let records: Vec<indexmap::IndexMap<String, Type>> = members
            .iter()
            .filter_map(|m| Self::sealed_fields(m))
            .filter(|fields| fields.values().all(plain))
            .cloned()
            .collect();
        if records.is_empty() {
            return ptr_ty.const_null();
        }
        let mut descs: Vec<_> = records.iter().map(|fields| self.sealed_named_descriptor(fields)).collect();
        descs.push(ptr_ty.const_null());
        let table = self.module.add_global(ptr_ty.array_type(descs.len() as u32), None, "__members");
        table.set_initializer(&ptr_ty.const_array(&descs));
        table.set_constant(true);
        table.as_pointer_value()
    }

    /// The identity of `obj_ty`'s element type, when that is a union and `value` boxes a record built
    /// as one of its members.
    pub(crate) fn built_member(&self, value: &lin_ir::ir::Temp, obj_ty: &Type) -> Option<u64> {
        let record = self.built_records.get(value)?;
        let Type::Array(element) = obj_ty else { return None };
        let Type::Union(members) = element.as_ref() else { return None };
        if !members.contains(record) {
            return None;
        }
        Some(Self::type_identity(element)).filter(|id| *id != 0)
    }

    /// Whether `ty` is, or is a union with, a type named for referring to itself.
    fn refers_to_itself(ty: &Type) -> bool {
        match ty {
            Type::Named(name) => Type::alias_body(name).is_some(),
            Type::Union(members) => !Type::sum_type_eligible(ty) && members.iter().any(Self::refers_to_itself),
            _ => false,
        }
    }

    /// The [`bits::RECURSIVE`] shape of `ty`. The global is declared before the record descriptor is
    /// built, which leads back to it.
    fn recursive_shape(&mut self, ty: &Type, name: &str) -> inkwell::values::PointerValue<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let null = ptr_ty.const_null();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let fields: [inkwell::types::BasicTypeEnum<'ctx>; 10] = [
            i32_ty.into(), i32_ty.into(), ptr_ty.into(), ptr_ty.into(), ptr_ty.into(),
            i64_ty.into(), ptr_ty.into(), ptr_ty.into(), ptr_ty.into(), ptr_ty.into(),
        ];
        let global = self.module.add_global(self.context.struct_type(&fields, false), None, name);
        // The union a name stands for, where the type is that name alone.
        let body = match ty {
            Type::Named(name) => Type::alias_body(name).filter(|body| matches!(body, Type::Union(_))),
            _ => None,
        };
        let members = match body.as_ref().unwrap_or(ty) {
            Type::Union(members) => members.as_slice(),
            single => std::slice::from_ref(single),
        };
        let mut records = members.iter().filter(|m| **m != Type::Null);
        let own = match (records.next(), records.next()) {
            // The body a name stands for holds its record written out.
            (Some(record), None) => match record {
                Type::Named(n) => Type::alias_body(n),
                written => Some(written.clone()),
            }
            .and_then(|record| Self::sealed_fields(&record).cloned())
            .map_or(null, |fields| self.sealed_named_descriptor(&fields)),
            _ => null,
        };
        let schema = self.shape_schema(ty);
        let value = self.context.const_struct(
            &[
                i32_ty.const_int(u64::from((bits::OPAQUE * 2 - 1) | bits::RECURSIVE), false).into(),
                i32_ty.const_zero().into(),
                null.into(),
                null.into(),
                null.into(),
                i64_ty.const_int(Self::type_identity(ty), false).into(),
                null.into(),
                schema.into(),
                own.into(),
                null.into(),
            ],
            false,
        );
        global.set_initializer(&value);
        global.set_constant(true);
        global.set_alignment(8);
        global.as_pointer_value()
    }

    /// A hash that two types share only when they hold the same values, or 0 when it cannot be told.
    /// A recursive type hashes the same wherever its expansion starts.
    fn type_identity(ty: &Type) -> u64 {
        TypeGraph::default().identity(ty)
    }

    /// The shape of a type no shape describes: it accepts anything and states only which type it is.
    fn undescribed_shape(&mut self, ty: &Type, opaque: bool) -> inkwell::values::PointerValue<'ctx> {
        let mut accepts = if opaque { bits::OPAQUE * 2 - 1 } else { bits::OPAQUE - 1 };
        if matches!(ty, Type::FixedArray(_)) {
            accepts |= bits::TUPLE;
        }
        let id = Self::type_identity(ty);
        let mut name = format!("__shape_{}_{id:x}", if opaque { "opaque" } else { "choice" });
        if matches!(ty, Type::FixedArray(_)) {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            format!("{ty:?}").hash(&mut hasher);
            name = format!("{name}_{:x}", hasher.finish());
        }
        if let Some(global) = self.module.get_global(&name) {
            return global.as_pointer_value();
        }
        let i32_ty = self.context.i32_type();
        let null = self.context.ptr_type(AddressSpace::default()).const_null();
        let slots = match ty {
            Type::FixedArray(members) => self.slot_table(members.iter().map(|t| (None, t))),
            _ => null,
        };
        let value = self.context.const_struct(
            &[
                i32_ty.const_int(u64::from(accepts), false).into(),
                i32_ty.const_zero().into(),
                null.into(),
                null.into(),
                null.into(),
                self.context.i64_type().const_int(id, false).into(),
                slots.into(),
                null.into(),
                null.into(),
                null.into(),
            ],
            false,
        );
        let global = self.module.add_global(value.get_type(), None, &name);
        global.set_initializer(&value);
        global.set_constant(true);
        global.set_alignment(8);
        global.as_pointer_value()
    }

    /// The descriptor a value stored into a `ty` slot is tested against.
    fn shape_schema(&mut self, ty: &Type) -> inkwell::values::PointerValue<'ctx> {
        let mut named = Vec::new();
        Self::collect_alias_bodies(ty, &mut named);
        self.emit_from_json_descriptor(ty, &named)
    }

    fn collect_alias_bodies(ty: &Type, named: &mut Vec<(String, Type)>) {
        match ty {
            Type::Named(name) if !named.iter().any(|(n, _)| n == name) => {
                if let Some(body) = Type::alias_body(name) {
                    named.push((name.clone(), body.clone()));
                    Self::collect_alias_bodies(&body, named);
                }
            }
            Type::Union(members) | Type::FixedArray(members) => members.iter().for_each(|m| Self::collect_alias_bodies(m, named)),
            Type::Array(inner) => Self::collect_alias_bodies(inner, named),
            Type::Map { value, .. } => Self::collect_alias_bodies(value, named),
            Type::Object { fields, .. } => fields.values().for_each(|f| Self::collect_alias_bodies(f, named)),
            _ => {}
        }
    }

    /// The `Slots` constant naming the shape of each field or position in `members`.
    fn slot_table<'t>(&mut self, members: impl Iterator<Item = (Option<&'t str>, &'t Type)>) -> inkwell::values::PointerValue<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let null = ptr_ty.const_null();
        let slot_ty = self.context.struct_type(&[ptr_ty.into(), ptr_ty.into()], false);
        let members: Vec<_> = members.collect();
        let entries: Vec<_> = members
            .into_iter()
            .map(|(key, ty)| {
                let key = key.map_or(null, |k| self.compile_string_lit(k).into_pointer_value());
                let shape = self.shape_of(ty).unwrap_or(null);
                slot_ty.const_named_struct(&[key.into(), shape.into()])
            })
            .collect();
        let array = slot_ty.const_array(&entries);
        let table = self.module.add_global(array.get_type(), None, "__slots");
        table.set_initializer(&array);
        table.set_constant(true);
        let value = self.context.const_struct(
            &[self.context.i64_type().const_int(entries.len() as u64, false).into(), table.as_pointer_value().into()],
            false,
        );
        let global = self.module.add_global(value.get_type(), None, "__slot_table");
        global.set_initializer(&value);
        global.set_constant(true);
        global.set_alignment(8);
        global.as_pointer_value()
    }

    /// Whether [`Self::shape_of`] has a shape for `ty`.
    fn has_shape(ty: &Type) -> bool {
        match ty {
            Type::TypeVar(_) => false,
            Type::Union(members) => members.iter().all(Self::has_shape),
            _ => true,
        }
    }

    /// Whether a value of type `ty` is, or holds in a field or position, a list or map.
    fn holds_container(ty: &Type) -> bool {
        match ty {
            Type::Array(_) | Type::Map { .. } | Type::Named(_) => true,
            Type::FixedArray(members) | Type::Union(members) => members.iter().any(Self::holds_container),
            Type::Object { fields, .. } => fields.values().any(Self::holds_container),
            _ => false,
        }
    }

    /// Whether a value of type `ty` holds a list, a map, a tuple or a record, any of which may have
    /// been declared wider.
    fn may_need_narrowing(ty: &Type) -> bool {
        match ty {
            Type::FixedArray(_) => true,
            Type::Union(members) => members.iter().any(Self::may_need_narrowing),
            Type::Object { fields, .. } => fields
                .values()
                .any(|f| matches!(f, Type::Object { .. }) || Self::may_need_narrowing(f)),
            _ => Self::holds_container(ty),
        }
    }

    /// Whether a value of type `ty` is or holds something that can be written in place.
    fn holds_writable(ty: &Type) -> bool {
        match ty {
            Type::Object { .. } => true,
            Type::FixedArray(members) | Type::Union(members) => members.iter().any(Self::holds_writable),
            _ => Self::holds_container(ty),
        }
    }

    /// Whether a value of type `ty` holds, as a list or a map, a container that needs to know the
    /// shape of its elements. A list of packed numbers states it already, and a list of records
    /// carries their descriptor.
    fn takes_a_shape(ty: &Type) -> bool {
        match ty {
            Type::Array(element) => {
                !element.is_flat_scalar()
                    && Self::sealed_fields(element).is_none()
                    && Self::has_shape(element)
            }
            Type::Map { value, .. } => Self::has_shape(value),
            // A tuple is stamped with its identity, by which a conversion knows it may be shared.
            Type::FixedArray(_) => true,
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
        if !boxed.is_pointer_value() || !Self::may_need_narrowing(ty) {
            return None;
        }
        let shape = self.shape_of(ty)?;
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let narrow = self.get_or_declare_fn("lin_view_narrow", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        let out = self.builder.call(narrow, &[boxed.into(), shape.into()], "view_narrow");
        Some(out.try_as_basic_value().unwrap_basic().into_pointer_value())
    }

    /// The `CopyNode` constants the runtime copies a map-held record by, returning the first.
    pub(crate) fn map_copy_nodes(&mut self, graph: &lin_ir::map_copy::CopyGraph) -> inkwell::values::PointerValue<'ctx> {
        use lin_ir::map_copy::CopyField;
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let node_ty = self.context.struct_type(&[i64_ty.into(), ptr_ty.into()], false);
        let field_ty = self.context.struct_type(&[ptr_ty.into(), ptr_ty.into(), ptr_ty.into()], false);
        let nodes: Vec<_> = graph.0.iter().map(|_| self.module.add_global(node_ty, None, "__copy_node")).collect();
        for (node, fields) in nodes.iter().zip(&graph.0) {
            let entries: Vec<_> = fields
                .iter()
                .map(|(name, action)| {
                    let (child, convert) = match action {
                        CopyField::Deep => (ptr_ty.const_null(), ptr_ty.const_null()),
                        CopyField::Record(at) => (nodes[*at].as_pointer_value(), ptr_ty.const_null()),
                        CopyField::Packed { from, to } => (ptr_ty.const_null(), self.map_copy_converter(from, to)),
                    CopyField::Sum { to } => (ptr_ty.const_null(), self.map_copy_sum_converter(to)),
                    };
                    field_ty.const_named_struct(&[self.compile_string_lit(name), child.into(), convert.into()])
                })
                .collect();
            let array = field_ty.const_array(&entries);
            let table = self.module.add_global(array.get_type(), None, "__copy_fields");
            table.set_initializer(&array);
            table.set_constant(true);
            node.set_initializer(&node_ty.const_named_struct(&[
                i64_ty.const_int(entries.len() as u64, false).into(),
                table.as_pointer_value().into(),
            ]));
            node.set_constant(true);
        }
        nodes[0].as_pointer_value()
    }

    /// A function returning an owned packed record of type `to` built from one of type `from`.
    fn map_copy_converter(&mut self, from: &Type, to: &Type) -> inkwell::values::PointerValue<'ctx> {
        let saved = self.builder.get_insert_block();
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let fn_ty = ptr_ty.fn_type(&[ptr_ty.into()], false);
        let f = self.module.add_function("__copy_convert", fn_ty, Some(inkwell::module::Linkage::Internal));
        let entry = self.context.append_basic_block(f, "entry");
        self.builder.position_at_end(entry);
        let converted = self.compile_ir_coerce(f.get_nth_param(0).unwrap(), from, to);
        self.builder.r#return(Some(&converted));
        if let Some(saved) = saved {
            self.builder.position_at_end(saved);
        }
        f.as_global_value().as_pointer_value()
    }

    /// A function returning an owned copy of a sum node laid out as `to`, a sum or a sum with `Null`.
    /// The argument is a node, never null.
    fn map_copy_sum_converter(&mut self, to: &Type) -> inkwell::values::PointerValue<'ctx> {
        let saved = self.builder.get_insert_block();
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let fn_ty = ptr_ty.fn_type(&[ptr_ty.into()], false);
        let f = self.module.add_function("__copy_sum", fn_ty, Some(inkwell::module::Linkage::Internal));
        let entry = self.context.append_basic_block(f, "entry");
        self.builder.position_at_end(entry);
        let sum = Self::nullable_sum_type(to).unwrap_or_else(|| to.clone());
        let copy = self.sumnode_copy(f.get_nth_param(0).unwrap(), &sum);
        self.builder.r#return(Some(&copy));
        if let Some(saved) = saved {
            self.builder.position_at_end(saved);
        }
        f.as_global_value().as_pointer_value()
    }

    /// Stamp the shape of `ty` on the boxed value `boxed`, a `ty` crossing between typed code and a
    /// dynamic value.
    pub(crate) fn emit_shape_stamp(&mut self, boxed: BasicValueEnum<'ctx>, ty: &Type) {
        if Self::takes_a_shape(ty) {
            self.stamp(boxed, ty);
        }
    }

    /// Stamp `val`, a `ty` entering a `slot` that is dynamic, which no conversion wraps: a later store
    /// through the slot is checked against what `ty` declares.
    fn stamp_entering(&mut self, val: Option<BasicValueEnum<'ctx>>, ty: Option<&Type>, slot: &Type) {
        let (Some(val), Some(ty)) = (val, ty) else { return };
        if val.is_pointer_value() && Self::is_union_type(slot) && !Self::is_union_type(ty) && Self::takes_a_shape(ty) {
            let boxed = self.build_tagged_val_alloca(&val, ty);
            self.stamp(boxed.into(), ty);
        }
    }

    /// Stamp the fields of `val`, a record held as a map whose entries are about to be copied into
    /// dynamic ones.
    fn stamp_spread_record(&mut self, val: BasicValueEnum<'ctx>, ty: &Type) {
        let Type::Object { fields, .. } = ty else { return };
        if !val.is_pointer_value() || Self::sealed_fields(ty).is_some() || !fields.values().any(Self::takes_a_shape) {
            return;
        }
        let id = Self::type_identity(ty);
        let name = format!("__shape_spread_{id:x}");
        let shape = match self.module.get_global(&name) {
            Some(global) => global.as_pointer_value(),
            None => {
                let slots = self.slot_table(fields.iter().map(|(k, t)| (Some(k.as_str()), t)));
                let i32_ty = self.context.i32_type();
                let null = self.context.ptr_type(AddressSpace::default()).const_null();
                let value = self.context.const_struct(
                    &[
                        i32_ty.const_int(u64::from(bits::OBJECT), false).into(),
                        i32_ty.const_zero().into(),
                        null.into(),
                        null.into(),
                        null.into(),
                        self.context.i64_type().const_int(id, false).into(),
                        slots.into(),
                        null.into(),
                        null.into(),
                    ],
                    false,
                );
                let global = self.module.add_global(value.get_type(), None, &name);
                global.set_initializer(&value);
                global.set_constant(true);
                global.set_alignment(8);
                global.as_pointer_value()
            }
        };
        let boxed = self.build_tagged_val_alloca(&val, ty);
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let stamp = self.get_or_declare_fn(
            "lin_shape_stamp",
            self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false),
        );
        self.builder.call(stamp, &[boxed.into(), shape.into()], "");
    }

    /// [`Self::stamp_entering`] for every value `inst` writes into a field, entry or element. A list
    /// or map built only to be stored there (`fresh`) has no other holder and takes the slot's type.
    pub(crate) fn stamp_dynamic_stores(
        &mut self,
        inst: &lin_ir::ir::Instruction,
        fresh: &FreshContainers,
        temp_types: &std::collections::HashMap<lin_ir::ir::Temp, Type>,
        temp_map: &std::collections::HashMap<lin_ir::ir::Temp, BasicValueEnum<'ctx>>,
    ) {
        use lin_ir::ir::Instruction;
        let dynamic = Type::TypeVar(u32::MAX);
        let slot_of = |container: &Type, field: Option<&str>| match container {
            Type::Map { value, .. } => (**value).clone(),
            Type::Array(element) => (**element).clone(),
            // A record that could be packed and is not was written for an `AnyVal`.
            Type::Object { sealed: true, fields, .. } => {
                field.and_then(|f| fields.get(f)).cloned().unwrap_or_else(|| dynamic.clone())
            }
            _ => dynamic.clone(),
        };
        let stored: Vec<(lin_ir::ir::Temp, Type)> = match inst {
            Instruction::MakeObject { fields, spreads, computed_fields, ty, .. } => {
                if let Type::Map { value, .. } = ty {
                    if Self::is_union_type(value) {
                        for source in spreads {
                            let (Some(val), Some(source_ty)) = (temp_map.get(source), temp_types.get(source)) else { continue };
                            self.stamp_entering(Some(*val), Some(source_ty), &dynamic);
                            self.stamp_spread_record(*val, source_ty);
                        }
                    }
                }
                fields
                    .iter()
                    .map(|(name, t)| (*t, slot_of(ty, Some(name))))
                    .chain(computed_fields.iter().map(|(_, t)| (*t, slot_of(ty, None))))
                    .collect()
            }
            Instruction::MakeArray { elements, spreads, elem_ty, .. } => {
                // A spread copies the elements out of its source, so the source is stamped whole.
                if Self::is_union_type(elem_ty) {
                    for (_, source) in spreads {
                        // Elements keeping their type were stamped when they took it.
                        if matches!(temp_types.get(source), Some(Type::Array(element)) if **element == *elem_ty) {
                            continue;
                        }
                        // A source built here gives away only what it holds that others hold too.
                        let shared = fresh.get(source).map_or(std::slice::from_ref(source), Vec::as_slice);
                        for t in shared.iter().filter(|t| !fresh.contains_key(t)) {
                            self.stamp_entering(temp_map.get(t).copied(), temp_types.get(t), &dynamic);
                        }
                    }
                }
                elements.iter().map(|t| (*t, elem_ty.clone())).collect()
            }
            Instruction::IndexSet { value, obj_ty, .. } => vec![(*value, slot_of(obj_ty, None))],
            Instruction::FieldSet { field, value, obj_ty, .. } => vec![(*value, slot_of(obj_ty, Some(field)))],
            _ => return,
        };
        for (temp, slot) in stored.into_iter().filter(|(t, _)| !fresh.contains_key(t)) {
            self.stamp_entering(temp_map.get(&temp).copied(), temp_types.get(&temp), &slot);
        }
    }

    /// The lists and maps `func` builds and uses once.
    pub(crate) fn fresh_containers(func: &lin_ir::ir::LinFunction) -> FreshContainers {
        use lin_ir::ir::Instruction;
        let mut uses: std::collections::HashMap<lin_ir::ir::Temp, u32> = std::collections::HashMap::new();
        for block in &func.blocks {
            for inst in &block.instructions {
                if !matches!(inst, Instruction::Release { .. } | Instruction::Retain { .. }) {
                    for used in lin_ir::liveness::instr_use_def(inst).0 {
                        *uses.entry(used).or_default() += 1;
                    }
                }
            }
            for used in lin_ir::liveness::terminator_uses(&block.terminator) {
                *uses.entry(used).or_default() += 1;
            }
        }
        func.blocks
            .iter()
            .flat_map(|b| &b.instructions)
            .filter_map(|inst| match inst {
                Instruction::MakeArray { dst, elements, .. } => (uses.get(dst) == Some(&1)).then(|| (*dst, elements.clone())),
                Instruction::MakeObject { dst, .. } => (uses.get(dst) == Some(&1)).then(|| (*dst, Vec::new())),
                _ => None,
            })
            .collect()
    }

    /// Stamp on `boxed`, a `ty` becoming an `AnyVal`, the type a record held as a map is declared as.
    pub(crate) fn emit_record_stamp(&mut self, boxed: BasicValueEnum<'ctx>, ty: &Type) {
        let body = match ty {
            Type::Named(name) => Type::alias_body(name),
            _ => None,
        };
        let record = body.as_ref().unwrap_or(ty);
        if matches!(record, Type::Object { .. }) && Self::sealed_fields(record).is_none() && Self::has_shape(record) {
            self.stamp(boxed, ty);
        }
    }

    fn stamp(&mut self, boxed: BasicValueEnum<'ctx>, ty: &Type) {
        if !boxed.is_pointer_value() {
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

/// Each list or map built to be used once, with a list's elements.
pub(crate) type FreshContainers = std::collections::HashMap<lin_ir::ir::Temp, Vec<lin_ir::ir::Temp>>;

/// A type as a finite graph: an alias is its body, and a union's members are its node's children.
#[derive(Default)]
struct TypeGraph {
    nodes: Vec<(String, Vec<usize>)>,
    index: std::collections::HashMap<String, usize>,
}

/// The label of a union node, whose hash is its sole member's when it has one.
const UNION_LABEL: &str = "|";

/// How many levels of a type its identity tells apart.
const IDENTITY_DEPTH: usize = 32;

impl TypeGraph {
    fn identity(&mut self, ty: &Type) -> u64 {
        use std::hash::{Hash, Hasher};
        let hash = |value: &(&str, &[u64])| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            value.hash(&mut hasher);
            hasher.finish()
        };
        let Some(root) = self.node(ty) else { return 0 };
        let mut hashes: Vec<u64> = self.nodes.iter().map(|(label, _)| hash(&(label, &[]))).collect();
        for _ in 0..IDENTITY_DEPTH {
            hashes = self
                .nodes
                .iter()
                .map(|(label, children)| {
                    let mut below: Vec<u64> = children.iter().map(|&c| hashes[c]).collect();
                    if label == UNION_LABEL {
                        below.sort_unstable();
                        below.dedup();
                        if let [only] = below[..] {
                            return only;
                        }
                    }
                    hash(&(label, &below))
                })
                .collect();
        }
        hashes[root].max(1)
    }

    /// The node for `ty`, or `None` when part of it is unknown.
    fn node(&mut self, ty: &Type) -> Option<usize> {
        let key = format!("{ty:?}");
        if let Some(&at) = self.index.get(&key) {
            return Some(at);
        }
        if let Type::Named(name) = ty {
            if let Some(body) = Type::alias_body(name).filter(|b| !matches!(b, Type::Union(_))) {
                let at = self.node(&body)?;
                self.index.insert(key, at);
                return Some(at);
            }
        }
        let at = self.nodes.len();
        self.nodes.push((String::new(), Vec::new()));
        self.index.insert(key, at);
        let (label, parts): (String, Vec<&Type>) = match ty {
            Type::TypeVar(_) => return None,
            Type::Array(element) => ("[".into(), vec![&**element]),
            Type::Map { key, value, .. } => ("<".into(), vec![&**key, &**value]),
            Type::FixedArray(members) => ("(".into(), members.iter().collect()),
            Type::Object { fields, .. } => {
                let mut names: Vec<&String> = fields.keys().collect();
                names.sort_unstable();
                (format!("{{{names:?}"), names.iter().map(|n| &fields[*n]).collect())
            }
            Type::Union(_) | Type::Named(_) => (UNION_LABEL.into(), Vec::new()),
            leaf => (format!("{leaf:?}"), Vec::new()),
        };
        let mut children = Vec::with_capacity(parts.len());
        for part in parts {
            children.push(self.node(part)?);
        }
        let label = match ty {
            Type::Union(_) | Type::Named(_) => {
                let mut members = Vec::new();
                self.members(ty, &mut Vec::new(), &mut members);
                for member in &members {
                    children.push(self.node(member)?);
                }
                match ty {
                    Type::Named(name) if members.is_empty() => name.clone(),
                    _ => label,
                }
            }
            _ => label,
        };
        self.nodes[at] = (label, children);
        Some(at)
    }

    /// The members of a union, through any aliases of unions among them.
    fn members(&self, ty: &Type, seen: &mut Vec<String>, out: &mut Vec<Type>) {
        match ty {
            Type::Union(members) => {
                for member in members {
                    match member {
                        Type::Union(_) => self.members(member, seen, out),
                        Type::Named(name) if matches!(Type::alias_body(name), Some(Type::Union(_))) => {
                            self.members(member, seen, out)
                        }
                        _ => out.push(member.clone()),
                    }
                }
            }
            Type::Named(name) if !seen.contains(name) => {
                if let Some(body) = Type::alias_body(name).filter(|b| matches!(b, Type::Union(_))) {
                    seen.push(name.clone());
                    self.members(&body, seen, out);
                }
            }
            _ => {}
        }
    }
}
