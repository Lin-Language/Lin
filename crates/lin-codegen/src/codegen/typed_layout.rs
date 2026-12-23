//! The layout tree `lin_from_json_typed` rebuilds a decoded value from, so a `fromJson` result has
//! the storage typed code reads at every level. Mirrors `lin-runtime/src/typed_decode.rs`.

use std::collections::HashMap;

use inkwell::values::{BasicValueEnum, PointerValue};
use lin_check::types::Type;

use super::Codegen;

const RECORD: u64 = 1;
const RECORD_LIST: u64 = 2;
const NUMBER_LIST: u64 = 3;
const LIST: u64 = 4;
const TUPLE: u64 = 5;
const OPEN_RECORD: u64 = 6;
const MAP: u64 = 7;
const UNION: u64 = 8;
const SUM: u64 = 9;

struct Node<'ctx> {
    kind: u64,
    extra: u64,
    pointers: [Option<PointerValue<'ctx>>; 3],
    /// Field name, layout and union member descriptor of each child.
    children: Vec<(Option<PointerValue<'ctx>>, Option<PointerValue<'ctx>>, Option<PointerValue<'ctx>>)>,
}

impl<'ctx> Codegen<'ctx> {
    /// `None` when no value of `target` holds a list, record or map.
    pub(crate) fn typed_layout(&mut self, target: &Type, named_defs: &[(String, Type)]) -> Option<PointerValue<'ctx>> {
        let named: HashMap<String, Type> = named_defs.iter().cloned().collect();
        self.layout_node(target, &named, &mut HashMap::new())
    }

    /// Whether typed code may read a value of `ty` as copies of its stored elements.
    pub(crate) fn holds_union_container(ty: &Type, named_defs: &[(String, Type)]) -> bool {
        let is_container = |t: &Type| match t {
            Type::Array(e) => Type::sum_type_or_null(e),
            Type::Map { value, .. } => Type::sum_type_or_null(value),
            _ => false,
        };
        Self::any_type_part(ty, &mut Vec::new(), named_defs, &is_container)
    }

    /// Whether a value of `ty` can hold a list of records typed code reads as a pointer array.
    pub(crate) fn holds_record_list(ty: &Type, named_defs: &[(String, Type)]) -> bool {
        let is_list = |t: &Type| Self::sealed_array_elem(t).is_some();
        Self::any_type_part(ty, &mut Vec::new(), named_defs, &is_list)
    }

    /// Whether a value of `ty` can hold a map with a record among its values.
    pub(crate) fn holds_record_map(ty: &Type, named_defs: &[(String, Type)]) -> bool {
        let is_record = |t: &Type| Self::sealed_fields(t).is_some();
        let is_map = |t: &Type| matches!(t, Type::Map { value, .. } if Self::any_type_part(value, &mut Vec::new(), named_defs, &is_record));
        Self::any_type_part(ty, &mut Vec::new(), named_defs, &is_map)
    }

    fn any_type_part(ty: &Type, seen: &mut Vec<String>, named_defs: &[(String, Type)], hit: &dyn Fn(&Type) -> bool) -> bool {
        if hit(ty) {
            return true;
        }
        match ty {
            Type::Named(n) if !seen.contains(n) => {
                seen.push(n.clone());
                named_defs.iter().any(|(name, body)| name == n && Self::any_type_part(body, seen, named_defs, hit))
            }
            Type::Object { fields, .. } => fields.values().any(|f| Self::any_type_part(f, seen, named_defs, hit)),
            Type::Array(e) => Self::any_type_part(e, seen, named_defs, hit),
            Type::Map { value, .. } => Self::any_type_part(value, seen, named_defs, hit),
            Type::FixedArray(es) | Type::Union(es) => es.iter().any(|e| Self::any_type_part(e, seen, named_defs, hit)),
            _ => false,
        }
    }

    fn layout_needed(ty: &Type, named: &HashMap<String, Type>, seen: &mut Vec<String>) -> bool {
        match ty {
            Type::Named(n) => {
                if seen.contains(n) {
                    return false;
                }
                seen.push(n.clone());
                named.get(n).is_some_and(|body| Self::layout_needed(body, named, seen))
            }
            Type::Object { .. } | Type::Array(_) | Type::FixedArray(_) | Type::Map { .. } => true,
            Type::Union(vs) => vs.iter().any(|v| Self::layout_needed(v, named, seen)),
            _ => false,
        }
    }

    fn layout_node(
        &mut self,
        ty: &Type,
        named: &HashMap<String, Type>,
        memo: &mut HashMap<String, PointerValue<'ctx>>,
    ) -> Option<PointerValue<'ctx>> {
        if !Self::layout_needed(ty, named, &mut Vec::new()) {
            return None;
        }
        if let Type::Union(vs) = ty {
            let members: Vec<&Type> = vs.iter().filter(|v| !matches!(v, Type::Null)).collect();
            if let [only] = members[..] {
                return self.layout_node(only, named, memo);
            }
        }
        let key = match ty {
            Type::Named(n) => n.clone(),
            _ => format!("{:?}", ty),
        };
        if let Some(&node) = memo.get(&key) {
            return Some(node);
        }
        // A recursive record's own definition names itself, so its body is not sealed; typed code
        // reads it in the registered record's storage.
        let body = match ty {
            Type::Named(n) => Type::named_record_fields(n).map(Type::sealed_object).or_else(|| named.get(n).cloned())?,
            _ => ty.clone(),
        };
        // Typed code holds the erased types. A union's members keep their literals, which tell them apart.
        let erased = lin_ir::lit_erase::erase_type(&body);
        let body = match erased {
            Type::Union(_) if !Self::is_sum_type(&erased) && matches!(body, Type::Union(_)) => body,
            _ => erased,
        };
        let count = match &body {
            Type::Object { fields, .. } => fields.len(),
            Type::FixedArray(es) => es.len(),
            Type::Union(vs) if !Self::is_sum_type(&body) => vs.len(),
            Type::Array(e) if Self::is_flat_scalar(e) => 0,
            Type::Array(_) | Type::Map { .. } => 1,
            _ => 0,
        };
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let child_ty = self.context.struct_type(&[ptr_ty.into(), ptr_ty.into(), ptr_ty.into()], false);
        let node_ty = self.context.struct_type(
            &[
                i32_ty.into(),
                i32_ty.into(),
                i64_ty.into(),
                ptr_ty.into(),
                ptr_ty.into(),
                ptr_ty.into(),
                child_ty.array_type(count as u32).into(),
            ],
            false,
        );
        // Declared before its children are built, so a recursive type refers back to it.
        let global = self.module.add_global(node_ty, None, "lin_layout");
        memo.insert(key, global.as_pointer_value());
        let node = self.describe_layout(&body, named, memo);
        let or_null = |p: Option<PointerValue<'ctx>>| p.unwrap_or_else(|| ptr_ty.const_null());
        let children: Vec<_> = node
            .children
            .iter()
            .map(|&(k, l, d)| child_ty.const_named_struct(&[or_null(k).into(), or_null(l).into(), or_null(d).into()]))
            .collect();
        debug_assert_eq!(children.len(), count);
        let mut header: Vec<BasicValueEnum<'ctx>> = vec![
            i32_ty.const_int(node.kind, false).into(),
            i32_ty.const_int(count as u64, false).into(),
            i64_ty.const_int(node.extra, false).into(),
        ];
        header.extend(node.pointers.map(|p| BasicValueEnum::from(or_null(p))));
        header.push(child_ty.const_array(&children).into());
        global.set_initializer(&node_ty.const_named_struct(&header));
        global.set_constant(true);
        Some(global.as_pointer_value())
    }

    fn describe_layout(
        &mut self,
        body: &Type,
        named: &HashMap<String, Type>,
        memo: &mut HashMap<String, PointerValue<'ctx>>,
    ) -> Node<'ctx> {
        let mut node = Node { kind: 0, extra: 0, pointers: [None; 3], children: Vec::new() };
        match body {
            Type::Object { fields, .. } => {
                if let Some(sealed) = Self::sealed_fields(body).cloned() {
                    node.kind = RECORD;
                    node.extra = Self::sealed_struct_size(&sealed);
                    node.pointers = [
                        Some(self.sealed_named_descriptor(&sealed)),
                        Some(self.sealed_descriptor(&sealed)),
                        None,
                    ];
                } else {
                    node.kind = OPEN_RECORD;
                }
                for (name, field) in fields.iter() {
                    let key = self.compile_string_lit(name).into_pointer_value();
                    let layout = self.layout_node(field, named, memo);
                    node.children.push((Some(key), layout, None));
                }
            }
            Type::Array(element) if Self::is_flat_scalar(element) => {
                node.kind = NUMBER_LIST;
                node.extra = self.flat_elem_tag(element) as u64;
            }
            Type::Array(element) => {
                if let Some(sealed) = Self::sealed_array_elem(body).cloned() {
                    node.kind = RECORD_LIST;
                    // Whether every record of this storage passes `is`, so testing one is free.
                    node.extra = sealed.values().all(|t| Self::is_flat_scalar(t) || matches!(t, Type::Str | Type::Bool)) as u64;
                    node.pointers = [
                        Some(self.sealed_named_descriptor(&sealed)),
                        Some(self.sealed_descriptor(&sealed)),
                        Some(self.sealed_array_drop_fn(&sealed).as_global_value().as_pointer_value()),
                    ];
                } else {
                    node.kind = LIST;
                }
                let layout = self.layout_node(element, named, memo);
                node.children.push((None, layout, None));
            }
            Type::FixedArray(elements) => {
                node.kind = TUPLE;
                for element in elements {
                    let layout = self.layout_node(element, named, memo);
                    node.children.push((None, layout, None));
                }
            }
            Type::Map { value, .. } => {
                node.kind = MAP;
                let layout = self.layout_node(value, named, memo);
                node.children.push((None, layout, None));
            }
            Type::Union(_) if Self::is_sum_type(body) => {
                node.kind = SUM;
                node.pointers[0] = Some(self.get_or_build_sumnode_projector(body).as_global_value().as_pointer_value());
            }
            Type::Union(members) => {
                node.kind = UNION;
                // Typed code reads a nullable tagged union by copying too.
                node.extra = Type::sum_type_or_null(body) as u64;
                let defs: Vec<(String, Type)> = named.iter().map(|(n, t)| (n.clone(), t.clone())).collect();
                for member in members {
                    let layout = self.layout_node(member, named, memo);
                    let desc = self.emit_from_json_descriptor(member, &defs);
                    node.children.push((None, layout, Some(desc)));
                }
            }
            _ => {}
        }
        node
    }
}
