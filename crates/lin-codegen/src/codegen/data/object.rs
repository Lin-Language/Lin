use super::super::builder_ext::BuilderExt;
use inkwell::values::BasicValueEnum;
use inkwell::AddressSpace;
use lin_check::types::Type;
use super::super::Codegen;

use super::super::types::{FieldSlot, PtrSlot, SlotStore};

/// Where a projection reads its source fields from (`Codegen::load_projected_field`).
pub(crate) enum FieldSource<'a, 'ctx> {
    /// A packed struct of statically known layout (const-offset reads, BORROWED).
    Offsets { obj: BasicValueEnum<'ctx>, src_fields: &'a indexmap::IndexMap<String, Type> },
    /// A boxed `TAG_RECORD` whose layout is only known at run time (by-name runtime readers).
    ByName { sealed_ptr: inkwell::values::PointerValue<'ctx> },
    /// A `LinMap*` read through `lin_map_get_into`.
    Map { container: BasicValueEnum<'ctx> },
}
/// Where a sealed record's sum-typed fields are headed when it is materialized to a map: see
/// `sealed_materialize_to_map_opt`.
pub(crate) enum KeepSum<'a> {
    No,
    IntoSum(&'a Type),
    IntoRecord(&'a indexmap::IndexMap<String, Type>),
}

impl<'ctx> Codegen<'ctx> {
    // ───────────────────────── Sealed records (Stages 1–2) ─────────────────────────
    //
    // A sealed record (gate: `Codegen::sealed_fields`) is a packed heap struct
    // `[ u32 rc | u32 size | u64 desc_ptr | fields… ]` allocated by `lin_sealed_alloc`, with fields
    // at the natural-aligned byte offsets `Codegen::sealed_field_layout` computes
    // (`lin_common::layout`). Scalar fields are stored inline; HEAP fields (String/Array/nested-sealed, Stage 2)
    // are stored as an 8-byte owned (+1) pointer slot. The LLVM value is an opaque `ptr` (so it
    // flows through the existing object-as-ptr ABI). The descriptor at offset 8 lists the heap
    // fields so every drop site can release them without the static type (see lin_runtime::sealed).

    /// The heap slots of a sealed record in layout order: `(struct-relative offset, slot, field type)`.
    /// The single source for both the heap descriptor and the generated per-type drop function.
    pub(crate) fn sealed_heap_slots(fields: &indexmap::IndexMap<String, Type>) -> Vec<(u64, FieldSlot, Type)> {
        let mut heap = Vec::new();
        for (k, fty) in fields.iter() {
            let slot = Self::field_slot(fty);
            if slot.heap_kind().is_some() {
                let (offset, _) = Self::sealed_field_layout(fields, k);
                heap.push((offset, slot, fty.clone()));
            }
        }
        heap
    }

    /// Emit (and cache) the static field DESCRIPTOR global for a sealed record and return a pointer
    /// to it (NULL pointer constant when the record has no heap fields — a scalar-only Stage-1
    /// record). The descriptor is `{ u32 count, { u32 offset, u32 kind } * count }`, listing ONLY
    /// the heap fields (scalars need no per-field RC). The runtime release/transfer walk it. Cached
    /// by the field layout so identical sealed types share one descriptor.
    pub(crate) fn sealed_descriptor(&mut self, fields: &indexmap::IndexMap<String, Type>) -> inkwell::values::PointerValue<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i32_ty = self.context.i32_type();
        let heap: Vec<(u64, u32)> = Self::sealed_heap_slots(fields)
            .into_iter()
            .map(|(offset, slot, _)| (offset, slot.heap_kind().unwrap()))
            .collect();
        if heap.is_empty() {
            return ptr_ty.const_null();
        }
        // Cache key: the (offset,kind) sequence.
        let key: String = format!(
            "__sealeddesc_{}",
            heap.iter().map(|(o, kd)| format!("{}_{}", o, kd)).collect::<Vec<_>>().join("__")
        );
        if let Some(g) = self.module.get_global(&key) {
            return g.as_pointer_value();
        }
        let count_const = i32_ty.const_int(heap.len() as u64, false);
        // Each entry is two i32s laid out contiguously; model the whole entry block as an [N*2 x i32]
        // so the in-memory layout is exactly { u32 offset, u32 kind } per entry (8 bytes).
        let mut words: Vec<inkwell::values::IntValue<'ctx>> = Vec::with_capacity(heap.len() * 2);
        for (off, kind) in &heap {
            words.push(i32_ty.const_int(*off, false));
            words.push(i32_ty.const_int(*kind as u64, false));
        }
        let entries_arr = i32_ty.const_array(&words);
        let desc_ty = self.context.struct_type(&[i32_ty.into(), entries_arr.get_type().into()], false);
        let desc_val = self.context.const_struct(&[count_const.into(), entries_arr.into()], false);
        let global = self.module.add_global(desc_ty, None, &key);
        global.set_initializer(&desc_val);
        global.set_constant(true);
        // Plain named constant, no unnamed_addr — same reasoning as emit_capture_descriptor (avoids
        // the R_X86_64_32S link error from the mergeable .rodata.cstN section under PIE).
        global.as_pointer_value()
    }

    /// One row of a record's named descriptor as a key: name, offset, kind, and for a tagged slot the
    /// field's static type (every tagged field shares one kind, and two records that differ only in
    /// a tagged field's type must not share a descriptor).
    fn named_row_key(off: u64, k: &str, fty: &Type) -> String {
        let nk = Self::sealed_named_field_kind(fty).unwrap_or(0);
        let tagged = if Self::field_slot(fty).is_tagged() {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            format!("{}", fty.by_name()).hash(&mut h);
            format!("~{:x}", h.finish())
        } else {
            String::new()
        };
        format!("{}@{}#{}{}", k, off, nk, tagged)
    }

    /// The physical-layout key of a packed record, for the immutability analysis
    /// (`lin_ir::immut`). Two records the runtime may treat as one layout (`named_desc_same`: equal
    /// rows, nested record rows equal by content, a recursive nested row only by identity) have the
    /// same key, and so do two records that share a descriptor global: the key is the descriptor
    /// key's rows with a nested record spelled by its own layout key instead of its type. An array
    /// or map row carries no element type and every sum row is one class, as in `named_desc_same`'s
    /// content comparison (a sum row compares projector pointers, which this key does not model).
    pub fn record_layout_key(fields: &indexmap::IndexMap<String, Type>) -> String {
        fn go(fields: &indexmap::IndexMap<String, Type>, stack: &mut Vec<indexmap::IndexMap<String, Type>>) -> String {
            if let Some(d) = stack.iter().position(|f| Type::same_layout(f, fields)) {
                return format!("@{d}");
            }
            if stack.len() > 48 {
                return "@deep".to_string();
            }
            stack.push(fields.clone());
            let (offsets, _) = Codegen::sealed_offsets(fields);
            let mut by_offset: Vec<(u64, &String, &Type)> = offsets.into_iter().zip(fields).map(|(off, (k, t))| (off, k, t)).collect();
            by_offset.sort_by_key(|row| row.0);
            let rows: Vec<String> = by_offset
                .into_iter()
                .map(|(off, k, fty)| {
                    let row = Codegen::named_row_key(off, k, fty);
                    let nested = Codegen::sealed_fields(fty).cloned().or_else(|| Type::nullable_record_fields(fty));
                    match nested {
                        Some(nf) if !Codegen::field_slot(fty).is_tagged() => format!("{row}{}", go(&nf, stack)),
                        _ => row,
                    }
                })
                .collect();
            stack.pop();
            format!("{{{}}}", rows.join(","))
        }
        go(fields, &mut Vec::new())
    }

    /// Whether `fty` is a literal type, or a union of integer literals, held in a slot of the type that
    /// stores it, so that its row states the values it takes.
    fn is_literal_slot(fty: &Type) -> bool {
        matches!(fty, Type::StrLit(_) | Type::IntLit(_)) || (matches!(fty, Type::Union(_)) && fty.int_lit_storage().is_some())
    }

    /// Emit (and cache) the static NAMED full-field descriptor global for a sealed record (PERFORMANCE.md § Representation is determined by the type
    /// Stage 3b mechanism (i)) and return a pointer to it. UNLIKE `sealed_descriptor` (heap-only,
    /// nameless), this lists EVERY field — scalar and heap — with its NAME, struct-relative byte
    /// offset and `NKIND_*` code, so the runtime boxed reader (`lin_array_get_tagged`'s 0xFE branch)
    /// can materialize a keyed `LinObject` on demand. Format (PACKED, little-endian, byte-addressed —
    /// must match `lin_runtime::sealed::read_named_field`):
    /// ```text
    /// NamedDesc  = [ u32 field_count | NamedField * field_count ]
    /// NamedField = [ u32 offset | u32 nkind | u64 nested_named_desc_ptr | LinString{ u32 rc | u32 len | u64 hash | name_bytes } | pad-to-8 ]
    /// ```
    /// `nested_named_desc_ptr` is the nested record's NamedDesc (only for `NKIND_SEALED`; NULL else),
    /// making materialize recurse. Cached by the field (name, offset, kind) sequence so identical
    /// record types share one descriptor. Never NULL — a sealed array always carries a named desc.
    pub(crate) fn sealed_named_descriptor(&mut self, fields: &indexmap::IndexMap<String, Type>) -> inkwell::values::PointerValue<'ctx> {
        self.sealed_named_descriptor_of(fields, None)
    }

    /// [`Self::sealed_named_descriptor`] restricted to the `present` fields: the rows keep the offsets of the
    /// full layout but name only the fields the record actually carries. A record built into an anon-layout
    /// specialisation's widened layout from a narrower literal prints, serialises and reads by name as just
    /// those fields; the slots of the others stay zeroed and are never named.
    pub(crate) fn sealed_named_descriptor_of(
        &mut self,
        all_fields: &indexmap::IndexMap<String, Type>,
        present: Option<&std::collections::HashSet<String>>,
    ) -> inkwell::values::PointerValue<'ctx> {
        let layout = all_fields;
        let rows_map: indexmap::IndexMap<String, Type> = all_fields
            .iter()
            .filter(|(k, _)| present.is_none_or(|p| p.contains(k.as_str())))
            .map(|(k, t)| (k.clone(), t.clone()))
            .collect();
        let fields = &rows_map;
        let partial_suffix = match present {
            Some(_) => format!("__present_{}", fields.keys().cloned().collect::<Vec<_>>().join("_")),
            None => String::new(),
        };
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let i16_ty = self.context.i16_type();
        let i32_ty = self.context.i32_type();
        // Cache key: the per-field (name, offset, nkind) sequence (`named_row_key`), which the
        // immutability analysis' layout key is also built from (`record_layout_key`).
        let (offsets, _) = Self::sealed_offsets(all_fields);
        let key: String = format!(
            "__sealednameddesc_{}",
            all_fields.iter().zip(offsets).map(|((k, fty), off)| {
                // A NESTED record (or an array of records) row points at a nested descriptor, so the
                // nested layout (field ORDER included) is part of the key too: `{ "in": { "y", "x" } }`
                // and `{ "in": { "x", "y" } }` must not share one descriptor (the second type would
                // silently inherit the first's nested layout).
                // A list, map or union row carries the field's shape, so its type is part of the key.
                let nested = if Self::is_literal_slot(fty) || (matches!(fty, Type::Union(_)) && Self::field_slot(fty).is_tagged()) || !Self::field_slot(fty).is_tagged()
                    && (matches!(fty, Type::Object { .. } | Type::Array(_) | Type::FixedArray(_) | Type::Map { .. }) || Self::field_slot(fty) == FieldSlot::Ptr(PtrSlot::SumNode))
                    || Self::nullable_sealed_record_type(fty).is_some()
                {
                    use std::hash::{Hash, Hasher};
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    format!("{:?}", fty.by_name()).hash(&mut h);
                    format!("~{:x}", h.finish())
                } else if let Some(n) = Self::other_named_record(all_fields, fty) {
                    format!("~{}", n.0)
                } else {
                    String::new()
                };
                format!("{}{}", Self::named_row_key(off, k, fty), nested)
            }).collect::<Vec<_>>().join("__")
        ) + &partial_suffix;
        if let Some(g) = self.module.get_global(&key) {
            return g.as_pointer_value();
        }
        // `LIN_VERIFY_IMMUT`: the header pad word is 1 for a layout inferred immutable, and every
        // field write tests it. Descriptors that share this global share the layout key, so the
        // verdict is the same for all of them.
        let immut_flag: u64 = self.verify_immut.as_ref().is_some_and(|set| set.contains(&lin_ir::immut::record_node_key(&Self::record_layout_key(layout)))) as u64;
        // Declared before the nested descriptors are resolved, so a recursive type refers back to it.
        // Member TYPES do not depend on the pointer values, so null pointers fix the global's type.
        let row_count = fields.len();
        let desc_ty = {
            let mut tys: Vec<inkwell::types::BasicTypeEnum<'ctx>> = vec![i32_ty.into(), i32_ty.into()];
            let mut unused = Vec::new();
            for k in fields.keys() {
                tys.extend([i32_ty.into(), i32_ty.into(), ptr_ty.into()] as [inkwell::types::BasicTypeEnum<'ctx>; 3]);
                self.push_named_row_name(&mut unused, &mut tys, k);
            }
            self.context.struct_type(&tys, true) // PACKED
        };
        let global = self.module.add_global(desc_ty, None, &key);
        // `None` marks a nullable field naming THIS record (`next: T | Null` surviving as
        // `Union([Named(T), Null])`): it points back at this descriptor. A resolved nullable record
        // (`In | Null`) gets the inner record's descriptor via `nullable_sealed_record_type` (the
        // nested row is otherwise NULL and the runtime's boxed-element packer / materializer faults).
        let mut nested_ptrs: Vec<Option<inkwell::values::PointerValue<'ctx>>> = Vec::with_capacity(row_count);
        for fty in fields.values() {
            if Self::sealed_named_field_kind(fty) == Some(Self::NKIND_SEALED) {
                if let Some(nf) = Self::sealed_fields(fty).or_else(|| Self::nullable_sealed_record_type(fty)) {
                    let nf = nf.clone();
                    nested_ptrs.push(Some(self.sealed_named_descriptor(&nf)));
                    continue;
                }
                if Self::is_named_nullable_union(fty) {
                    let other = Self::other_named_record(all_fields, fty);
                    nested_ptrs.push(other.map(|(_, f)| self.sealed_named_descriptor(&f)));
                    continue;
                }
            }
            // A sum-typed row carries the per-type PROJECTOR (`LinMap* -> *SumNode`, +1) in its nested
            // slot: the runtime packs a `*SumNode` from a boxed source (a dynamic push / set of a record
            // into a packed array) by calling it. (`named_desc_same` compares it by pointer.)
            if Self::field_slot(fty) == FieldSlot::Ptr(PtrSlot::SumNode) {
                let proj = self.get_or_build_sumnode_projector(fty);
                nested_ptrs.push(Some(proj.as_global_value().as_pointer_value()));
                continue;
            }
            let shape = match fty {
                Type::Array(_) | Type::FixedArray(_) | Type::Map { .. } => self.shape_of(fty),
                Type::Union(_) if Self::field_slot(fty).is_tagged() => self.shape_of(fty),
                _ if Self::is_literal_slot(fty) => self.shape_of(fty),
                _ => None,
            };
            nested_ptrs.push(Some(shape.unwrap_or_else(|| ptr_ty.const_null())));
        }
        // Assemble the packed struct field-by-field so byte offsets are exact (no struct padding).
        //
        // 8-byte-alignment invariant (macOS ld64): the descriptor is a PACKED const global, but each
        // field row embeds a real `nested_named_desc_ptr` relocation. macOS's linker rejects a pointer
        // fixup whose final address is not 8-byte aligned ("ld: pointer not aligned"). To keep every
        // `nested` ptr 8-aligned we (a) align the global to 8, (b) pad the header to 8 bytes (u32
        // field_count + u32 pad) so the first row starts at a multiple of 8, and (c) pad each row to a
        // multiple of 8 so every subsequent row also starts 8-aligned. The ptr sits at row_start+8, so
        // it lands on an 8-byte boundary. The runtime reads the blob byte-by-byte (offset-walked, not
        // strided), so it is agnostic to this padding as long as it skips the header pad and rounds the
        // row stride up to 8 — see `read_named_field` / the `cur` init in `lin-runtime/src/sealed.rs`.
        let build = |self_ptr: inkwell::values::PointerValue<'ctx>| {
        let mut members: Vec<inkwell::values::BasicValueEnum<'ctx>> = Vec::new();
        let mut member_tys: Vec<inkwell::types::BasicTypeEnum<'ctx>> = Vec::new();
        // field_count (u32) + u32 pad → 8-byte header so the first row starts 8-aligned.
        members.push(i32_ty.const_int(fields.len() as u64, false).into());
        member_tys.push(i32_ty.into());
        members.push(i32_ty.const_int(immut_flag, false).into());
        member_tys.push(i32_ty.into());
        for ((k, fty), nested) in fields.iter().zip(nested_ptrs.iter()) {
            let nested = nested.unwrap_or(self_ptr);
            let (off, _) = Self::sealed_field_layout(layout, k);
            let mut nkind = Self::sealed_named_field_kind(fty).unwrap_or(0);
            if nkind == Self::NKIND_SEALED && Self::sealed_fields(fty).is_some() {
                nkind |= lin_common::tags::NKIND_NOT_NULL;
            }
            if !k.bytes().any(|b| b < 0x20 || b == b'"' || b == b'\\') {
                nkind |= lin_common::tags::NKIND_PLAIN_NAME;
            }
            // u32 offset
            members.push(i32_ty.const_int(off, false).into());
            member_tys.push(i32_ty.into());
            // u32 nkind
            members.push(i32_ty.const_int(nkind as u64, false).into());
            member_tys.push(i32_ty.into());
            // u64 nested_named_desc_ptr (a real pointer global, or NULL) — at row_start+8, kept aligned.
            members.push(nested.into());
            member_tys.push(ptr_ty.into());
            self.push_named_row_name(&mut members, &mut member_tys, k);
        }
        (members, member_tys)
        };
        let (members, _) = build(global.as_pointer_value());
        let desc_val = self.context.const_struct(&members, true);
        global.set_initializer(&desc_val);
        global.set_constant(true);
        global.set_alignment(8); // macOS ld64: pointer fixups in the blob must be 8-byte aligned.
        global.as_pointer_value()
    }

    /// The record a `Named(n) | Null` field refers to, where that is not the enclosing record
    /// (`enclosing`): a recursive type reached through an inline record or another type.
    fn other_named_record(
        enclosing: &indexmap::IndexMap<String, Type>,
        fty: &Type,
    ) -> Option<(String, indexmap::IndexMap<String, Type>)> {
        let Type::Union(ms) = fty else { return None };
        if !Self::is_named_nullable_union(fty) {
            return None;
        }
        let name = ms.iter().find_map(|m| if let Type::Named(n) = m { Some(n) } else { None })?;
        let fields = Type::nullable_record_fields(fty)?;
        (!Type::same_layout(&fields, enclosing)).then(|| (name.clone(), fields))
    }

    /// Append the field-name tail of a NamedField row: an inline immortal `LinString`
    /// `{ i32 IMMORTAL_RC | i32 len | i64 hash | name bytes }` (layout of `compile_string_lit`) padded
    /// so the row ends 8-aligned. The runtime uses the in-descriptor string directly as a map key,
    /// so field names are never interned at run time. Row content so far = 16 + 16 + name_len.
    fn push_named_row_name(
        &self,
        members: &mut Vec<inkwell::values::BasicValueEnum<'ctx>>,
        member_tys: &mut Vec<inkwell::types::BasicTypeEnum<'ctx>>,
        name: &str,
    ) {
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        members.push(i32_ty.const_int(0x8000_0000, false).into());
        member_tys.push(i32_ty.into());
        members.push(i32_ty.const_int(name.len() as u64, false).into());
        member_tys.push(i32_ty.into());
        members.push(i64_ty.const_int(lin_common::hash::hash_word(name.as_bytes()), false).into());
        member_tys.push(i64_ty.into());
        let bytes: Vec<inkwell::values::IntValue<'ctx>> =
            name.bytes().map(|b| i8_ty.const_int(b as u64, false)).collect();
        let name_arr = i8_ty.const_array(&bytes);
        member_tys.push(name_arr.get_type().into());
        members.push(name_arr.into());
        let pad_len = (8 - ((32 + name.len()) % 8)) % 8;
        if pad_len > 0 {
            let pad_arr = i8_ty.const_array(&(0..pad_len).map(|_| i8_ty.const_int(0, false)).collect::<Vec<_>>());
            member_tys.push(pad_arr.get_type().into());
            members.push(pad_arr.into());
        }
    }

    /// The NamedDesc of one sum variant's payload, with each row at the field's offset INSIDE THE NODE
    /// (`sumnode_field_offset`), read by `lin_sumnode_get_field` / `lin_sumnode_set_field`. A recursive
    /// or nullable sum child is an 8-byte `*SumNode` slot (`NKIND_SUMNODE`: readable, not writable by
    /// name). A field with no named-descriptor kind has no row.
    fn sumnode_variant_field_table(
        &mut self,
        payload: &indexmap::IndexMap<String, Type>,
        self_name: Option<&str>,
    ) -> Option<inkwell::values::PointerValue<'ctx>> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let i16_ty = self.context.i16_type();
        let i32_ty = self.context.i32_type();
        let mut rows: Vec<(String, u64, u32, inkwell::values::PointerValue<'ctx>)> = Vec::new();
        for (k, fty) in payload.iter() {
            let is_sum_child = self_name.is_some_and(|n| Self::is_sum_recursive_child(fty, n))
                || matches!(fty, Type::Named(n) if Type::is_sum_alias_name(n))
                || Type::nullable_sum(fty).is_some()
                || Self::is_nullable_sum_alias_ref(fty);
            // A field with no named kind is left out of the table: the runtime reads it through the
            // materialised map and refuses to write it, without affecting the variant's other fields.
            let Some(kind) = (if is_sum_child { Some(Self::NKIND_SUMNODE) } else { Self::sealed_named_field_kind(fty) }) else {
                continue;
            };
            let nested = if kind == Self::NKIND_SEALED {
                let Some(nf) = Self::sealed_fields(fty).or_else(|| Self::nullable_sealed_record_type(fty)).cloned() else {
                    continue;
                };
                self.sealed_named_descriptor(&nf)
            } else {
                ptr_ty.const_null()
            };
            rows.push((k.clone(), Self::sumnode_field_offset(payload, k), kind, nested));
        }
        if rows.is_empty() {
            return None;
        }
        let key = format!(
            "__sumvariantfields_{}",
            rows.iter().map(|(k, o, n, p)| format!("{}@{}#{}~{:?}", k, o, n, p.get_name())).collect::<Vec<_>>().join("__")
        );
        if let Some(g) = self.module.get_global(&key) {
            return Some(g.as_pointer_value());
        }
        let mut members: Vec<inkwell::values::BasicValueEnum<'ctx>> = Vec::new();
        let mut member_tys: Vec<inkwell::types::BasicTypeEnum<'ctx>> = Vec::new();
        members.push(i32_ty.const_int(rows.len() as u64, false).into());
        member_tys.push(i32_ty.into());
        members.push(i32_ty.const_int(0, false).into());
        member_tys.push(i32_ty.into());
        for (k, off, nkind, nested) in &rows {
            members.push(i32_ty.const_int(*off, false).into());
            member_tys.push(i32_ty.into());
            members.push(i32_ty.const_int(*nkind as u64, false).into());
            member_tys.push(i32_ty.into());
            members.push((*nested).into());
            member_tys.push(ptr_ty.into());
            self.push_named_row_name(&mut members, &mut member_tys, k);
        }
        let desc_ty = self.context.struct_type(&member_tys, true);
        let global = self.module.add_global(desc_ty, None, &key);
        global.set_initializer(&self.context.const_struct(&members, true));
        global.set_constant(true);
        global.set_alignment(8);
        Some(global.as_pointer_value())
    }

    /// The heap slots of each variant of a sum type, in declaration (tag) order: `(offset, kind,
    /// self_recursive, field type)`. `kind` is the SumDesc kind (a non-recursive sum field also uses
    /// `KIND_SUMNODE`); `self_recursive` marks a child of the sum type itself. The single source for
    /// both the SumDesc table and the generated per-type drop function. `None` when `sum_ty` is not
    /// a sum type.
    pub(crate) fn sumnode_variant_heap_slots(sum_ty: &Type) -> Option<Vec<Vec<(u64, u32, bool, Type)>>> {
        let canon = Type::sum_canon(sum_ty);
        let sum_ty = &canon;
        let disc_key = Self::sum_type_discriminant(sum_ty)?;
        let self_name = Self::sum_recursive_self_name(sum_ty);
        let variants = match sum_ty {
            Type::Union(vs) => vs,
            _ => return None,
        };
        let mut per_variant: Vec<Vec<(u64, u32, bool, Type)>> = Vec::with_capacity(variants.len());
        for v in variants {
            let mut heap: Vec<(u64, u32, bool, Type)> = Vec::new();
            if let Type::Object { fields, .. } = v {
                let payload = Self::sumnode_variant_payload_fields(fields, &disc_key);
                for (k, fty) in payload.iter() {
                    let is_recursive = self_name
                        .as_deref()
                        .is_some_and(|n| Self::is_sum_recursive_child(fty, n));
                    if is_recursive {
                        heap.push((Self::sumnode_field_offset(&payload, k), Self::KIND_SUMNODE, true, fty.clone()));
                    } else if let Some(kind) = Self::field_slot(fty).heap_kind() {
                        // `heap_kind()` returns KIND_SUMNODE_FIELD (5) for a non-recursive sum-type
                        // field, valid only in sealed descriptors; a SumDesc walk only understands
                        // kinds 1-4 and 7, so a sum field is recorded as KIND_SUMNODE (4).
                        // A map's `KIND_MAP` (4) would alias `KIND_SUMNODE`, so it gets its own SumDesc kind.
                        let sumdesc_kind = match kind {
                            Self::KIND_SUMNODE_FIELD => Self::KIND_SUMNODE,
                            Self::KIND_MAP => Self::KIND_VARIANT_MAP,
                            other => other,
                        };
                        heap.push((Self::sumnode_field_offset(&payload, k), sumdesc_kind, false, fty.clone()));
                    }
                }
            }
            per_variant.push(heap);
        }
        Some(per_variant)
    }

    /// Emit (and cache) the static `SumDesc` global for a sum type and return a pointer to it (NULL
    /// pointer constant when NO variant has a heap/recursive field — a Stage-1 scalar-only sum type,
    /// whose drop is a pure refcount decrement + free). The descriptor is the variant-indexed
    /// heap-field table the runtime drop walk (`lin_sumnode_release`) reads:
    /// ```text
    /// SumDesc     = [ u32 variant_count | VariantDesc * variant_count ]
    /// VariantDesc = [ u32 heap_field_count | { u32 byte_offset, u32 kind } * heap_field_count ]
    /// ```
    /// Stage 2: the only heap fields are RECURSIVE children (`KIND_SUMNODE` = a `*SumNode` slot the
    /// drop walk recurses into). Variant order matches the union's declaration order (the inline tag
    /// indexes it). Cached by the sum type's `Debug` shape so identical sum types share one descriptor.
    pub(crate) fn sumnode_descriptor(&mut self, sum_ty: &Type) -> inkwell::values::PointerValue<'ctx> {
        let canon = Type::sum_canon(sum_ty);
        let sum_ty = &canon;
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i32_ty = self.context.i32_type();
        let per_variant: Vec<Vec<(u64, u32)>> = match Self::sumnode_variant_heap_slots(sum_ty) {
            Some(pv) => pv
                .into_iter()
                .map(|v| v.into_iter().map(|(o, k, _, _)| (o, k)).collect())
                .collect(),
            None => return ptr_ty.const_null(),
        };
        let disc_key = Self::sum_type_discriminant(sum_ty).expect("sum type has a discriminant");
        let self_name = Self::sum_recursive_self_name(sum_ty);
        let variants = match sum_ty {
            Type::Union(vs) => vs,
            _ => return ptr_ty.const_null(),
        };
        // SumDesc layout (keep-packed-through-record-fields extension): the descriptor now ALWAYS
        // begins with an 8-byte MATERIALIZER fn-ptr (`*SumNode -> *LinObject`, the per-type
        // `lin_summat_<key>`), so the runtime can materialize a kept-packed `TAG_SUMNODE` slot that
        // escaped a record field into the type-erased dynamic domain (toString/eq/json — where codegen
        // has lost the sum type). The heap-field drop table follows, its `variant_count` now read at
        // BYTE OFFSET 16 (after the two ptrs). The descriptor is ALWAYS emitted (non-null) — even a
        // scalar-only sum type needs the materializer ptr; its heap-field table is just all-empty
        // (every per-variant heap_count = 0), so the drop walk is still a no-op for it.
        //   SumDesc = [ u64 matfn_ptr | u64 variant_fields_ptr | u32 variant_count | VariantDesc * variant_count ]
        //   VariantDesc = [ u32 heap_field_count | { u32 byte_offset, u32 kind } * heap_field_count ]
        // Build the trailing i32 table.
        let mut words: Vec<inkwell::values::IntValue<'ctx>> = Vec::new();
        words.push(i32_ty.const_int(per_variant.len() as u64, false)); // variant_count
        for heap in &per_variant {
            words.push(i32_ty.const_int(heap.len() as u64, false)); // heap_field_count
            for (off, kind) in heap {
                words.push(i32_ty.const_int(*off, false));
                words.push(i32_ty.const_int(*kind as u64, false));
            }
        }
        // Cache key: the full word sequence + the sum type's shape (the matfn is a deterministic
        // function of the shape, so two identical sum types share one descriptor + materializer).
        let key: String = format!(
            "__sumdesc_{:x}_{}",
            Self::sum_layout_hash(sum_ty),
            words.iter().map(|w| w.get_zero_extended_constant().unwrap_or(0).to_string()).collect::<Vec<_>>().join("_")
        );
        if let Some(g) = self.module.get_global(&key) {
            return g.as_pointer_value();
        }
        // The global is declared before its pieces are built: the materializer / field tables can
        // reach this descriptor again (a recursive sum), and the cache lookup above must find it.
        let arr_ty = i32_ty.array_type(words.len() as u32);
        let struct_ty = self.context.struct_type(&[ptr_ty.into(), ptr_ty.into(), arr_ty.into()], false);
        let global = self.module.add_global(struct_ty, None, &key);
        global.set_constant(true);
        // Build the materializer fn-ptr (it positions the builder elsewhere; the descriptor is a const
        // global so insertion point does not matter, but the materializer must exist).
        let matfn = self.get_or_build_sumnode_materializer(sum_ty, true);
        let matfn_ptr = matfn.as_global_value().as_pointer_value();
        // Per-variant payload field tables (a sealed NamedDesc whose offsets are the node's own
        // payload offsets), read by the runtime to get / set a payload field by name. A variant whose
        // payload cannot be described that way gets a null entry and the runtime falls back.
        let mut vfields: Vec<inkwell::values::PointerValue<'ctx>> = Vec::with_capacity(variants.len());
        for v in variants {
            let mut entry = ptr_ty.const_null();
            if let Type::Object { fields, .. } = v {
                let payload = Self::sumnode_variant_payload_fields(fields, &disc_key);
                if !payload.is_empty() {
                    if let Some(t) = self.sumnode_variant_field_table(&payload, self_name.as_deref()) {
                        entry = t;
                    }
                }
            }
            vfields.push(entry);
        }
        // The table also names the discriminant (it is not a payload field, so no NamedDesc row has
        // it): `[disc_key | NamedDesc * N | disc_value * N | projector]`, the names immortal string literals.
        let mut vtab_entries: Vec<inkwell::values::PointerValue<'ctx>> = Vec::with_capacity(1 + 2 * variants.len());
        vtab_entries.push(self.compile_string_lit(&disc_key).into_pointer_value());
        vtab_entries.extend(vfields.iter().copied());
        for v in variants.iter() {
            let val = match v {
                Type::Object { fields, .. } => match fields.get(&disc_key) {
                    Some(Type::StrLit(s)) => s.clone(),
                    _ => String::new(),
                },
                _ => String::new(),
            };
            vtab_entries.push(self.compile_string_lit(&val).into_pointer_value());
        }
        // The projector rebuilds a node from a map: the runtime's fallback for a by-name write that has
        // no in-place slot writer.
        let projector = self.get_or_build_sumnode_projector(sum_ty);
        vtab_entries.push(projector.as_global_value().as_pointer_value());
        // One more entry, non-null when `LIN_VERIFY_IMMUT` is on and the sum is inferred immutable.
        let sum_immut = self.verify_immut.as_ref().is_some_and(|set| set.contains(&lin_ir::immut::sum_key(sum_ty, Self::record_layout_key)));
        vtab_entries.push(if sum_immut { projector.as_global_value().as_pointer_value() } else { ptr_ty.const_null() });
        let vfields = vtab_entries;
        let vtab_arr_ty = ptr_ty.array_type(vfields.len() as u32);
        let vtab_init = ptr_ty.const_array(&vfields);
        let vtab = self.module.add_global(vtab_arr_ty, None, &format!("{}_vf", key));
        vtab.set_initializer(&vtab_init);
        vtab.set_constant(true);
        let arr = i32_ty.const_array(&words);
        let init = struct_ty.const_named_struct(&[matfn_ptr.into(), vtab.as_pointer_value().into(), arr.into()]);
        global.set_initializer(&init);
        global.as_pointer_value()
    }

    /// Allocate a fresh sealed record (carrying its field descriptor) and store each field by
    /// offset. `field_vals` are (name, value, value_ty, already_owned) in any order. Returns the
    /// struct ptr (+1 owned). Scalar fields need no RC. Each HEAP field's payload must end up owned
    /// by the struct (+1):
    ///   - `already_owned == true`: the value is a FRESH +1 the caller transfers into the struct
    ///     (e.g. a projection/materialization the caller produced). Store verbatim, NO retain.
    ///   - `already_owned == false`: the value is a BORROWED reference (owned by the caller's temp,
    ///     released at the caller's scope exit). The struct RETAINS it to own its own +1 (mirroring
    ///     the boxed-object inline construction's per-field `lin_rc_retain`).
    /// This explicit flag replaces a fragile representation-difference guess — the caller knows the
    /// ownership of each value it hands in, and getting it wrong is the exact UAF/leak bug class.
    /// Sealed-records Stage 4: construct an ALL-SCALAR sealed record on the STACK. The escape
    /// analysis (`lin_ir::escape`) proved this construction never escapes its frame, so instead of
    /// `lin_sealed_alloc` (heap + refcount) we use a function-ENTRY-BLOCK `alloca`.
    ///
    /// Two soundness-critical properties:
    ///  1. **Entry-block alloca, reused per iteration.** The `alloca` is emitted at the START of the
    ///     function's entry block, NOT at the (loop-body) construction site. So in a TCO loop the
    ///     SAME stack slot is reused every iteration — the stack does NOT grow per iteration (a fresh
    ///     in-loop alloca would be a stack overflow at high N). All of the record's field values are
    ///     already computed into SSA temps before this instruction (MakeObject takes field temps), so
    ///     overwriting the slot with the new iteration's values cannot corrupt the reads that
    ///     produced them.
    ///  2. **Immortal refcount → RC is inert (defense-in-depth).** With RC-emission suppression the
    ///     lowerer omits Retain/Release on this value entirely, so the alloca can SROA-promote to
    ///     registers. As a belt-and-braces guard the header refcount is still initialised to the
    ///     immortal sentinel (`>= IMMORTAL_RC`), so any `lin_rc_retain` / `lin_sealed_release` that
    ///     DOES slip through (e.g. via a path the suppression missed) is a runtime no-op — a stack
    ///     pointer is NEVER passed to `dealloc`.
    ///
    /// Scalar-only: every field is stored inline by offset; no heap field, no descriptor, no
    /// per-field retain. `desc_ptr` (header offset 8) is left NULL (no heap fields to walk on drop).
    pub(crate) fn sealed_construct_stack(
        &mut self,
        fields: &indexmap::IndexMap<String, Type>,
        field_vals: &[(String, BasicValueEnum<'ctx>, Type, bool)],
        llvm_fn: inkwell::values::FunctionValue<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        let total = Self::sealed_struct_size(fields);
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let i8_ty = self.context.i8_type();

        // Emit the alloca at the start of the function's entry block (the standard LLVM idiom) so it
        // is allocated ONCE per call and reused across every TCO loop iteration. Save/restore the
        // builder position around it.
        let saved = self.builder.get_insert_block();
        let entry = llvm_fn.get_first_basic_block().expect("function has an entry block");
        match entry.get_first_instruction() {
            Some(first) => self.builder.position_before(&first),
            None => self.builder.position_at_end(entry),
        }
        // Allocate as `[N x i64]` (NOT `[total x i8]`) so the slot is 8-ALIGNED — the i64/f64 field
        // loads/stores at 8-aligned offsets must not be under-aligned (a misaligned 8-byte access is
        // LLVM UB and faults on stricter arches, e.g. arm64). `total` is always an 8-byte multiple
        // (`sealed_struct_size` pads to 8), so the division is exact.
        debug_assert_eq!(total % 8, 0, "sealed struct size must be 8-padded");
        let slot_ty = i64_ty.array_type((total / 8) as u32);
        let obj = self.builder.alloca(slot_ty, "sealed_stack");
        // Restore to the construction site for the header/field stores.
        if let Some(bb) = saved {
            self.builder.position_at_end(bb);
        }

        // Header: rc @ 0 = IMMORTAL_RC, size @ 4 = total, desc_ptr @ 8 = NULL,
        // named_desc_ptr @ 16 = static named descriptor (Stage 6a: needed so lin_box_record on
        // this stack-alloc produces a TAG_RECORD that lin_record_get_field can service).
        let rc_p = unsafe { self.builder.gep(i8_ty, obj, &[i64_ty.const_int(0, false)], "sealed_stk_rc") };
        self.builder.store(rc_p, i32_ty.const_int(Self::STACK_RECORD_RC as u64, false));
        let sz_p = unsafe { self.builder.gep(i8_ty, obj, &[i64_ty.const_int(4, false)], "sealed_stk_sz") };
        self.builder.store(sz_p, i32_ty.const_int(total, false));
        let desc_p = unsafe { self.builder.gep(i8_ty, obj, &[i64_ty.const_int(8, false)], "sealed_stk_desc") };
        self.builder.store(desc_p, self.context.ptr_type(AddressSpace::default()).const_null());
        // Stage 6a: write the named descriptor at header offset 16. Without this write,
        // `lin_box_record` called on this stack frame produces a TAG_RECORD box whose
        // `lin_record_get_field` reads garbage at offset 16 → UAF/crash.
        let named_desc = self.sealed_named_descriptor(fields);
        let named_desc_p = unsafe { self.builder.gep(i8_ty, obj, &[i64_ty.const_int(16, false)], "sealed_stk_nmd") };
        self.builder.store(named_desc_p, named_desc);

        // Fields: all scalars, stored inline by offset. No coerce (scalar field type == value type
        // under this gate), no retain. Skip any width-subtyping EXTRA field not in the declared
        // sealed shape (see `sealed_construct`).
        for (name, val, _val_ty, _already_owned) in field_vals {
            if !fields.contains_key(name) {
                continue;
            }
            let (offset, _) = Self::sealed_field_layout(fields, name);
            let fld_ty = fields.get(name).cloned().unwrap_or(Type::Null);
            let p = unsafe {
                self.builder.gep(i8_ty, obj, &[i64_ty.const_int(offset, false)], "sealed_stk_set_p")
            };
            // Pure IntLit-union: incoming value may be a TaggedVal* (pointer) from Union context;
            // unbox to i32 for the i32 scalar slot.
            if fld_ty.is_pure_int_lit_union() && val.is_pointer_value() {
                let i32_val = self.builder.call(self.rt.unbox_int32, &[(*val).into()], "ilu_stk_unbox")
                    .try_as_basic_value().unwrap_basic();
                self.builder.store(p, i32_val);
            } else {
                self.builder.store(p, *val);
            }
        }
        obj.into()
    }

    /// THE record-slot store (simplification stage 8): put `val` (static type `val_ty`) into the field
    /// slot at `slot_ptr` whose declared type is `fld_ty`. Both a literal's construction (`sealed_construct`,
    /// slots start empty) and a field write (`compile_ir_field_set`, slots hold a value to replace) go
    /// through here, so the packed-vs-boxed boundary rules live in one place:
    ///
    /// - `Tagged` slot: the slot copies + retains (`lin_tagged_slot_set`); an anonymous-object slot is read
    ///   back as a `LinMap`, so a boxed record is normalised to a map first. An OWNED `val` is released.
    /// - `Ptr`/`Scalar` slot: a value whose representation differs is coerced into the field's layout
    ///   (a fresh +1, except a union-to-concrete-heap unbox which BORROWS from the source box); the slot
    ///   takes its own reference whenever the stored pointer is not an owned +1 (retained BEFORE the old
    ///   value is released, so a self-assignment cannot free the value in between).
    pub(crate) fn store_field_slot(
        &mut self,
        slot_ptr: inkwell::values::PointerValue<'ctx>,
        fld_ty: &Type,
        val: BasicValueEnum<'ctx>,
        val_ty: &Type,
        how: SlotStore,
    ) {
        let slot = Self::field_slot(fld_ty);
        if slot == FieldSlot::Tagged {
            if matches!(fld_ty, Type::Object { .. }) && Self::is_union_type(val_ty) && val.is_pointer_value() && !how.raw_nullable_record {
                let as_map = self.builder.call(self.rt.map_force, &[val.into()], "ts_force_map")
                    .try_as_basic_value().unwrap_basic();
                self.emit_tagged_slot_store(slot_ptr, as_map, fld_ty, false);
                self.builder.call(self.rt.map_release, &[as_map.into()], "");
            } else {
                self.emit_tagged_slot_store(slot_ptr, val, val_ty, how.raw_nullable_record);
            }
            if how.owned {
                self.emit_release(val, val_ty);
            }
            return;
        }
        // Pure IntLit-union: the physical slot is i32; an incoming `TaggedVal*` is unboxed first.
        if fld_ty.is_pure_int_lit_union() && val.is_pointer_value() {
            let i32_val = self.builder.call(self.rt.unbox_int32, &[val.into()], "ilu_set_unbox")
                .try_as_basic_value().unwrap_basic();
            self.builder.store(slot_ptr, i32_val);
            if how.owned {
                self.emit_release(val, val_ty);
            }
            return;
        }
        // `Type` equality IGNORES the `sealed` flag, so use the representation-aware test: an unsealed
        // `{x,y}` literal must be PROJECTED into a nested packed field, never stored as a boxed map.
        let repr_change = self.sealed_repr_differs(val_ty, fld_ty);
        let boxed_into_nullable_record = repr_change
            && !how.raw_nullable_record
            && val.is_pointer_value()
            && (Self::nullable_sealed_record_type(fld_ty).is_some()
                || (Self::is_named_nullable_union(fld_ty)
                    && Self::nullable_sealed_record_type(val_ty).is_none()
                    && !Self::is_named_nullable_union(val_ty)))
            && (Self::is_union_type(val_ty) || matches!(val_ty, Type::TypeVar(_)));
        let stored = if boxed_into_nullable_record {
            // A boxed union / AnyVal value into a raw nullable-record slot: project it (null-guarded, a
            // fresh +1). The repr-less `compile_ir_coerce` carries the box through unchanged, which
            // would store a `TaggedVal*` where the slot holds a sealed-struct pointer. A recursive
            // record's `Named | Null` field is such a slot too: an `if` merging two differently
            // ordered aliases (`Node | Null | NodeR`) is a boxed union stored into it (#547). A raw nullable
            // record value there is not a box: it keeps the re-projection below.
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            self.project_into_nullable_record(val, val_ty, fld_ty, llvm_fn).unwrap_or(val)
        } else if repr_change {
            self.compile_ir_coerce(val, val_ty, fld_ty)
        } else {
            val
        };
        if fld_ty.is_pure_int_lit_union() && stored.is_pointer_value() {
            let i32_val = self.builder.call(self.rt.unbox_int32, &[stored.into()], "ilu_con_unbox")
                .try_as_basic_value().unwrap_basic();
            self.builder.store(slot_ptr, i32_val);
            // An owned source box is consumed by the unbox (a coerce that returns the same pointer
            // must not be released twice, so only the source is released here).
            if how.owned {
                self.emit_release(val, val_ty);
            }
            return;
        }
        if !slot.is_heap() {
            debug_assert!(
                !stored.is_int_value() || u64::from(stored.into_int_value().get_type().get_bit_width().div_ceil(8)) == Self::sealed_slot_size(fld_ty),
                "a value wider or narrower than the slot of `{fld_ty}` is stored into it"
            );
            self.builder.store(slot_ptr, stored);
            return;
        }
        // The conversion table states what the conversion's result owns: only a crossing that really
        // BORROWS (a union/AnyVal unboxed to a concrete heap value, which aliases the source box's
        // payload) leaves the slot to take its own reference. Every other repr change (projection,
        // restride, `to_map`, nullable-record project) already returns a fresh +1.
        let coerce_borrowed = repr_change
            && matches!(lin_ir::conv_convert(val_ty, fld_ty), Some(p) if p.result == lin_ir::Ownership::Borrowed);
        // A change of type that left the pointer alone made nothing new to own.
        let converted = repr_change && stored != val;
        let owned = (how.owned || converted) && !coerce_borrowed;
        if !owned && stored.is_pointer_value() {
            self.emit_rc_retain_inline(stored.into_pointer_value());
        }
        if how.replace_old {
            let ptr_ty = self.context.ptr_type(AddressSpace::default());
            let old = self.builder.load(ptr_ty, slot_ptr, "sealed_set_old");
            if slot == FieldSlot::Ptr(PtrSlot::Sealed) {
                // A nested or nullable sealed-record field holds a raw sealed-struct pointer, possibly
                // null. Release it as the runtime's own field drop does (`release_ptr_slot`, sealed
                // kind): `lin_sealed_release_self` is null-safe and walks the record's heap fields.
                // The type-dispatched release sent a self-recursive `Named | Null` field to
                // `lin_tagged_release`, which freed the shell but none of its fields (#524).
                let f = self.get_or_declare_fn("lin_sealed_release_self",
                    self.context.void_type().fn_type(&[ptr_ty.into()], false));
                self.builder.call(f, &[old.into()], "");
            } else {
                // A SumNode field holds a raw `*SumNode`, NOT a `*TaggedVal`: releasing it as a union
                // would read offset 0 as a tag byte (wrong-tag dealloc).
                let fld_repr = if slot == FieldSlot::Ptr(PtrSlot::SumNode) {
                    lin_ir::repr::Repr::Packed(lin_ir::repr::Layout::SumNode { sum_ty: fld_ty.clone() })
                } else {
                    lin_ir::repr::Repr::boxed_opaque()
                };
                self.emit_release_repr(old, fld_ty, &fld_repr);
            }
        }
        self.builder.store(slot_ptr, stored);
    }

    /// Allocate a block of `size` bytes from the `lin_obj` allocation family and initialise every
    /// byte of it inline: the header (rc = 1 @ 0, size @ 4, heap descriptor @ 8; a sealed record also
    /// stores its named descriptor @ 16) and zero for every byte of the payload that `plain_slots`
    /// (`(offset, size)` slots the caller is about to overwrite with a plain store) does not cover.
    ///
    /// The block is not zeroed by the allocator, so nothing may read it before the caller's stores
    /// complete. Between this call and the last slot store the construction may retain or release
    /// OTHER objects and convert the incoming values, but the new block itself is never read,
    /// released or walked. A tagged slot reads its old content on store, so it must not be in `plain_slots`.
    fn alloc_obj_inline_header(
        &mut self,
        size: u64,
        heap_desc: inkwell::values::PointerValue<'ctx>,
        named_desc: Option<inkwell::values::PointerValue<'ctx>>,
        plain_slots: &[(u64, u64)],
        name: &str,
        dest: Option<inkwell::values::PointerValue<'ctx>>,
    ) -> inkwell::values::PointerValue<'ctx> {
        let i64_ty = self.context.i64_type();
        let i32_ty = self.context.i32_type();
        let i8_ty = self.context.i8_type();
        // A `dest` is caller-provided stack storage (destination-passing records): its header size is 0,
        // which marks the block as not freeable (the generated drop skips the free).
        let obj = match dest {
            Some(d) => d,
            None => self.builder.call(self.rt.obj_alloc, &[i64_ty.const_int(size, false).into()], name)
                .try_as_basic_value().unwrap_basic().into_pointer_value(),
        };
        self.builder.store(obj, i32_ty.const_int(1, false));
        let size_p = unsafe { self.builder.gep(i8_ty, obj, &[i64_ty.const_int(4, false)], "obj_size_p") };
        self.builder.store(size_p, i32_ty.const_int(if dest.is_some() { 0 } else { size }, false));
        let hd_p = unsafe { self.builder.gep(i8_ty, obj, &[i64_ty.const_int(8, false)], "obj_hdesc_p") };
        self.builder.store(hd_p, heap_desc);
        let mut covered: Vec<(u64, u64)> = vec![(0, 4), (4, 4), (8, 8)];
        if let Some(named_desc) = named_desc {
            let nd_p = unsafe { self.builder.gep(i8_ty, obj, &[i64_ty.const_int(16, false)], "obj_ndesc_p") };
            self.builder.store(nd_p, named_desc);
            covered.push((16, 8));
        }
        covered.extend_from_slice(plain_slots);
        covered.sort_unstable();
        let mut at = 0u64;
        for (off, sz) in covered {
            if off > at {
                self.zero_obj_bytes(obj, at, off);
            }
            at = at.max(off + sz);
        }
        if at < size {
            self.zero_obj_bytes(obj, at, size);
        }
        obj
    }

    /// Store zero over bytes `[from, to)` of `obj` in the widest aligned pieces.
    fn zero_obj_bytes(&mut self, obj: inkwell::values::PointerValue<'ctx>, mut from: u64, to: u64) {
        let i64_ty = self.context.i64_type();
        let i8_ty = self.context.i8_type();
        while from < to {
            let width = [8u64, 4, 2, 1].into_iter().find(|w| from % w == 0 && from + w <= to).unwrap();
            let p = unsafe { self.builder.gep(i8_ty, obj, &[i64_ty.const_int(from, false)], "obj_zero_p") };
            let zero = match width {
                8 => self.context.i64_type().const_zero(),
                4 => self.context.i32_type().const_zero(),
                2 => self.context.i16_type().const_zero(),
                _ => self.context.i8_type().const_zero(),
            };
            self.builder.store(p, zero);
            from += width;
        }
    }

    /// A record literal whose every field is a compile-time constant, of a layout no instruction of
    /// the program writes (`lin_ir::immut`), is one immortal global instead of an allocation per
    /// evaluation: its reference count is `IMMORTAL_RC`, so retain and release are no-ops and it is
    /// never freed. The header keeps the real size, which a cross-thread transfer copies by.
    /// Fields are scalars, string literals (themselves
    /// immortal globals) and nested records of this kind. Returns `None` for anything else.
    pub(crate) fn static_record(
        &mut self,
        fields: &indexmap::IndexMap<String, Type>,
        field_vals: &[(String, BasicValueEnum<'ctx>, Type, bool)],
    ) -> Option<BasicValueEnum<'ctx>> {
        if field_vals.len() != fields.len() {
            return None;
        }
        let ctx = self.context;
        let i8_ty = ctx.i8_type();
        let mut members: Vec<inkwell::values::BasicValueEnum<'ctx>> = Vec::new();
        let mut key = Self::record_layout_key(fields);
        let mut offset = Self::SEALED_HEADER;
        let pad_to = |members: &mut Vec<inkwell::values::BasicValueEnum<'ctx>>, offset: &mut u64, to: u64| {
            if to > *offset {
                members.push(i8_ty.array_type((to - *offset) as u32).const_zero().into());
                *offset = to;
            }
        };
        members.push(ctx.i32_type().const_int(Self::SEALED_IMMORTAL_RC as u64, false).into());
        members.push(ctx.i32_type().const_int(Self::sealed_struct_size(fields), false).into());
        members.push(self.sealed_descriptor(fields).into());
        members.push(self.sealed_named_descriptor(fields).into());
        let (offsets, total) = Self::sealed_offsets(fields);
        let mut placed: Vec<(u64, &String, &Type)> = offsets.iter().zip(fields).map(|(&at, (name, fty))| (at, name, fty)).collect();
        placed.sort_by_key(|p| p.0);
        for (at, name, fty) in placed {
            let (_, val, val_ty, _) = field_vals.iter().find(|(n, ..)| n == name)?;
            let size = Self::sealed_slot_size(fty);
            pad_to(&mut members, &mut offset, at);
            let member: BasicValueEnum<'ctx> = match Self::field_slot(fty) {
                FieldSlot::Scalar if !fty.is_pure_int_lit_union() && (fty.bit_width().is_some() || matches!(fty, Type::Bool)) => {
                    if val.is_int_value() {
                        let iv = val.into_int_value();
                        let w = iv.get_type().get_bit_width();
                        if !(w as u64 == size * 8 || (w == 1 && size == 1)) || !fty.is_integer() && !matches!(fty, Type::Bool) {
                            return None;
                        }
                        let c = iv.get_zero_extended_constant()?;
                        match size {
                            1 => ctx.i8_type(),
                            2 => ctx.i16_type(),
                            4 => ctx.i32_type(),
                            _ => ctx.i64_type(),
                        }
                        .const_int(c, false)
                        .into()
                    } else if val.is_float_value() {
                        let (c, _) = val.into_float_value().get_constant()?;
                        match fty {
                            Type::Float64 if size == 8 => ctx.f64_type().const_float(c).into(),
                            Type::Float32 if size == 4 => ctx.f32_type().const_float(c).into(),
                            _ => return None,
                        }
                    } else {
                        return None;
                    }
                }
                FieldSlot::Ptr(PtrSlot::Str) => {
                    let p = val.is_pointer_value().then(|| val.into_pointer_value())?;
                    if !self.str_literal_contents.borrow().contains_key(&p) {
                        return None;
                    }
                    p.into()
                }
                FieldSlot::Ptr(PtrSlot::Sealed) if Self::sealed_fields(fty).is_some() => {
                    let p = val.is_pointer_value().then(|| val.into_pointer_value())?;
                    if !self.static_record_ptrs.borrow().contains(&p) || self.sealed_repr_differs(val_ty, fty) {
                        return None;
                    }
                    p.into()
                }
                _ => return None,
            };
            key.push_str(&format!("|{name}={:?}", inkwell::values::AsValueRef::as_value_ref(&member)));
            members.push(member);
            offset = at + size;
        }
        pad_to(&mut members, &mut offset, total);
        if let Some(&p) = self.static_record_globals.borrow().get(&key) {
            return Some(p.into());
        }
        let init = ctx.const_struct(&members, true);
        let global = self.module.add_global(init.get_type(), None, "static_record");
        global.set_constant(true);
        global.set_initializer(&init);
        global.set_linkage(inkwell::module::Linkage::Internal);
        global.set_alignment(8);
        let ptr = global.as_pointer_value();
        self.static_record_globals.borrow_mut().insert(key, ptr);
        self.static_record_ptrs.borrow_mut().insert(ptr);
        Some(ptr.into())
    }

    /// The immortal global node of the variant `disc` of `sum_ty` when that variant has no field but
    /// its discriminant: nothing in a sum type no instruction of the program writes
    /// (`lin_ir::immut`) can change it, so every evaluation of the literal shares one node whose
    /// count is `IMMORTAL_RC` (retain and release are no-ops, it is never freed). `None` when the
    /// variant carries a payload field.
    pub(crate) fn static_sum_node(&mut self, sum_ty: &Type, disc: &str) -> Option<BasicValueEnum<'ctx>> {
        let canon = Type::sum_canon(sum_ty);
        let disc_key = Self::sum_type_discriminant(&canon)?;
        let payload_fields = Self::sumnode_variant_by_disc(&canon, disc)?;
        if payload_fields.keys().any(|k| k != &disc_key) {
            return None;
        }
        let tag = Self::sumnode_variant_tag(&canon, disc)?;
        let total = Self::sumnode_total_size(&canon).max(Self::SUMNODE_HEADER);
        let key = format!("{:x}_{}_{}", Self::sum_layout_hash(&canon), tag, total);
        if let Some(&p) = self.static_sum_nodes.borrow().get(&key) {
            return Some(p.into());
        }
        let ctx = self.context;
        let i8_ty = ctx.i8_type();
        let desc = self.sumnode_descriptor(&canon);
        let members: Vec<BasicValueEnum<'ctx>> = vec![
            ctx.i32_type().const_int(Self::SEALED_IMMORTAL_RC as u64, false).into(),
            ctx.i32_type().const_int(total, false).into(),
            desc.into(),
            ctx.i32_type().const_int(tag as u64, false).into(),
            ctx.i32_type().const_zero().into(),
            i8_ty.array_type((total - Self::SUMNODE_HEADER) as u32).const_zero().into(),
        ];
        let init = ctx.const_struct(&members, true);
        let global = self.module.add_global(init.get_type(), None, "static_sum_node");
        global.set_constant(true);
        global.set_initializer(&init);
        global.set_linkage(inkwell::module::Linkage::Internal);
        global.set_alignment(8);
        let ptr = global.as_pointer_value();
        self.static_sum_nodes.borrow_mut().insert(key, ptr);
        Some(ptr.into())
    }

    pub(crate) fn sealed_construct(
        &mut self,
        fields: &indexmap::IndexMap<String, Type>,
        field_vals: &[(String, BasicValueEnum<'ctx>, Type, bool)],
    ) -> BasicValueEnum<'ctx> {
        self.sealed_construct_at(fields, field_vals, None)
    }

    /// Construct a sealed record into caller-provided storage `dest` (a destination-passing entry's
    /// result slot): the same stores as [`Self::sealed_construct`] with a stack-resident header.
    pub(crate) fn sealed_construct_into(
        &mut self,
        dest: inkwell::values::PointerValue<'ctx>,
        fields: &indexmap::IndexMap<String, Type>,
        field_vals: &[(String, BasicValueEnum<'ctx>, Type, bool)],
    ) -> BasicValueEnum<'ctx> {
        self.sealed_construct_at(fields, field_vals, Some(dest))
    }

    /// An empty stack-resident shell of a heap-field record: an entry-block alloca with a full header
    /// (refcount 1, size 0) and a zeroed payload, to be filled by a destination-passing call. Its
    /// release at zero runs the generated drop of the (then set) heap fields and skips the free.
    pub(crate) fn sealed_shell_stack(
        &mut self,
        fields: &indexmap::IndexMap<String, Type>,
        llvm_fn: inkwell::values::FunctionValue<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        let total = Self::sealed_struct_size(fields);
        let i64_ty = self.context.i64_type();
        let saved = self.builder.get_insert_block();
        let entry = llvm_fn.get_first_basic_block().expect("function has an entry block");
        match entry.get_first_instruction() {
            Some(first) => self.builder.position_before(&first),
            None => self.builder.position_at_end(entry),
        }
        let slot_ty = i64_ty.array_type((total / 8) as u32);
        let obj = self.builder.alloca(slot_ty, "sealed_dps_shell");
        if let Some(bb) = saved {
            self.builder.position_at_end(bb);
        }
        let desc = self.sealed_descriptor(fields);
        let named_desc = self.sealed_named_descriptor(fields);
        self.alloc_obj_inline_header(total, desc, Some(named_desc), &[], "sealed_dps_shell", Some(obj));
        obj.into()
    }

    fn sealed_construct_at(
        &mut self,
        fields: &indexmap::IndexMap<String, Type>,
        field_vals: &[(String, BasicValueEnum<'ctx>, Type, bool)],
        dest: Option<inkwell::values::PointerValue<'ctx>>,
    ) -> BasicValueEnum<'ctx> {
        let total = Self::sealed_struct_size(fields);
        let i64_ty = self.context.i64_type();
        let desc = self.sealed_descriptor(fields);
        // The named descriptor (header offset 16) lets `lin_record_get_field` look up field names + offsets on a TAG_RECORD value.
        let named_desc = self.sealed_named_descriptor(fields);
        let mut plain_slots = Vec::new();
        for (name, _, _, _) in field_vals {
            if let Some(fld_ty) = fields.get(name) {
                if !Self::field_slot(fld_ty).is_tagged() {
                    plain_slots.push((Self::sealed_field_layout(fields, name).0, Self::sealed_slot_size(fld_ty)));
                }
            }
        }
        // A `dest` is a shell whose header the caller wrote and whose payload it zeroed.
        let obj = match dest {
            Some(d) => d,
            None => self.alloc_obj_inline_header(total.max(Self::SEALED_HEADER), desc, Some(named_desc), &plain_slots, "sealed_obj", None),
        };
        for (name, val, val_ty, already_owned) in field_vals {
            // A literal may carry EXTRA fields beyond the declared sealed shape (width subtyping:
            // `val p: Pt = { x, y, extra }` is well-typed; extras are dropped on assignment). The
            // packed sealed layout has slots ONLY for the declared fields, so skip any field_vals
            // entry not in `fields` — otherwise `sealed_field_layout` asserts "field not in record".
            // (The value is still lowered by the caller; here we simply don't store it.)
            if !fields.contains_key(name) {
                continue;
            }
            let (offset, _) = Self::sealed_field_layout(fields, name);
            let fld_ty = fields.get(name).cloned().unwrap_or(Type::Null);
            let p = unsafe {
                self.builder.gep(self.context.i8_type(), obj, &[i64_ty.const_int(offset, false)], "sealed_set_p")
            };
            self.store_field_slot(p, &fld_ty, *val, val_ty, SlotStore { owned: *already_owned, replace_old: false, raw_nullable_record: false });
        }
        obj.into()
    }

    /// A sealed -> sealed projection reads field `k` of the source at the TARGET field type. When the
    /// target slot is TAGGED but the source field is not (`Boolean -> Boolean | Null`, a width/shape
    /// change), the coerce yields a fresh `TaggedVal` box: the slot copies and retains out of it, so
    /// the box must be reclaimed afterwards. Records such a box (`full` = the payload is a fresh +1 as
    /// well, a materialized nested record, so release it fully; otherwise free only the shell).
    fn note_tagged_target_shell(
        &self,
        src_fields: &indexmap::IndexMap<String, Type>,
        k: &str,
        fty: &Type,
        v: BasicValueEnum<'ctx>,
        shells: &mut Vec<(BasicValueEnum<'ctx>, u8, Type)>,
    ) {
        let Some(sfty) = src_fields.get(k) else { return };
        if Self::field_slot(fty).is_tagged() && !Self::field_slot(sfty).is_tagged() && v.is_pointer_value() {
            if Self::is_union_type(fty) {
                shells.push((v, Self::box_value_yields_fresh_owned(sfty) as u8, fty.clone()));
            } else if Self::box_value_yields_fresh_owned(sfty) {
                // A nested sealed record read into an UNSEALED tagged slot (an anonymous object) was
                // materialized into a fresh +1 map; the slot retained its own, so drop this one (kind 2).
                shells.push((v, 2, fty.clone()));
            }
        }
    }

    /// Reclaim the boxes recorded by `note_tagged_target_shell` once the new struct holds its own copy.
    fn free_tagged_target_shells(&mut self, shells: &[(BasicValueEnum<'ctx>, u8, Type)]) {
        if shells.is_empty() {
            return;
        }
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let free_shell = self.get_or_declare_fn("lin_tagged_free_box", self.context.void_type().fn_type(&[ptr_ty.into()], false));
        for (b, kind, ty) in shells {
            if *kind == 2 {
                self.emit_release(*b, ty);
            } else if *kind == 1 {
                self.builder.call(self.rt.tagged_release, &[(*b).into()], "");
            } else {
                self.builder.call(free_shell, &[(*b).into()], "");
            }
        }
    }

    /// Write a concrete scalar / string / array / map straight into a tagged slot: constant tag, payload
    /// stored directly, new heap payload retained inline BEFORE the old payload is released (so a
    /// self-assignment cannot free the value in between). The old payload is released out of line only
    /// when its tag is above the scalar range. `val` stays BORROWED.
    fn emit_tagged_slot_store_inline(
        &mut self,
        slot: inkwell::values::PointerValue<'ctx>,
        val: BasicValueEnum<'ctx>,
        val_ty: &Type,
    ) {
        let i64_ty = self.context.i64_type();
        let i8_ty = self.context.i8_type();
        let old_tag = self.builder.load(i8_ty, slot, "ts_old_tag").into_int_value();
        let payload_ptr = unsafe { self.builder.gep(i8_ty, slot, &[i64_ty.const_int(8, false)], "ts_payload_p") };
        let old_payload = self.builder.load(i64_ty, payload_ptr, "ts_old_pl").into_int_value();

        let new_payload = self.tagged_payload_i64(&val, val_ty);
        if val.is_pointer_value() {
            self.emit_rc_retain_inline(val.into_pointer_value());
        }
        let tag = Self::type_tag(val_ty);
        self.builder.store(slot, i64_ty.const_int(tag as u64, false));
        self.builder.store(payload_ptr, new_payload);

        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let rel_bb = self.context.append_basic_block(llvm_fn, "ts_rel_old");
        let cont_bb = self.context.append_basic_block(llvm_fn, "ts_cont");
        let tag_is = |this: &mut Self, t: u8| {
            this.builder.int_compare(inkwell::IntPredicate::EQ, old_tag, i8_ty.const_int(t as u64, false), "ts_old_is")
        };
        let is_str = tag_is(self, lin_common::tags::TAG_STR);
        let is_arr = tag_is(self, lin_common::tags::TAG_ARRAY);
        let is_fn = tag_is(self, lin_common::tags::TAG_FUNCTION);
        let is_handle = self.builder.int_compare(
            inkwell::IntPredicate::UGE,
            old_tag,
            i8_ty.const_int(lin_common::tags::TAG_PROMISE as u64, false),
            "ts_old_ge_promise",
        );
        let h1 = self.builder.or(is_str, is_arr, "ts_h1");
        let h2 = self.builder.or(is_fn, is_handle, "ts_h2");
        let is_heap = self.builder.or(h1, h2, "ts_old_heap");
        self.builder.conditional_branch(is_heap, rel_bb, cont_bb);
        self.builder.position_at_end(rel_bb);
        let tag64 = self.builder.int_z_extend(old_tag, i64_ty, "ts_old_tag64");
        self.builder.call(self.rt.tagged_payload_release, &[tag64.into(), old_payload.into()], "");
        self.builder.unconditional_branch(cont_bb);
        self.builder.position_at_end(cont_bb);
    }

    /// Store `val` (statically `val_ty`) into the inline 16-byte tagged slot at `slot` (stage 7 / D2).
    /// Mirrors the field store of the boxed (`LinMap`) literal path: a boxed union value is passed as
    /// is, a concrete value is wrapped in a scratch `TaggedVal`, a keep-packed `*SumNode` is boxed by
    /// pointer and a raw nullable record is boxed fresh. `lin_tagged_slot_set` then copies the 16 bytes,
    /// RETAINS the payload for the slot and releases what the slot held before. `val` itself stays
    /// BORROWED (the caller releases it as it would for any other store).
    pub(crate) fn emit_tagged_slot_store(
        &mut self,
        slot: inkwell::values::PointerValue<'ctx>,
        val: BasicValueEnum<'ctx>,
        val_ty: &Type,
        raw_nullable_record: bool,
    ) {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i64_ty = self.context.i64_type();
        let set_fn = self.get_or_declare_fn("lin_tagged_slot_set", self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        if Self::is_sum_type(val_ty) || Self::nullable_sum_type(val_ty).is_some() {
            let keep_packed = val.is_pointer_value();
            let stored = if keep_packed { self.compile_ir_box_keep_sumnode(val) } else { self.box_value(val, val_ty) };
            let set_val: BasicValueEnum<'ctx> = if keep_packed && Self::nullable_sum_type(val_ty).is_some() {
                let pi = self.builder.ptr_to_int(val.into_pointer_value(), i64_ty, "ts_ns_p2i");
                let is_null = self.builder.int_compare(inkwell::IntPredicate::EQ, pi, i64_ty.const_zero(), "ts_ns_isnull");
                self.builder.select(is_null, ptr_ty.const_null(), stored.into_pointer_value(), "ts_ns_val").into()
            } else {
                stored
            };
            self.builder.call(set_fn, &[slot.into(), set_val.into()], "");
            if stored.is_pointer_value() {
                if keep_packed {
                    let free_shell = self.get_or_declare_fn("lin_tagged_free_box", self.context.void_type().fn_type(&[ptr_ty.into()], false));
                    self.builder.call(free_shell, &[stored.into()], "");
                } else {
                    self.builder.call(self.rt.tagged_release, &[stored.into()], "");
                }
            }
            return;
        }
        if raw_nullable_record && val.is_pointer_value() && Self::nullable_sealed_record_type(val_ty).is_some() {
            let boxed = self.box_value_repr(val, val_ty, true);
            self.builder.call(set_fn, &[slot.into(), boxed.into()], "");
            self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
            return;
        }
        // A PACKED record is boxed O(1) by pointer as `TAG_RECORD` (`lin_box_record`: the box retains the
        // struct, so it is released in full after the slot took its own reference). This keeps the
        // record's identity (reference semantics) instead of materializing a map copy.
        if Self::sealed_fields(val_ty).is_some() && val.is_pointer_value() {
            let boxed = self.builder.call(self.rt.box_record, &[val.into()], "ts_boxrec").try_as_basic_value().unwrap_basic();
            self.builder.call(set_fn, &[slot.into(), boxed.into()], "");
            self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
            return;
        }
        // An already-boxed (union / AnyVal) value is stored as is.
        if Self::is_union_type(val_ty) && val.is_pointer_value() {
            self.builder.call(set_fn, &[slot.into(), val.into()], "");
            return;
        }
        let inline_heap = val.is_pointer_value()
            && (matches!(val_ty, Type::Str | Type::StrLit(_) | Type::Array(_) | Type::Map { .. }));
        let inline_scalar = !val.is_pointer_value() && Self::type_tag(val_ty) != lin_common::tags::TAG_NULL;
        if inline_heap || inline_scalar {
            self.emit_tagged_slot_store_inline(slot, val, val_ty);
            return;
        }
        // A scalar: wrap it in a scratch `TaggedVal` (copied into the slot; nothing to free).
        if !val.is_pointer_value() {
            let tagged = self.build_tagged_val_alloca(&val, val_ty);
            self.builder.call(set_fn, &[slot.into(), tagged.into()], "");
            return;
        }
        // Any other pointer value (string, array, map, closure, unsealed object): box it (a fresh shell
        // over the BORROWED payload), let the slot retain the payload, then drop the shell. A box that
        // owns a fresh +1 payload (`box_value_yields_fresh_owned`) is released in full instead.
        let boxed = self.box_value(val, val_ty);
        self.builder.call(set_fn, &[slot.into(), boxed.into()], "");
        if boxed.is_pointer_value() {
            if Self::box_value_yields_fresh_owned(val_ty) {
                self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
            } else {
                let free_shell = self.get_or_declare_fn("lin_tagged_free_box", self.context.void_type().fn_type(&[ptr_ty.into()], false));
                self.builder.call(free_shell, &[boxed.into()], "");
            }
        }
    }

    /// True when storing a value of type `from` into a sealed field of type `to` requires a
    /// representation-changing coerce (project/materialize → a FRESH +1), as opposed to a verbatim
    /// pointer store (the value stays BORROWED). REPRESENTATION-AWARE: unlike `Type`'s PartialEq it
    /// distinguishes a SEALED object from a structurally-equal unsealed/boxed one.
    ///   - `to` is a SEALED record: a verbatim store is sound ONLY if `from` is the SAME sealed
    ///     record (same fields AND sealed). An unsealed `{x,y}` or `AnyVal` source MUST be projected.
    ///   - String↔String, Array↔Array: same runtime pointer representation → no change.
    ///   - otherwise: a change iff the types differ.
    pub(crate) fn sealed_repr_differs(&self, from: &Type, to: &Type) -> bool {
        if let Some(to_fields) = Self::sealed_fields(to) {
            // Verbatim only when `from` is the identical sealed record (same fields, sealed:true).
            return match Self::sealed_fields(from) {
                Some(from_fields) => {
                    let differs = !Type::same_layout(from_fields, to_fields);
                    debug_assert!(differs || Self::placed_alike(from_fields, to_fields), "{from} and {to} share a layout");
                    differs
                }
                None => true, // unsealed/boxed/AnyVal source → project
            };
        }
        // `to` is a NullableRecord (T|Null or Named("T")|Null): the slot holds a raw `*sealed_T`
        // pointer (or 0x0 for null). A sealed-record `from`, a Named-alias nullable `from`, or a
        // `Null` from all map verbatim to the pointer slot — no coerce. Only a boxed/union source
        // requires a coerce (project to the inner sealed struct or null-guard).
        if Self::nullable_sealed_record_type(to).is_some() || Self::is_named_nullable_union(to) {
            if matches!(from, Type::Null) { return false; }
            // A sealed record of EXACTLY the destination record's layout is the same pointer; a different
            // layout (width subtyping, a literal that omitted nullable fields) is projected (stage 7).
            if let Some(ff) = Self::sealed_fields(from) {
                // The destination record is the inline `{..} | Null` form or the self-recursive
                // `Named | Null` alias's record; both hold a raw pointer to a `T` struct.
                return match self.named_nullable_record(to) {
                    Some((_, tf)) => !Type::same_layout(ff, &tf),
                    None => false,
                };
            }
            // A raw nullable record is the same pointer only with the same record layout (#495).
            if Self::is_named_nullable_union(from) || Self::nullable_sealed_record_type(from).is_some() {
                return self.nullable_record_layouts_differ(from, to);
            }
            return true; // boxed/union source needs coerce
        }
        if from.is_string_ish() && to.is_string_ish() { return false; }
        if matches!(from, Type::Array(_) | Type::FixedArray(_)) && matches!(to, Type::Array(_) | Type::FixedArray(_)) {
            return false;
        }
        // Two sum-type-eligible unions are physically the same representation (*SumNode).
        // Different structural expansions of the same recursive sum type (e.g. partial vs
        // full Named-alias inlining) must not be treated as a repr change — compile_ir_coerce
        // carries the value verbatim in this case and does NOT produce a fresh +1 reference.
        // Without this guard, compile_ir_field_set would skip the retain (assuming the coerce
        // produced a fresh ref) while the coerce did nothing, leaving the field without an
        // owned reference → use-after-free when the source temp is released at scope exit.
        if Self::is_sum_type(from) && Self::is_sum_type(to) { return false; }
        from != to
    }


    /// Merge one spread source `sv` (static type `s_ty`) into the map/object `dst` via
    /// `lin_map_merge`. An AnyVal/union source arrives boxed (unbox to the raw LinMap*). A
    /// NULLABLE SEALED record (`P | Null`) is a raw nullable pointer to a PACKED struct, not a
    /// LinMap: branch on null (a null source is a no-op, spec §3.3) and otherwise materialize
    /// the struct to a transient map, merge it, and release it.
    pub(crate) fn emit_spread_merge(
        &mut self,
        merge_fn: inkwell::values::FunctionValue<'ctx>,
        dst: inkwell::values::PointerValue<'ctx>,
        sv: BasicValueEnum<'ctx>,
        s_ty: &Type,
        cur_fn: inkwell::values::FunctionValue<'ctx>,
    ) {
        // A spread temp the lowering left typed as the (flow-narrowed) sealed record itself —
        // e.g. a `P | Null` binding read after it was initialised from a `P` — is still a packed
        // struct, never a LinMap: materialize unconditionally.
        if let Some(fields) = Self::sealed_scalar_fields(s_ty) {
            let fields = fields.clone();
            let mat = self.sealed_materialize_to_map(sv, &fields);
            self.builder.call(merge_fn, &[dst.into(), mat.into()], "");
            self.builder.call(self.rt.map_release, &[mat.into()], "");
            return;
        }
        if let Some(fields) = Self::nullable_sealed_record_type(s_ty) {
            let fields = fields.clone();
            let p = sv.into_pointer_value();
            let i64_ty = self.context.i64_type();
            let pi = self.builder.ptr_to_int(p, i64_ty, "spread_p2i");
            let is_null = self.builder.int_compare(
                inkwell::IntPredicate::EQ, pi, i64_ty.const_zero(), "spread_isnull");
            let nn_bb = self.context.append_basic_block(cur_fn, "spread_nn");
            let done_bb = self.context.append_basic_block(cur_fn, "spread_done");
            self.builder.conditional_branch(is_null, done_bb, nn_bb);
            self.builder.position_at_end(nn_bb);
            let mat = self.sealed_materialize_to_map(sv, &fields);
            self.builder.call(merge_fn, &[dst.into(), mat.into()], "");
            self.builder.call(self.rt.map_release, &[mat.into()], "");
            self.builder.unconditional_branch(done_bb);
            self.builder.position_at_end(done_bb);
            return;
        }
        if Self::is_union_type(s_ty) {
            // A boxed source may hold a packed `TAG_RECORD` as well as a `TAG_MAP` (stage 7 / D2):
            // `lin_union_force_to_map` gives a +1 map either way (null / non-object -> empty).
            let m = self.builder.call(self.rt.map_force, &[sv.into()], "ir_spread_force").try_as_basic_value().unwrap_basic();
            self.builder.call(merge_fn, &[dst.into(), m.into()], "");
            self.builder.call(self.rt.map_release, &[m.into()], "");
            return;
        }
        self.builder.call(merge_fn, &[dst.into(), sv.into()], "");
    }

    /// Materialize a sealed record into a fresh `LinMap` (TAG_MAP): the universal AnyVal
    /// representation. Used at the sealed→AnyVal/unsealed boundary so all the existing dynamic object
    /// machinery (toString/keys/print/dynamic-index/eq-vs-AnyVal) operates on a normal LinMap.
    /// Returns the raw `LinMap*` (+1 owned). Each field is loaded by offset, boxed, and
    /// `lin_map_set`'d under its interned string key.
    ///
    /// RC contract per field: `lin_map_set` RETAINS the value's inner payload (the map takes a +1).
    /// For a SCALAR field there is no inner heap, so the fresh box's shell would leak —
    /// `lin_tagged_release` reclaims it (no-op on the absent inner). For a HEAP field the loaded
    /// pointer is BORROWED (the struct still owns its original +1); after `map_set` retains
    /// the inner (map +1), only the box SHELL is freed (`lin_tagged_free_box`) — NOT
    /// `lin_tagged_release`, which would also drop the inner and leave the map holding a pointer
    /// it never accounted for (a use-after-free once the struct releases). The struct keeps its
    /// reference; the materialized map owns an independent +1. Both balanced.
    /// Stage 6b Phase 2: builds a `LinMap*` (was `LinObject*`).
    pub(crate) fn sealed_materialize_to_map(
        &mut self,
        obj: BasicValueEnum<'ctx>,
        fields: &indexmap::IndexMap<String, Type>,
    ) -> BasicValueEnum<'ctx> {
        self.sealed_materialize_to_map_opt(obj, fields, KeepSum::No)
    }

    /// As `sealed_materialize_to_map`; with `keep` a sum-typed field whose destination slot is itself a
    /// (possibly nullable) sum is stored as a retained `TAG_SUMNODE` slot (O(1)) instead of being
    /// materialized to a nested map (O(depth)). The destination is either a sum's own recursive child
    /// slot (read by that sum's projector) or a field of an unsealed record typed as a sum (read back by
    /// the keep-packed tag dispatch); any other field (a record, `AnyVal`, a generic, a plain union)
    /// is materialized so no dynamic consumer sees a raw node.
    pub(crate) fn sealed_materialize_to_map_opt(
        &mut self,
        obj: BasicValueEnum<'ctx>,
        fields: &indexmap::IndexMap<String, Type>,
        keep: KeepSum<'_>,
    ) -> BasicValueEnum<'ctx> {
        let i32_ty = self.context.i32_type();
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let new_map = self.builder.call(self.rt.map_alloc,
            &[i32_ty.const_int(fields.len() as u64, false).into(), i32_ty.const_zero().into()],
            "sealed_mat")
            .try_as_basic_value().unwrap_basic().into_pointer_value();
        let keys: Vec<String> = fields.keys().cloned().collect();
        let free_box_shell = self.get_or_declare_fn("lin_tagged_free_box", self.context.void_type().fn_type(&[ptr_ty.into()], false));
        for k in &keys {
            let fld_ty = fields.get(k).cloned().unwrap_or(Type::Null);
            // Stage 7 / D2: a tagged slot IS a `TaggedVal` — `lin_map_set` copies it and retains the
            // payload, exactly what a materialized map slot needs. Nothing to box or free.
            if Self::field_slot(&fld_ty).is_tagged() {
                let (off, _) = Self::sealed_field_layout(fields, k);
                let slot = unsafe {
                    self.builder.gep(self.context.i8_type(), obj.into_pointer_value(), &[self.context.i64_type().const_int(off, false)], "mat_tag_slot")
                };
                let key_str = self.compile_string_lit(k).into_pointer_value();
                self.builder.call(self.rt.map_set, &[new_map.into(), key_str.into(), slot.into()], "");
                continue;
            }
            let is_heap = Self::field_slot(&fld_ty).is_heap();
            let v = self.sealed_field_get(obj, k, fields, &fld_ty);
            if v.is_pointer_value() {
                let src_sum = Self::is_sum_type(&fld_ty);
                let src_nullable = Self::nullable_sum_type(&fld_ty).is_some();
                let slot = match &keep {
                    KeepSum::No => None,
                    KeepSum::IntoSum(sum) => Self::sum_slot_recursive_child(sum, k),
                    KeepSum::IntoRecord(target) => target.get(k).and_then(|ft| {
                        if Self::is_sum_type(ft) { Some(false) } else { Self::nullable_sum_type(ft).map(|_| true) }
                    }),
                };
                if (slot == Some(false) && src_sum) || (slot == Some(true) && (src_sum || src_nullable)) {
                    let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                    let key_str = self.compile_string_lit(k).into_pointer_value();
                    if src_nullable {
                        let i64_ty = self.context.i64_type();
                        let pi = self.builder.ptr_to_int(v.into_pointer_value(), i64_ty, "kp_nsum_p2i");
                        let is_null = self.builder.int_compare(inkwell::IntPredicate::EQ, pi, i64_ty.const_zero(), "kp_nsum_isnull");
                        let null_bb = self.context.append_basic_block(llvm_fn, "kp_nsum_null");
                        let nn_bb = self.context.append_basic_block(llvm_fn, "kp_nsum_nn");
                        let join_bb = self.context.append_basic_block(llvm_fn, "kp_nsum_join");
                        self.builder.conditional_branch(is_null, null_bb, nn_bb);
                        self.builder.position_at_end(null_bb);
                        let nb = self.builder.call(self.rt.box_null, &[], "kp_nsum_nullbox").try_as_basic_value().unwrap_basic();
                        self.builder.call(self.rt.map_set, &[new_map.into(), key_str.into(), nb.into()], "");
                        self.builder.call(self.rt.tagged_release, &[nb.into()], "");
                        self.builder.unconditional_branch(join_bb);
                        self.builder.position_at_end(nn_bb);
                        let boxed = self.compile_ir_box_keep_sumnode(v);
                        self.builder.call(self.rt.map_set, &[new_map.into(), key_str.into(), boxed.into()], "");
                        self.builder.call(free_box_shell, &[boxed.into()], "");
                        self.builder.unconditional_branch(join_bb);
                        self.builder.position_at_end(join_bb);
                    } else {
                        let boxed = self.compile_ir_box_keep_sumnode(v);
                        self.builder.call(self.rt.map_set, &[new_map.into(), key_str.into(), boxed.into()], "");
                        self.builder.call(free_box_shell, &[boxed.into()], "");
                    }
                    continue;
                }
            }
            // box_value(heap) wraps the BORROWED pointer (no retain); box_value(scalar) wraps the
            // scalar (cached/heap box). For a nested sealed field, box_value materializes it to its
            // own boxed LinMap (a fresh +1), which map_set then retains — handled below.
            // (#125/#130) The field read out of the struct is a RAW nullable struct pointer: box it
            // as TAG_RECORD / TAG_NULL (a fresh +1) via the repr-aware path.
            // COPY semantics (consistent with a non-null nested record, which `box_value`
            // materializes to a fresh map): a non-null nested record is materialized to its own
            // `LinMap` rather than shared by reference, so mutating the source afterwards cannot
            // change the materialized value. Null -> TAG_NULL.
            let raw_nullable = Self::nullable_sealed_record_type(&fld_ty).is_some() && v.is_pointer_value();
            // A field the destination record types as this same record holds the very record, so a
            // write through it reaches every name (#1108).
            let record_fields = |t: &Type| Self::nullable_sealed_record_type(t)
                .cloned()
                .or_else(|| Self::sealed_scalar_fields(t).cloned());
            let shared_record = match &keep {
                KeepSum::IntoRecord(target) if v.is_pointer_value() => {
                    matches!((target.get(k).and_then(|t| record_fields(t)), record_fields(&fld_ty)), (Some(a), Some(b)) if Type::same_layout(&a, &b))
                }
                _ => false,
            };
            let boxed = if shared_record && !raw_nullable {
                self.builder.call(self.rt.box_record, &[v.into()], "mat_recbox").try_as_basic_value().unwrap_basic()
            } else if raw_nullable {
                let nested = Self::nullable_sealed_record_type(&fld_ty).unwrap().clone();
                let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                let p = v.into_pointer_value();
                let i64_ty = self.context.i64_type();
                let pi = self.builder.ptr_to_int(p, i64_ty, "mat_nr_p2i");
                let is_null = self.builder.int_compare(inkwell::IntPredicate::EQ, pi, i64_ty.const_zero(), "mat_nr_isnull");
                let null_bb = self.context.append_basic_block(llvm_fn, "mat_nr_null");
                let nn_bb = self.context.append_basic_block(llvm_fn, "mat_nr_nn");
                let merge_bb = self.context.append_basic_block(llvm_fn, "mat_nr_merge");
                self.builder.conditional_branch(is_null, null_bb, nn_bb);
                self.builder.position_at_end(null_bb);
                let null_box = self.builder.call(self.rt.box_null, &[], "mat_nr_boxnull").try_as_basic_value().unwrap_basic();
                let null_pred = self.builder.get_insert_block().unwrap();
                self.builder.unconditional_branch(merge_bb);
                self.builder.position_at_end(nn_bb);
                let copy = if shared_record {
                    self.builder.call(self.rt.box_record, &[p.into()], "mat_nr_recbox").try_as_basic_value().unwrap_basic()
                } else {
                    let nested_map = self.sealed_materialize_to_map(p.into(), &nested);
                    self.builder.call(self.rt.box_map, &[nested_map.into()], "mat_nr_mapbox").try_as_basic_value().unwrap_basic()
                };
                let nn_pred = self.builder.get_insert_block().unwrap();
                self.builder.unconditional_branch(merge_bb);
                self.builder.position_at_end(merge_bb);
                let phi = self.builder.phi(ptr_ty, "mat_nr_phi");
                phi.add_incoming(&[(&null_box, null_pred), (&copy, nn_pred)]);
                phi.as_basic_value()
            } else {
                // A record the destination keeps open is materialised, its own record fields still
                // shared as the destination types them.
                match (&keep, record_fields(&fld_ty)) {
                    (KeepSum::IntoRecord(target), Some(nested)) if v.is_pointer_value() => match target.get(k) {
                        Some(Type::Object { fields: inner, sealed: false, .. }) => {
                            let map = self.sealed_materialize_to_map_opt(v, &nested, KeepSum::IntoRecord(inner));
                            self.builder.call(self.rt.box_map, &[map.into()], "mat_open_box").try_as_basic_value().unwrap_basic()
                        }
                        _ => self.box_value(v, &fld_ty),
                    },
                    _ => self.box_value(v, &fld_ty),
                }
            };
            let key_str = self.compile_string_lit(k).into_pointer_value();
            self.builder.call(self.rt.map_set, &[new_map.into(), key_str.into(), boxed.into()], "");
            if boxed.is_pointer_value() {
                if is_heap && (shared_record || raw_nullable || Self::box_value_yields_fresh_owned(&fld_ty)) {
                    // box_value produced a FRESH +1 value (a nested SEALED record materialized to a
                    // boxed LinMap, OR a sealed-record ARRAY materialized to a fresh tagged
                    // `Object[]` via `sealed_array_to_tagged`). map_set retained it (+2 on
                    // the fresh inner); full tagged_release drops the construction +1 back to the
                    // map's owned +1 AND frees the box shell. Using `free_box_shell` here would
                    // leak the entire materialized inner (its header + nested elements) — the
                    // record-with-record-array-field leak (the RAPTOR `Trip { stopTimes: StopTime[] }`
                    // shape) every build/push/index-set/map dropped ~176 B/element.
                    self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
                } else if is_heap {
                    // A plain String / plain (non-sealed-elem) Array field's box wraps a BORROWED
                    // inner pointer (the struct still owns its original +1) that map_set
                    // retained — free ONLY the shell so the borrowed inner is not dropped.
                    self.builder.call(free_box_shell, &[boxed.into()], "");
                } else {
                    // Scalar: no inner heap — full release reclaims the (cache-safe) box shell.
                    self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
                }
            }
        }
        new_map.into()
    }

    /// `Some(nullable)` when every variant of `sum_ty` that declares `key` declares it as the sum's own
    /// recursive child (`Named(self)`, or `Named(self) | Null` for `nullable`), and at least one does.
    fn sum_slot_recursive_child(sum_ty: &Type, key: &str) -> Option<bool> {
        let (Some(self_name), Type::Union(variants)) = (Self::sum_recursive_self_name(sum_ty), sum_ty) else {
            return None;
        };
        let mut seen: Option<bool> = None;
        for v in variants {
            if let Type::Object { fields, .. } = v {
                if let Some(fty) = fields.get(key) {
                    let nullable = Self::is_sum_nullable_child(fty, &self_name);
                    if !nullable && !matches!(fty, Type::Named(n) if *n == self_name) {
                        return None;
                    }
                    if seen.is_some_and(|prev| prev != nullable) {
                        return None;
                    }
                    seen = Some(nullable);
                }
            }
        }
        seen
    }

    /// Project a source value (`src`, statically `src_ty`) into a FRESH sealed scalar record of
    /// `target_fields`. THE central boundary op. Non-mutating: `src` is untouched (its own owner
    /// releases it), extras are ignored, and the result is an independent +1 struct. The source
    /// is read by whatever representation it has:
    ///   - another sealed scalar record → field copy by offset;
    ///   - a boxed `LinObject` / AnyVal TaggedVal → `lin_object_get` per target field, unbox, store.
    /// Harvest every NAMED sealed record reachable in `ty` into `named_records`, so a
    /// `Named(n) | Null` field can later be resolved to record `n`'s fields.
    pub(crate) fn register_named_records(&mut self, ty: &Type, depth: u32) {
        if depth > 8 {
            return;
        }
        match ty {
            Type::Object { fields, name, .. } => {
                if let Some(n) = name {
                    if Self::sealed_fields(ty).is_some() && !self.named_records.contains_key(n) {
                        self.named_records.insert(n.clone(), fields.clone().into());
                    }
                }
                for f in fields.values() {
                    self.register_named_records(f, depth + 1);
                }
            }
            Type::Array(e) | Type::Iterator(e) | Type::Shared(e) | Type::Stream(e) => {
                self.register_named_records(e, depth + 1)
            }
            Type::Map { value, .. } => self.register_named_records(value, depth + 1),
            Type::FixedArray(es) | Type::Union(es) => {
                for e in es {
                    self.register_named_records(e, depth + 1);
                }
            }
            _ => {}
        }
    }

    /// The record behind a nullable-record field type: `Named(n) | Null` when `n` is a known sealed
    /// record, or the already-resolved `{..sealed..} | Null` form. Returns a label and its fields.
    pub(crate) fn named_nullable_record(&self, fty: &Type) -> Option<(String, indexmap::IndexMap<String, Type>)> {
        if let Some(f) = Self::nullable_sealed_record_type(fty) {
            return Some(("anon".to_string(), f.clone()));
        }
        if !Self::is_named_nullable_union(fty) {
            return None;
        }
        let Type::Union(ms) = fty else { return None };
        let n = ms.iter().find_map(|m| if let Type::Named(n) = m { Some(n.clone()) } else { None })?;
        // The shared resolver first (the record-alias registry the lowering passes read too, #495);
        // the codegen-harvested table covers a named record the registry does not hold.
        if let Some(f) = Type::nullable_record_fields(fty) {
            return Some((n, f));
        }
        let f = self.named_records.get(&n)?.clone();
        Some((n, f))
    }

    /// Project one `Named(n) | Null` field read from a boxed container into the raw nullable
    /// sealed pointer its slot holds: TAG_NULL -> null, otherwise a fresh +1 sealed child of record
    /// `n` (NOT the record being projected: `n` may be an outer or mutually recursive record).
    /// `tagged` is a BORROWED `TaggedVal*`. The per-record projection is emitted once as a helper
    /// function (`ptr(TaggedVal*) -> sealed*`) so recursion terminates.
    fn project_named_nullable_field(
        &mut self,
        tagged: BasicValueEnum<'ctx>,
        n: &str,
        rec_fields: &indexmap::IndexMap<String, Type>,
    ) -> BasicValueEnum<'ctx> {
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i8t = self.context.i8_type();
        let tag = self.builder.call(self.rt.get_tag, &[tagged.into()], "snr_tag")
            .try_as_basic_value().unwrap_basic().into_int_value();
        let is_null = self.builder.int_compare(
            inkwell::IntPredicate::EQ, tag, i8t.const_int(lin_common::tags::TAG_NULL as u64, false), "snr_isnull");
        let null_bb = self.context.append_basic_block(llvm_fn, "snr_null");
        let nn_bb = self.context.append_basic_block(llvm_fn, "snr_nn");
        let merge_bb = self.context.append_basic_block(llvm_fn, "snr_merge");
        self.builder.conditional_branch(is_null, null_bb, nn_bb);
        self.builder.position_at_end(null_bb);
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(nn_bb);
        let fname = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            format!("{:?}", rec_fields).hash(&mut h);
            format!("__lin_sproj_{}_{:x}", n, h.finish())
        };
        let f = match self.module.get_function(&fname) {
            Some(f) => f,
            None => {
                let f = self.module.add_function(&fname, ptr_ty.fn_type(&[ptr_ty.into()], false), None);
                let saved_bb = self.builder.get_insert_block().unwrap();
                // The helper has no subprogram of its own: drop the caller's DILocation while
                // emitting its body (a stale `!dbg` pointing at another subprogram fails the
                // verifier after inlining) and restore it afterwards.
                let saved_loc = if self.debug_info.is_some() { self.current_dbg_loc.get() } else { None };
                self.unset_dbg_loc();
                let entry = self.context.append_basic_block(f, "entry");
                self.builder.position_at_end(entry);
                let arg = f.get_nth_param(0).unwrap();
                let body = self.sealed_project_from_hint(arg, &Type::TypeVar(u32::MAX), rec_fields, None);
                self.builder.build_return(Some(&body)).unwrap();
                self.builder.position_at_end(saved_bb);
                if let Some(loc) = saved_loc {
                    self.set_dbg_loc(loc);
                }
                f
            }
        };
        let proj = self.builder.call(f, &[tagged.into()], "snr_proj").try_as_basic_value().unwrap_basic();
        let nn_pred = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(merge_bb);
        let phi = self.builder.phi(ptr_ty, "snr_phi");
        phi.add_incoming(&[(&ptr_ty.const_null(), null_bb), (&proj, nn_pred)]);
        phi.as_basic_value()
    }

    /// Emit the sealed-projection field loop reading from the `LinMap*` `container`. Per-field RC
    /// is the borrowed model (`already_owned=false` ⇒ `sealed_construct` retains heap fields);
    /// returns the fresh +1 sealed struct. The CALLER owns `container` and releases it after (the
    /// borrowed reads are consumed by `sealed_construct` first).
    fn emit_sealed_proj_loop(
        &mut self,
        container: BasicValueEnum<'ctx>,
        target_fields: &indexmap::IndexMap<String, Type>,
    ) -> BasicValueEnum<'ctx> {
        self.project_fields(&FieldSource::Map { container }, target_fields)
    }

    /// The sum a payload field of type `fty` holds, if it holds one.
    fn sum_field_of(&self, fty: &Type, sum_ty: &Type, self_name: Option<&str>) -> Option<Type> {
        if self_name.is_some_and(|n| Self::is_sum_recursive_child(fty, n)) {
            return Some(sum_ty.clone());
        }
        let inner = Self::nullable_sum_type(fty).unwrap_or_else(|| fty.clone());
        let inner = match &inner {
            Type::Named(n) => Type::alias_body(n).unwrap_or(inner),
            _ => inner,
        };
        Self::is_sum_type(&inner).then_some(inner)
    }

    /// Whether a variant of the sum `sum_ty` has a payload field holding a sum.
    fn sum_holds_sums(&self, sum_ty: &Type) -> bool {
        let disc_key = Self::sum_type_discriminant(sum_ty).expect("sum_holds_sums: not a sum type");
        let self_name = Self::sum_recursive_self_name(sum_ty);
        matches!(sum_ty, Type::Union(vs) if vs.iter().any(|v| matches!(v, Type::Object { fields, .. }
            if Self::sumnode_variant_payload_fields(fields, &disc_key).values()
                .any(|f| self.sum_field_of(f, sum_ty, self_name.as_deref()).is_some()))))
    }

    /// Enters `node`, the copy of `source`, in the conversion's table, then copies the sums it holds
    /// into it. `map` is the map view of `source`.
    #[allow(clippy::too_many_arguments)]
    fn fill_copied_sum(
        &mut self,
        func: inkwell::values::FunctionValue<'ctx>,
        sum_ty: &Type,
        payload: &indexmap::IndexMap<String, Type>,
        node: BasicValueEnum<'ctx>,
        source: BasicValueEnum<'ctx>,
        map: BasicValueEnum<'ctx>,
        deferred: &[(String, Type, Type)],
    ) {
        if deferred.is_empty() {
            return;
        }
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let desc = self.sumnode_descriptor(sum_ty);
        let put = self.get_or_declare_fn(
            "lin_copy_memo_put",
            self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into(), ptr_ty.into()], false),
        );
        self.builder.call(put, &[source.into(), desc.into(), node.into()], "");
        for (name, fty, child) in deferred {
            let key = self.compile_string_lit(name).into_pointer_value();
            let value = self.emit_map_get(map, key, "fill_get")
                .try_as_basic_value().unwrap_basic().into_pointer_value();
            let tag = self.builder.call(self.rt.get_tag, &[value.into()], "fill_tag")
                .try_as_basic_value().unwrap_basic().into_int_value();
            let is_null = self.builder.int_compare(
                inkwell::IntPredicate::EQ, tag, i8_ty.const_int(lin_common::tags::TAG_NULL as u64, false), "fill_isnull");
            let copy_bb = self.context.append_basic_block(func, "fill_copy");
            let done_bb = self.context.append_basic_block(func, "fill_done");
            let nullable = Self::nullable_sum_type(fty).is_some()
                || Self::sum_recursive_self_name(sum_ty).is_some_and(|n| Self::is_sum_nullable_child(fty, &n));
            if nullable {
                self.builder.conditional_branch(is_null, done_bb, copy_bb);
            } else {
                self.builder.unconditional_branch(copy_bb);
            }
            self.builder.position_at_end(copy_bb);
            let copy = self.copy_boxed_sum(value, tag, child, func);
            let offset = Self::sumnode_field_offset(payload, name);
            let slot = unsafe {
                self.builder.gep(i8_ty, node.into_pointer_value(), &[self.context.i64_type().const_int(offset, false)], "fill_slot")
            };
            if Self::field_slot(fty).is_tagged() {
                let boxed = self.box_nullable_sumnode(copy.into_pointer_value(), child, func);
                self.emit_release(copy, child);
                self.store_field_slot(slot, fty, boxed, &Type::TypeVar(u32::MAX), SlotStore { owned: true, replace_old: true, raw_nullable_record: false });
            } else {
                self.builder.store(slot, copy);
            }
            self.builder.unconditional_branch(done_bb);
            self.builder.position_at_end(done_bb);
        }
    }

    /// A new node of `sum` from the boxed sum `value` of tag `tag`, which is not null.
    fn copy_boxed_sum(
        &mut self,
        value: inkwell::values::PointerValue<'ctx>,
        tag: inkwell::values::IntValue<'ctx>,
        sum: &Type,
        llvm_fn: inkwell::values::FunctionValue<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let is_node = self.builder.int_compare(
            inkwell::IntPredicate::EQ, tag, self.context.i8_type().const_int(lin_common::tags::TAG_SUMNODE as u64, false), "csum_isnode");
        let node_bb = self.context.append_basic_block(llvm_fn, "csum_node");
        let other_bb = self.context.append_basic_block(llvm_fn, "csum_other");
        let merge_bb = self.context.append_basic_block(llvm_fn, "csum_merge");
        self.builder.conditional_branch(is_node, node_bb, other_bb);
        self.builder.position_at_end(node_bb);
        let held = self.builder.call(self.rt.unbox_ptr, &[value.into()], "csum_held").try_as_basic_value().unwrap_basic();
        let from_node = self.sumnode_copy(held, sum);
        let from_node_bb = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(other_bb);
        let from_map = self.sumnode_project_from_boxed(value.into(), &Type::TypeVar(u32::MAX), sum, llvm_fn);
        let from_map_bb = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(merge_bb);
        let phi = self.builder.phi(ptr_ty, "csum_phi");
        phi.add_incoming(&[(&from_node, from_node_bb), (&from_map, from_map_bb)]);
        phi.as_basic_value()
    }

    /// [`Codegen::sumnode_copy`] of a node that may be null, into a sum or a sum with `Null`.
    pub(crate) fn sumnode_copy_or_null(&mut self, source: BasicValueEnum<'ctx>, sum: &Type) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        if !source.is_pointer_value() {
            return ptr_ty.const_null().into();
        }
        let Some(inner) = Self::nullable_sum_type(sum) else { return self.sumnode_copy(source, sum) };
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let null_bb = self.builder.get_insert_block().unwrap();
        let copy_bb = self.context.append_basic_block(llvm_fn, "sum_copy");
        let merge_bb = self.context.append_basic_block(llvm_fn, "sum_copy_done");
        let is_null = self.builder.build_is_null(source.into_pointer_value(), "sum_copy_isnull").unwrap();
        self.builder.conditional_branch(is_null, merge_bb, copy_bb);
        self.builder.position_at_end(copy_bb);
        let copy = self.sumnode_copy(source, &inner);
        let copy_end = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(merge_bb);
        let phi = self.builder.phi(ptr_ty, "sum_copy_phi");
        phi.add_incoming(&[(&ptr_ty.const_null(), null_bb), (&copy, copy_end)]);
        phi.as_basic_value()
    }

    /// A new node of `sum` holding what the node `source`, of another sum layout, holds, every sum
    /// inside it a new node too. A node reached twice is copied once. Returns a +1.
    pub(crate) fn sumnode_copy(&mut self, source: BasicValueEnum<'ctx>, sum: &Type) -> BasicValueEnum<'ctx> {
        let copier = self.get_or_build_sumnode_copier(sum);
        self.builder.call(copier, &[source.into()], "sumnode_copy").try_as_basic_value().unwrap_basic()
    }

    fn get_or_build_sumnode_copier(&mut self, sum_ty: &Type) -> inkwell::values::FunctionValue<'ctx> {
        let canon = Type::sum_canon(sum_ty);
        let sum_ty = &canon;
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let void_ty = self.context.void_type();
        let key = format!("lin_sumcopy_{:x}", Self::sum_layout_hash(sum_ty));
        if let Some(f) = self.module.get_function(&key) {
            return f;
        }
        // A flat sum holds no sum, so it needs no table.
        let holds_sums = self.sum_holds_sums(sum_ty);
        let saved_block = self.builder.get_insert_block();
        let saved_dbg = self.enter_helper_fn_dbg();
        let func = self.module.add_function(&key, ptr_ty.fn_type(&[ptr_ty.into()], false), None);
        let entry = self.context.append_basic_block(func, "entry");
        self.builder.position_at_end(entry);
        let source = func.get_nth_param(0).unwrap();
        let materialize = self.get_or_declare_fn("lin_sumnode_materialize", ptr_ty.fn_type(&[ptr_ty.into()], false));
        if holds_sums {
            let begin = self.get_or_declare_fn("lin_copy_begin", void_ty.fn_type(&[], false));
            let end = self.get_or_declare_fn("lin_copy_end", void_ty.fn_type(&[], false));
            let find = self.get_or_declare_fn("lin_copy_memo_find", ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
            let desc = self.sumnode_descriptor(sum_ty);
            self.builder.call(begin, &[], "");
            let found = self.builder.call(find, &[source.into(), desc.into()], "copy_found")
                .try_as_basic_value().unwrap_basic().into_pointer_value();
            let i64_ty = self.context.i64_type();
            let address = self.builder.ptr_to_int(found, i64_ty, "copy_found_p2i");
            let missing = self.builder.int_compare(inkwell::IntPredicate::EQ, address, i64_ty.const_zero(), "copy_missing");
            let build_bb = self.context.append_basic_block(func, "copy_build");
            let found_bb = self.context.append_basic_block(func, "copy_reuse");
            self.builder.conditional_branch(missing, build_bb, found_bb);
            self.builder.position_at_end(found_bb);
            self.emit_rc_retain_inline(found);
            self.builder.call(end, &[], "");
            self.builder.r#return(Some(&found));
            self.builder.position_at_end(build_bb);
            let fill = self.sumnode_projector(sum_ty, true);
            let map = self.builder.call(materialize, &[source.into()], "copy_map").try_as_basic_value().unwrap_basic();
            let node = self.builder.call(fill, &[map.into(), source.into()], "copy_node").try_as_basic_value().unwrap_basic();
            self.builder.call(self.rt.map_release, &[map.into()], "");
            self.builder.call(end, &[], "");
            self.builder.r#return(Some(&node));
        } else {
            let project = self.get_or_build_sumnode_projector(sum_ty);
            let map = self.builder.call(materialize, &[source.into()], "copy_map").try_as_basic_value().unwrap_basic();
            let node = self.builder.call(project, &[map.into()], "copy_node").try_as_basic_value().unwrap_basic();
            self.builder.call(self.rt.map_release, &[map.into()], "");
            self.builder.r#return(Some(&node));
        }
        if let Some(b) = saved_block {
            self.builder.position_at_end(b);
        }
        self.leave_helper_fn_dbg(saved_dbg);
        func
    }

    /// A new `*SumNode` of `sum` holding what the boxed sum at `slot` holds, or null for a null slot.
    fn copy_tagged_sum(
        &mut self,
        slot: inkwell::values::PointerValue<'ctx>,
        sum: &Type,
        llvm_fn: inkwell::values::FunctionValue<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let tag = self.builder.call(self.rt.get_tag, &[slot.into()], "nsum_tag").try_as_basic_value().unwrap_basic().into_int_value();
        let is_null = self.builder.int_compare(
            inkwell::IntPredicate::EQ, tag, self.context.i8_type().const_int(lin_common::tags::TAG_NULL as u64, false), "nsum_isnull");
        let null_bb = self.context.append_basic_block(llvm_fn, "nsum_null");
        let copy_bb = self.context.append_basic_block(llvm_fn, "nsum_copy");
        let merge_bb = self.context.append_basic_block(llvm_fn, "nsum_merge");
        self.builder.conditional_branch(is_null, null_bb, copy_bb);
        self.builder.position_at_end(null_bb);
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(copy_bb);
        let node = self.copy_boxed_sum(slot, tag, sum, llvm_fn);
        let copied = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(merge_bb);
        let phi = self.builder.phi(ptr_ty, "nsum_phi");
        phi.add_incoming(&[(&ptr_ty.const_null(), null_bb), (&node, copied)]);
        phi.as_basic_value()
    }

    /// THE record-slot LOAD for a projection (simplification stage 8): read field `k` of a source into
    /// the value `sealed_construct` / `store_field_slot` will store into a target slot of type `fty`.
    /// The read-side twin of `store_field_slot`: every projection of a record (a known packed source,
    /// a boxed `TAG_RECORD` read by name, a `LinMap*` / boxed object read by key) picks its read and its
    /// ownership HERE, from the target slot class, instead of three copies of one ladder. Returns the
    /// value, the static type the store should see it at, and whether it is an owned +1 (the store
    /// then moves it in; otherwise the store retains its own reference).
    fn load_projected_field(
        &mut self,
        src: &FieldSource<'_, 'ctx>,
        k: &str,
        fty: &Type,
        shells: &mut Vec<(BasicValueEnum<'ctx>, u8, Type)>,
    ) -> (BasicValueEnum<'ctx>, Type, bool) {
        let any = Type::TypeVar(u32::MAX);
        match src {
            // A known packed source: const-offset reads, BORROWED from the source struct.
            FieldSource::Offsets { obj, src_fields } => {
                // A source literal that OMITTED a nullable field has no slot for it: it reads `null`.
                // A source field typed exactly `Null` is the same: its slot is not a value the target's
                // (nullable pointer / tagged) slot class can be read from, so the projection stores `null`.
                if !src_fields.contains_key(k) || matches!(src_fields.get(k), Some(Type::Null)) {
                    let null = self.context.ptr_type(AddressSpace::default()).const_null();
                    return (null.into(), Type::Null, false);
                }
                // A numeric field that differs in WIDTH/KIND between the two layouts is read at the
                // SOURCE type, then converted.
                let src_fty = src_fields.get(k).cloned().unwrap_or_else(|| fty.clone());
                if let Some(graph) = lin_ir::map_copy::map_record_copy(&src_fty, fty) {
                    let ptr_ty = self.context.ptr_type(AddressSpace::default());
                    let value = self.sealed_field_get(*obj, k, src_fields, &src_fty);
                    let node = self.map_copy_nodes(&graph);
                    let name = if Self::is_union_type(&src_fty) { "lin_record_copy_boxed" } else { "lin_record_copy_map" };
                    let copy = self.get_or_declare_fn(name, ptr_ty.fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                    let copied = self.builder.call(copy, &[value.into(), node.into()], "sproj_copy")
                        .try_as_basic_value().unwrap_basic();
                    return (copied, fty.clone(), true);
                }
                if src_fty.is_numeric() && fty.is_numeric() && src_fty != *fty {
                    let raw = self.sealed_field_get(*obj, k, src_fields, &src_fty);
                    let v = self.compile_numeric_convert(raw, &src_fty, fty);
                    return (v, fty.clone(), false);
                }
                // A sum-typed field read at one variant record (a record narrowed by a structural `is` that
                // fixes the variant): the node is projected into a fresh struct of that variant, which the new
                // struct takes over.
                if Self::sum_type_discriminant(&src_fty).is_some() {
                    if let Some(variant_fields) = Self::sealed_scalar_fields(fty).cloned() {
                        let node = self.sealed_field_get(*obj, k, src_fields, &src_fty);
                        let v = self.sumnode_project_to_sealed(node, &src_fty, &variant_fields);
                        return (v, fty.clone(), true);
                    }
                }
                // A packed child record into a record-shaped slot of another layout is read RAW at its
                // own type (a borrow): the slot store re-projects it (see below). Reading it at the
                // slot's type would project inside `sealed_field_get` and then again in the store.
                let record_slot = Self::sealed_fields(fty).is_some()
                    || Self::nullable_sealed_record_type(fty).is_some()
                    || Self::is_named_nullable_union(fty);
                if record_slot && Self::sealed_scalar_fields(&src_fty).is_some() {
                    let v = self.sealed_field_get(*obj, k, src_fields, &src_fty);
                    return (v, src_fty, false);
                }
                // A packed child record into an UNSEALED object slot (a tagged slot: `{ "x": { "b" } }`
                // re-projected to `{ "x": <open { "b": Int32 }> }`, #507) is MATERIALISED into the map the
                // slot holds: a fresh +1 the store moves in. Read at the slot's type, the packed pointer
                // was boxed as a `TAG_MAP` and released as a map (a UAF). Boxed by pointer as a
                // `TAG_RECORD` instead, every read of the slot unboxes it into a fresh copy, so a nested
                // write (`w["x"]["b"] = 9`) landed on the copy and was lost.
                if !record_slot
                    && matches!(fty, Type::Object { sealed: false, .. })
                    && Self::field_slot(fty).is_tagged()
                    && Self::sealed_scalar_fields(&src_fty).is_some()
                {
                    let child = self.sealed_field_get(*obj, k, src_fields, &src_fty);
                    let child_fields = Self::sealed_scalar_fields(&src_fty).cloned().unwrap();
                    let map = self.sealed_materialize_to_map(child, &child_fields);
                    return (map, fty.clone(), true);
                }
                // A nullable record field read as the non-null record of another layout (a nested field a
                // structural `is` tightened to a narrower record): the pointer is projected into a fresh struct of
                // the target's layout, which the new struct takes over.
                if let (Some(inner_fields), Some(target_fields)) = (Self::nullable_sealed_record_type(&src_fty), Self::sealed_scalar_fields(fty)) {
                    if inner_fields != target_fields {
                        let (inner_fields, target_fields) = (inner_fields.clone(), target_fields.clone());
                        let raw = self.sealed_field_get(*obj, k, src_fields, &src_fty);
                        let inner = Type::Object { fields: inner_fields.into(), sealed: true, name: None };
                        let v = self.sealed_project_from(raw, &inner, &target_fields);
                        return (v, fty.clone(), true);
                    }
                }
                // A nested NULLABLE record of another layout (the `next` of a reordered recursive
                // list, #501) cannot be reinterpreted either: read the raw pointer at its source type
                // and re-project it here, deeply, through the per-layout-pair helper. The result is a
                // fresh +1 the new struct takes over (`owned`).
                if record_slot
                    && (Self::nullable_sealed_record_type(&src_fty).is_some() || Self::is_named_nullable_union(&src_fty))
                    && self.nullable_record_layouts_differ(&src_fty, fty)
                {
                    // Inside a cycle-safe re-projection worker (#501): defer or route through the
                    // worker's map instead of starting a fresh conversion.
                    let o = *obj;
                    if let Some((v, owned)) = self.nrrp_ctx_field(o, k, &src_fty, fty, |cg| cg.sealed_field_get(o, k, src_fields, &src_fty)) {
                        return (v, if owned { fty.clone() } else { Type::Null }, owned);
                    }
                    let raw = self.sealed_field_get(*obj, k, src_fields, &src_fty);
                    let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                    if let Some(v) = self.reproject_nullable_record(raw, &src_fty, fty, llvm_fn) {
                        return (v, fty.clone(), true);
                    }
                }
                if Self::field_slot(&src_fty) == FieldSlot::Ptr(PtrSlot::SumNode) {
                    let nullable = Self::nullable_sum_type(fty);
                    // A sum node read into its own nullable type is the same pointer, borrowed.
                    if nullable.as_ref().is_some_and(|s| Type::same_sum_tags(&src_fty, s)) {
                        let node = self.sealed_field_get(*obj, k, src_fields, &src_fty);
                        return (node, fty.clone(), false);
                    }
                    // Into a sum laid out differently: a node of its own.
                    let target = nullable.clone().or_else(|| Self::is_sum_type(fty).then(|| fty.clone()));
                    if let Some(target) = target.filter(|t| !Type::same_sum_tags(&src_fty, t)) {
                        let node = self.sealed_field_get(*obj, k, src_fields, &src_fty);
                        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                        let copy = self.sumnode_copy(node, &target);
                        if !Self::field_slot(fty).is_tagged() {
                            return (copy, fty.clone(), true);
                        }
                        let tagged = self.box_nullable_sumnode(copy.into_pointer_value(), &target, llvm_fn);
                        self.emit_release(copy, &target);
                        return (tagged, any, true);
                    }
                }
                // A nullable sum is held boxed. Into a sum laid out differently it too takes a node of its own.
                if let (Some(source), true) = (Self::nullable_sum_type(&src_fty), Self::field_slot(&src_fty).is_tagged()) {
                    let target = Self::nullable_sum_type(fty).or_else(|| Self::is_sum_type(fty).then(|| fty.clone()));
                    if let Some(target) = target.filter(|t| !Type::same_sum_tags(&source, t)) {
                        let (off, _) = Self::sealed_field_layout(src_fields, k);
                        let slot = unsafe {
                            self.builder.gep(self.context.i8_type(), obj.into_pointer_value(), &[self.context.i64_type().const_int(off, false)], "nsum_slot")
                        };
                        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                        let copy = self.copy_tagged_sum(slot, &target, llvm_fn);
                        if !Self::field_slot(fty).is_tagged() {
                            return (copy, fty.clone(), true);
                        }
                        let tagged = self.box_nullable_sumnode(copy.into_pointer_value(), &target, llvm_fn);
                        self.emit_release(copy, &target);
                        return (tagged, any, true);
                    }
                }
                // A nullable record is held as a raw pointer, which a union slot cannot take as it is.
                if Self::is_union_type(fty)
                    && Self::field_slot(fty).is_tagged()
                    && !Self::field_slot(&src_fty).is_tagged()
                    && Self::nullable_sealed_record_type(&src_fty).is_some()
                {
                    let raw = self.sealed_field_get(*obj, k, src_fields, &src_fty);
                    let boxed = self.box_value_repr(raw, &src_fty, true);
                    return (boxed, fty.clone(), true);
                }
                let v = self.sealed_field_get(*obj, k, src_fields, fty);
                self.note_tagged_target_shell(src_fields, k, fty, v, shells);
                let converted = !Self::field_slot(fty).is_tagged() && Self::list_coercion_is_fresh(&src_fty, fty);
                (v, fty.clone(), converted)
            }
            // A boxed `TAG_RECORD` whose layout is not statically known: by-name runtime readers.
            FieldSource::ByName { sealed_ptr } => {
                let key_str = self.compile_string_lit(k).into_pointer_value();
                let slot = Self::field_slot(fty);
                // A packed-record target is always a `Ptr(Sealed)` slot (`field_slot`'s first `Object` arm),
                // so the nested-record case below needs no separate precedence.
                debug_assert!(Self::sealed_fields(fty).is_none() || slot == FieldSlot::Ptr(PtrSlot::Sealed));
                if Self::sealed_array_elem(fty).is_some() {
                    let rec_box = self.builder.call(self.rt.record_get_field, &[(*sealed_ptr).into(), key_str.into()], "sproj_rgf")
                        .try_as_basic_value().unwrap_basic();
                    let packed = self.sealed_array_project_owned(rec_box, &any, fty, false);
                    self.builder.call(self.rt.tagged_release, &[rec_box.into()], "");
                    return (packed, fty.clone(), true);
                }
                if slot == FieldSlot::Ptr(PtrSlot::SumNode) {
                    // SumNode: materialise via record_get_field (rare; complex runtime path).
                    let rec_box = self.builder.call(self.rt.record_get_field, &[(*sealed_ptr).into(), key_str.into()], "sproj_rgf")
                        .try_as_basic_value().unwrap_basic();
                    let v = self.unbox_tagged_val_to_type(rec_box, fty);
                    self.builder.call(self.rt.tagged_release, &[rec_box.into()], "");
                    // `sumnode_project_from_boxed` returns a FRESH +1 `*SumNode` (as in the map arm, #159):
                    // the struct takes it verbatim; marking it borrowed leaked the node per projection.
                    return (v, fty.clone(), true);
                }
                if fty.is_pure_int_lit_union() {
                    // `lin_record_read_i64` returns the raw i32 value as i64; truncate for the slot.
                    let raw_i64 = self.builder.call(self.rt.record_read_i64, &[(*sealed_ptr).into(), key_str.into()], "sproj_ri64")
                        .try_as_basic_value().unwrap_basic().into_int_value();
                    let i32_val = self.builder.int_truncate_or_bit_cast(raw_i64, self.context.i32_type(), "sproj_ilu_i32").into();
                    return (i32_val, fty.clone(), false);
                }
                match slot {
                    // `lin_record_get_field` boxes a tagged field as an OWNED +1 `TaggedVal*`; the new
                    // struct's slot takes its own reference, then the box is released in full. It is an
                    // AnyVal box whatever the field type (a closure, a map, ...): type it as such so the
                    // slot copies it as is instead of re-boxing its pointer.
                    FieldSlot::Tagged => {
                        let rec_box = self.builder.call(self.rt.record_get_field, &[(*sealed_ptr).into(), key_str.into()], "sproj_rgf")
                            .try_as_basic_value().unwrap_basic();
                        (rec_box, any, true)
                    }
                    // The same for a nullable one, `null` staying the null pointer.
                    FieldSlot::Ptr(PtrSlot::Sealed) if self.named_nullable_record(fty).is_some() => {
                        let (rn, rf) = self.named_nullable_record(fty).expect("just tested");
                        let rec_box = self.builder.call(self.rt.record_get_field, &[(*sealed_ptr).into(), key_str.into()], "sproj_rgf_o")
                            .try_as_basic_value().unwrap_basic();
                        let child = self.project_named_nullable_field(rec_box, &rn, &rf);
                        self.builder.call(self.rt.tagged_release, &[rec_box.into()], "");
                        (child, fty.clone(), true)
                    }
                    FieldSlot::Ptr(PtrSlot::Sealed) if Self::sealed_fields(fty).is_some() => {
                        // A NESTED packed record: the source's nested struct may have a different layout
                        // (a reordered or wider record), so it is read as a box and projected (aliased
                        // only when its layout is the target's) instead of its pointer being copied.
                        let nested_fields = Self::sealed_fields(fty).cloned().unwrap();
                        let rec_box = self.builder.call(self.rt.record_get_field, &[(*sealed_ptr).into(), key_str.into()], "sproj_rgf_n")
                            .try_as_basic_value().unwrap_basic();
                        let v = self.sealed_project_from_hint(rec_box, &any, &nested_fields, Some(&nested_fields));
                        self.builder.call(self.rt.tagged_release, &[rec_box.into()], "");
                        (v, fty.clone(), true)
                    }
                    FieldSlot::Scalar if matches!(fty, Type::Float32 | Type::Float64) => {
                        let value = self.builder.call(self.rt.record_read_f64, &[(*sealed_ptr).into(), key_str.into()], "sproj_rf64")
                            .try_as_basic_value().unwrap_basic().into_float_value();
                        let value = if matches!(fty, Type::Float32) {
                            self.builder.float_trunc(value, self.context.f32_type(), "sproj_f32").into()
                        } else {
                            value.into()
                        };
                        (value, fty.clone(), false)
                    }
                    // Scalar field (Int*/UInt*/Bool): `lin_record_read_i64`, no allocation.
                    FieldSlot::Scalar => {
                        let raw_i64 = self.builder.call(self.rt.record_read_i64, &[(*sealed_ptr).into(), key_str.into()], "sproj_ri64")
                            .try_as_basic_value().unwrap_basic().into_int_value();
                        (self.i64_to_sealed_field_llvm(raw_i64, fty), fty.clone(), false)
                    }
                    // Heap pointer field (Str/Array/Map/nullable Sealed): `lin_record_read_ptr_retain`
                    // returns an owned (+1) raw pointer, no `TaggedVal` box.
                    FieldSlot::Ptr(PtrSlot::Str | PtrSlot::Array | PtrSlot::Map | PtrSlot::Sealed | PtrSlot::SumNode) => {
                        let raw_ptr = self.builder.call(self.rt.record_read_ptr_retain, &[(*sealed_ptr).into(), key_str.into()], "sproj_rptr")
                            .try_as_basic_value().unwrap_basic();
                        (raw_ptr, fty.clone(), true)
                    }
                }
            }
            // A `LinMap*` / boxed object: the entry is a BORROWED interior `TaggedVal*`.
            FieldSource::Map { container } => {
                let key_str = self.compile_string_lit(k).into_pointer_value();
                let tagged = self.emit_map_get(*container, key_str, "sealed_proj_get")
                    .try_as_basic_value().unwrap_basic();
                if Self::sealed_array_elem(fty).is_some() {
                    let packed = self.sealed_array_project_owned(tagged, &any, fty, false);
                    return (packed, fty.clone(), true);
                }
                // Pure IntLit-union: the map holds a boxed TAG_INT32 value; unbox to raw i32.
                if fty.is_pure_int_lit_union() && tagged.is_pointer_value() {
                    let i32_val = self.builder.call(self.rt.unbox_int32, &[tagged.into()], "ilu_proj_i32")
                        .try_as_basic_value().unwrap_basic();
                    return (i32_val, fty.clone(), false);
                }
                if let Some((rn, rf)) = self.named_nullable_record(fty) {
                    let child = self.project_named_nullable_field(tagged, &rn, &rf);
                    return (child, fty.clone(), true);
                }
                let v = if Self::is_sum_type(fty) {
                    // The record built here is a copy of its own, so a node laid out differently is too.
                    self.sumnode_from_boxed(tagged.into(), &Type::TypeVar(u32::MAX), fty, true)
                } else {
                    self.unbox_tagged_val_to_type(tagged, fty)
                };
                // A sum-typed field is read back via `sumnode_project_from_boxed`, which returns a FRESH
                // +1 `*SumNode` the struct takes verbatim (retaining again leaked the subtree, #159); a
                // nested packed record is likewise projected fresh.
                let owned = (matches!(fty, Type::Object { .. }) && Self::sealed_fields(fty).is_some())
                    || Self::is_sum_type(fty);
                (v, fty.clone(), owned)
            }
        }
    }

    /// Project every field of `target_fields` out of `src` and build the fresh +1 packed struct.
    /// Copy a packed struct of layout `src_fields` into a fresh struct of layout `target_fields` by
    /// offset (the record projection the re-projection worker of #501 builds on).
    pub(crate) fn project_record_offsets(&mut self, obj: BasicValueEnum<'ctx>, src_fields: &indexmap::IndexMap<String, Type>, target_fields: &indexmap::IndexMap<String, Type>) -> BasicValueEnum<'ctx> {
        self.project_fields(&FieldSource::Offsets { obj, src_fields }, target_fields)
    }

    fn project_fields(&mut self, src: &FieldSource<'_, 'ctx>, target_fields: &indexmap::IndexMap<String, Type>) -> BasicValueEnum<'ctx> {
        let mut vals: Vec<(String, BasicValueEnum<'ctx>, Type, bool)> = Vec::with_capacity(target_fields.len());
        let mut shells: Vec<(BasicValueEnum<'ctx>, u8, Type)> = Vec::new();
        for (k, fty) in target_fields.iter() {
            let (v, vty, owned) = self.load_projected_field(src, k, fty, &mut shells);
            vals.push((k.clone(), v, vty, owned));
        }
        let built = self.sealed_construct(target_fields, &vals);
        self.free_tagged_target_shells(&shells);
        if let FieldSource::Offsets { src_fields, .. } = src {
            let nullable = |t: &Type| matches!(t, Type::Null | Type::TypeVar(_)) || matches!(t, Type::Union(ts) if ts.iter().any(|m| matches!(m, Type::Null)));
            let absent_required = target_fields.iter().any(|(k, t)| !src_fields.contains_key(k) && !nullable(t));
            if absent_required && built.is_pointer_value() {
                let present: std::collections::HashSet<String> =
                    target_fields.keys().filter(|k| src_fields.contains_key(k.as_str())).cloned().collect();
                let named = self.sealed_named_descriptor_of(target_fields, Some(&present));
                let i64_ty = self.context.i64_type();
                let p = unsafe { self.builder.gep(self.context.i8_type(), built.into_pointer_value(), &[i64_ty.const_int(16, false)], "sproj_partial_nd") };
                self.builder.store(p, named);
            }
        }
        built
    }

    /// Convert a raw i64 (from `lin_record_read_i64`) to the correct LLVM value for a sealed
    /// record field slot of type `fty`. Mirrors `flat_union_extract_scalar` but takes IntValue
    /// directly rather than extracting from a flat-union struct.
    pub(crate) fn i64_to_sealed_field_llvm(
        &mut self,
        raw: inkwell::values::IntValue<'ctx>,
        fty: &Type,
    ) -> BasicValueEnum<'ctx> {
        use inkwell::IntPredicate;
        let _ = IntPredicate::EQ;
        match fty {
            Type::Bool => self.builder.int_truncate_or_bit_cast(raw, self.context.bool_type(), "rri_bool").into(),
            Type::Int8  => self.builder.int_truncate_or_bit_cast(raw, self.context.i8_type(),   "rri_i8").into(),
            Type::Int16 => self.builder.int_truncate_or_bit_cast(raw, self.context.i16_type(),  "rri_i16").into(),
            Type::Int32 | Type::IntLit(_) =>
                self.builder.int_truncate_or_bit_cast(raw, self.context.i32_type(), "rri_i32").into(),
            Type::UInt8  => self.builder.int_truncate_or_bit_cast(raw, self.context.i8_type(),   "rri_u8").into(),
            Type::UInt16 => self.builder.int_truncate_or_bit_cast(raw, self.context.i16_type(),  "rri_u16").into(),
            Type::UInt32 => self.builder.int_truncate_or_bit_cast(raw, self.context.i32_type(),  "rri_u32").into(),
            Type::Int64 | Type::UInt64 => raw.into(),
            Type::Float32 => {
                let f64_ty = self.context.f64_type();
                let f64v = self.builder.bit_cast(raw, f64_ty, "rri_bitf64").into_float_value();
                self.builder.float_trunc(f64v, self.context.f32_type(), "rri_f32").into()
            }
            Type::Float64 => self.builder.bit_cast(raw, self.context.f64_type(), "rri_f64").into(),
            _ => raw.into(),
        }
    }

    pub(crate) fn sealed_project_from(
        &mut self,
        src: BasicValueEnum<'ctx>,
        src_ty: &Type,
        target_fields: &indexmap::IndexMap<String, Type>,
    ) -> BasicValueEnum<'ctx> {
        self.sealed_project_from_hint(src, src_ty, target_fields, None)
    }

    /// Like `sealed_project_from`, but when `src_fields_hint` is `Some(sf)` and the source turns
    /// out to be a TAG_RECORD at runtime, the TAG_RECORD arm reads fields via const-offset GEP
    /// (`sealed_field_get`) instead of the by-name descriptor-walk helpers
    /// (`lin_record_read_i64` / `lin_record_read_ptr_retain`). The hint is sound iff every target
    /// field name exists in `sf` with a compatible type — the caller is responsible for verifying
    /// this (passing `None` always falls back to the safe by-name walk).
    pub(crate) fn sealed_project_from_hint(
        &mut self,
        src: BasicValueEnum<'ctx>,
        src_ty: &Type,
        target_fields: &indexmap::IndexMap<String, Type>,
        src_fields_hint: Option<&indexmap::IndexMap<String, Type>>,
    ) -> BasicValueEnum<'ctx> {
        // Source already a sealed record of (possibly) a different shape: copy fields by offset.
        // Every field value `sealed_field_get` returns is BORROWED from the source struct (the
        // source is non-mutating and keeps its own ownership) — including a nested-sealed pointer —
        // so the fresh struct must RETAIN each heap field (`already_owned = false`).
        if let Some(src_fields) = Self::sealed_scalar_fields(src_ty) {
            let src_fields = src_fields.clone();
            // A record that can reach itself is copied by the walk that knows the records it has
            // made, the first one included, so the copy keeps the source's shape.
            if self.record_reproject_recurses(&src_fields, target_fields) {
                let f = self.nullable_record_reproject_fn(&src_fields, target_fields);
                return self.builder.call(f, &[src.into()], "nr_rp_root").try_as_basic_value().unwrap_basic();
            }
            return self.project_fields(&FieldSource::Offsets { obj: src, src_fields: &src_fields }, target_fields);
        }
        // Source is a boxed object / AnyVal.
        if Self::is_union_type(src_ty) {
            // A TAG_RECORD can hold any record that passed the structural test (`is R` on a wider record),
            // so a layout the caller expects is no licence for const-offset reads.
            let _ = src_fields_hint;
            let shareable = !target_fields.values().any(|t| self.holds_sum(t, &mut Default::default()));
            let result = if shareable {
                self.convert_boxed_record_shared(src, target_fields)
            } else {
                self.convert_boxed_record(src, target_fields)
            };
            // A record projected from a read-only copy is one too.
            if !self.copied_records.is_empty() && !self.converting_for_reader {
                let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
                let mark = self.get_or_declare_fn("lin_record_inherit_mark",
                    self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                self.builder.call(mark, &[src.into(), result.into()], "");
            }
            return result;
        }

        // Non-union source: a concrete raw `LinMap*`. Borrowed per-field reads, no copy, no release.
        self.project_fields(&FieldSource::Map { container: src }, target_fields)
    }

    /// The record `target_fields` from the boxed value `src`: a TAG_RECORD of that layout is aliased, and
    /// anything else is copied into a fresh struct. `src` is borrowed and the result is +1.
    fn convert_boxed_record(
        &mut self,
        src: BasicValueEnum<'ctx>,
        target_fields: &indexmap::IndexMap<String, Type>,
    ) -> BasicValueEnum<'ctx> {
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i8t = self.context.i8_type();
        let src_tag = self.builder.call(self.rt.get_tag, &[src.into()], "sproj_tag")
            .try_as_basic_value().unwrap_basic().into_int_value();
        let is_record = self.builder.int_compare(
            inkwell::IntPredicate::EQ, src_tag,
            i8t.const_int(lin_common::tags::TAG_RECORD as u64, false), "sproj_is_rec");
        let rec_bb = self.context.append_basic_block(llvm_fn, "sproj_rec");
        let map_bb = self.context.append_basic_block(llvm_fn, "sproj_map");
        let merge_bb = self.context.append_basic_block(llvm_fn, "sproj_merge");
        self.builder.conditional_branch(is_record, rec_bb, map_bb);

        // TAG_RECORD arm. A field read by name is a scalar (nothing to own) or a heap field that
        // `lin_record_read_ptr_retain` returns owned, so the construct takes it over.
        self.builder.position_at_end(rec_bb);
        let sealed_ptr = self.builder.call(self.rt.unbox_ptr, &[src.into()], "sproj_rec_sptr")
            .try_as_basic_value().unwrap_basic();
        // #291: a TAG_RECORD whose named descriptor IS the target's is already a value of the
        // target type — records have reference semantics, so it is ALIASED (retained), not
        // copied. Only a different layout (width subtyping, a reordered shape, a descriptor
        // built at run time) is projected into a fresh struct.
        let i64t = self.context.i64_type();
        let tgt_named = self.sealed_named_descriptor(target_fields);
        let src_named_p = unsafe { self.builder.gep(self.context.i8_type(), sealed_ptr.into_pointer_value(), &[i64t.const_int(16, false)], "sproj_nd_p") };
        let src_named = self.builder.load(ptr_ty, src_named_p, "sproj_nd");
        let same_layout = self.builder.int_compare(
            inkwell::IntPredicate::EQ,
            self.builder.ptr_to_int(src_named.into_pointer_value(), i64t, "sproj_nd_i"),
            self.builder.ptr_to_int(tgt_named, i64t, "sproj_tnd_i"),
            "sproj_same");
        let alias_bb = self.context.append_basic_block(llvm_fn, "sproj_alias");
        let proj_bb = self.context.append_basic_block(llvm_fn, "sproj_proj");
        let recm_bb = self.context.append_basic_block(llvm_fn, "sproj_recm");
        // Different descriptor pointers can still describe the same layout (a record built by another
        // module or at run time): compare the CONTENTS before projecting, exactly as the runtime's
        // `named_desc_same` does, so one record is never aliased in one place and copied in another.
        let cmp_bb = self.context.append_basic_block(llvm_fn, "sproj_cmp");
        self.builder.conditional_branch(same_layout, alias_bb, cmp_bb);
        self.builder.position_at_end(cmp_bb);
        let same_fn = self.get_or_declare_fn("lin_named_desc_same", self.context.i8_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
        let same_c = self.builder.call(same_fn, &[src_named.into(), tgt_named.into()], "sproj_cmp_r")
            .try_as_basic_value().unwrap_basic().into_int_value();
        let same_c = self.builder.int_compare(inkwell::IntPredicate::NE, same_c, self.context.i8_type().const_zero(), "sproj_cmp_b");
        self.builder.conditional_branch(same_c, alias_bb, proj_bb);
        self.builder.position_at_end(alias_bb);
        self.emit_rc_retain_inline(sealed_ptr.into_pointer_value());
        let alias_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(recm_bb);
        self.builder.position_at_end(proj_bb);
        let proj_result = self.project_fields(&FieldSource::ByName { sealed_ptr: sealed_ptr.into_pointer_value() }, target_fields);
        let proj_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(recm_bb);
        self.builder.position_at_end(recm_bb);
        let rec_phi = self.builder.phi(ptr_ty, "sproj_recphi");
        rec_phi.add_incoming(&[(&sealed_ptr, alias_exit), (&proj_result, proj_exit)]);
        let rec_result = rec_phi.as_basic_value();
        let rec_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);

        // TAG_MAP / TAG_SUMNODE / anything else: normalise to LinMap* via force_to_map.
        self.builder.position_at_end(map_bb);
        let cmap = self.builder.call(self.rt.map_force, &[src.into()], "sproj_cmap")
            .try_as_basic_value().unwrap_basic();
        let map_result = self.emit_sealed_proj_loop(cmap, target_fields);
        self.builder.call(self.rt.map_release, &[cmap.into()], "");
        let map_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);

        // Merge: both arms produced a ptr (sealed struct).
        self.builder.position_at_end(merge_bb);
        let phi = self.builder.phi(ptr_ty, "sproj_phi");
        phi.add_incoming(&[(&rec_result, rec_exit), (&map_result, map_exit)]);
        phi.as_basic_value()
    }

    /// [`Self::convert_boxed_record`] with only the aliasing of a record of the same layout inline, and
    /// everything else in the one function the program has for this layout. The convention is the same:
    /// `src` borrowed, result +1. The function owns no value of its caller's, so a fault in it unwinds to
    /// the caller's cleanup of the converting instruction.
    fn convert_boxed_record_shared(
        &mut self,
        src: BasicValueEnum<'ctx>,
        target_fields: &indexmap::IndexMap<String, Type>,
    ) -> BasicValueEnum<'ctx> {
        let helper = self.conversion_helper(target_fields);
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let i8t = self.context.i8_type();
        let i64t = self.context.i64_type();
        let tag = self.builder.call(self.rt.get_tag, &[src.into()], "conv_tag")
            .try_as_basic_value().unwrap_basic().into_int_value();
        let is_record = self.builder.int_compare(
            inkwell::IntPredicate::EQ, tag, i8t.const_int(lin_common::tags::TAG_RECORD as u64, false), "conv_is_rec");
        let rec_bb = self.context.append_basic_block(llvm_fn, "conv_rec");
        let alias_bb = self.context.append_basic_block(llvm_fn, "conv_alias");
        let call_bb = self.context.append_basic_block(llvm_fn, "conv_call");
        let merge_bb = self.context.append_basic_block(llvm_fn, "conv_merge");
        self.builder.conditional_branch(is_record, rec_bb, call_bb);
        self.builder.position_at_end(rec_bb);
        let record = self.builder.call(self.rt.unbox_ptr, &[src.into()], "conv_sptr")
            .try_as_basic_value().unwrap_basic();
        let named_p = unsafe { self.builder.gep(i8t, record.into_pointer_value(), &[i64t.const_int(16, false)], "conv_nd_p") };
        let named = self.builder.load(ptr_ty, named_p, "conv_nd");
        let target = self.sealed_named_descriptor(target_fields);
        let same = self.builder.int_compare(
            inkwell::IntPredicate::EQ,
            self.builder.ptr_to_int(named.into_pointer_value(), i64t, "conv_nd_i"),
            self.builder.ptr_to_int(target, i64t, "conv_tnd_i"),
            "conv_same");
        self.builder.conditional_branch(same, alias_bb, call_bb);
        self.builder.position_at_end(alias_bb);
        self.emit_rc_retain_inline(record.into_pointer_value());
        let alias_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(call_bb);
        let converted = self.builder.call(helper, &[src.into()], "conv")
            .try_as_basic_value().unwrap_basic();
        let call_exit = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        self.builder.position_at_end(merge_bb);
        let phi = self.builder.phi(ptr_ty, "conv_phi");
        phi.add_incoming(&[(&record, alias_exit), (&converted, call_exit)]);
        phi.as_basic_value()
    }

    /// The function `ptr(boxed) -> record` for the layout `target_fields`, keyed by the whole layout and by
    /// whether what it converts is for a callee that only reads.
    fn conversion_helper(
        &mut self,
        target_fields: &indexmap::IndexMap<String, Type>,
    ) -> inkwell::values::FunctionValue<'ctx> {
        let key = (format!("{target_fields:?}"), self.converting_for_reader);
        if let Some(f) = self.conversion_helpers.get(&key) {
            return *f;
        }
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let f = self.module.add_function(
            &format!("__lin_convert_{}", self.conversion_helpers.len()),
            ptr_ty.fn_type(&[ptr_ty.into()], false),
            Some(inkwell::module::Linkage::Internal),
        );
        self.conversion_helpers.insert(key, f);
        self.mark_user_fn_nounwind(f);
        // LLVM would otherwise inline it back into each caller.
        self.add_fn_attrs(f, &["noinline"]);
        let saved_bb = self.builder.get_insert_block().unwrap();
        let saved_dbg = self.enter_helper_fn_dbg();
        let entry = self.context.append_basic_block(f, "entry");
        self.builder.position_at_end(entry);
        let arg = f.get_nth_param(0).unwrap();
        let result = self.convert_boxed_record(arg, target_fields);
        self.builder.r#return(Some(&result));
        self.builder.position_at_end(saved_bb);
        self.leave_helper_fn_dbg(saved_dbg);
        f
    }

    /// Whether converting a field of type `ty` can involve a sum: its projector has cleanup of its own,
    /// which only a Lin function's frame carries.
    fn holds_sum(&self, ty: &Type, seen: &mut std::collections::HashSet<String>) -> bool {
        if Self::is_sum_type(ty) || Self::nullable_sum_type(ty).is_some() {
            return true;
        }
        match ty {
            Type::Object { fields, .. } => fields.values().any(|t| self.holds_sum(t, seen)),
            Type::Array(e) | Type::Iterator(e) | Type::Shared(e) | Type::Stream(e) => self.holds_sum(e, seen),
            Type::Map { value, .. } => self.holds_sum(value, seen),
            Type::FixedArray(ts) | Type::Union(ts) => ts.iter().any(|t| self.holds_sum(t, seen)),
            Type::Named(n) => {
                seen.insert(n.clone())
                    && (self.named_records.get(n).is_some_and(|f| f.values().any(|t| self.holds_sum(t, seen)))
                        || Type::alias_body(n).is_some_and(|t| self.holds_sum(&t, seen)))
            }
            _ => false,
        }
    }

    /// Project a WIDER `LinMap*` into a FRESH `LinMap*` with exactly `target_fields`.
    /// D3b: the boxed→boxed-narrower slot boundary (anon-struct widening severs sharing).
    /// Non-mutating: `src` is untouched (its owner releases it); extra fields are
    /// ignored; the result is a fresh +1 independent owned `LinMap*`.
    ///
    /// RC contract per field:
    /// - `lin_map_get_into` returns a BORROWED interior `TaggedVal*` pointer (do NOT release).
    /// - `lin_map_set` copies the 16-byte `TaggedVal` and RETAINS the inner payload (+1).
    /// - No extra per-field cleanup is needed; `map_set` handles retention.
    /// Stage 6b Phase 2: was `boxed_object_project` building a `LinObject*`.
    pub(crate) fn boxed_object_project(
        &mut self,
        src: BasicValueEnum<'ctx>,
        target_fields: &indexmap::IndexMap<String, Type>,
    ) -> BasicValueEnum<'ctx> {
        let i32_ty = self.context.i32_type();
        let new_map = self.builder.call(
            self.rt.map_alloc,
            &[i32_ty.const_int(target_fields.len() as u64, false).into(), i32_ty.const_zero().into()],
            "anon_proj_map",
        ).try_as_basic_value().unwrap_basic().into_pointer_value();
        for k in target_fields.keys() {
            let key_str = self.compile_string_lit(k).into_pointer_value();
            // Borrow the entry from the source map (interior ptr, never release).
            let entry = self.emit_map_get(src, key_str, "anon_proj_get",
            ).try_as_basic_value().unwrap_basic();
            // map_set copies the TaggedVal and retains the inner.
            self.builder.call(
                self.rt.map_set,
                &[new_map.into(), key_str.into(), entry.into()],
                "",
            );
        }
        new_map.into()
    }

    /// Field-wise equality of two sealed scalar records of the SAME type (`fields`). Loads each
    /// field by offset and compares with the scalar equality for that field type, AND-ing. Returns
    /// an i1.
    pub(crate) fn sealed_eq(
        &mut self,
        a: BasicValueEnum<'ctx>,
        b: BasicValueEnum<'ctx>,
        fields: &indexmap::IndexMap<String, Type>,
    ) -> inkwell::values::IntValue<'ctx> {
        let bool_ty = self.context.bool_type();
        let mut acc = bool_ty.const_int(1, false);
        for (k, fty) in fields.iter() {
            let av = self.sealed_field_get(a, k, fields, fty);
            let bv = self.sealed_field_get(b, k, fields, fty);
            let eq = if fty.is_float() {
                self.builder.float_compare(inkwell::FloatPredicate::OEQ, av.into_float_value(), bv.into_float_value(), "sealed_feq")
            } else {
                self.builder.int_compare(inkwell::IntPredicate::EQ, av.into_int_value(), bv.into_int_value(), "sealed_ieq")
            };
            acc = self.builder.and(acc, eq, "sealed_eq_acc");
        }
        acc
    }

    /// Field-wise equality of two all-scalar packed records with the SAME field set and field types
    /// but DIFFERENT layouts (field order): each field is read by name from its own layout, so no
    /// map is materialised (`{ "a": 1, "b": 2 } == { "b": 2, "a": 1 }`).
    pub(crate) fn sealed_eq_cross(
        &mut self,
        a: BasicValueEnum<'ctx>,
        b: BasicValueEnum<'ctx>,
        a_fields: &indexmap::IndexMap<String, Type>,
        b_fields: &indexmap::IndexMap<String, Type>,
    ) -> inkwell::values::IntValue<'ctx> {
        let bool_ty = self.context.bool_type();
        let mut acc = bool_ty.const_int(1, false);
        for (k, fty) in a_fields.iter() {
            let bty = b_fields.get(k).cloned().unwrap_or_else(|| fty.clone());
            let av = self.sealed_field_get(a, k, a_fields, fty);
            let bv = self.sealed_field_get(b, k, b_fields, &bty);
            let eq = if fty.is_float() {
                self.builder.float_compare(inkwell::FloatPredicate::OEQ, av.into_float_value(), bv.into_float_value(), "sealed_cfeq")
            } else {
                self.builder.int_compare(inkwell::IntPredicate::EQ, av.into_int_value(), bv.into_int_value(), "sealed_cieq")
            };
            acc = self.builder.and(acc, eq, "sealed_ceq_acc");
        }
        acc
    }

    /// Release a sealed scalar record. Emits the inline RC dec + cold-path call on zero.
    pub(crate) fn emit_sealed_release(&mut self, val: BasicValueEnum<'ctx>, fields: &indexmap::IndexMap<String, Type>) {
        if !val.is_pointer_value() { return; }
        let ptr = val.into_pointer_value();
        self.emit_sealed_release_inline(ptr, fields);
    }

    /// The Null value in the representation `result_ty` expects. A union/AnyVal slot holds a boxed
    /// TaggedVal*, so emit a boxed null (`lin_box_null`); any other (concrete, incl. `Type::Null`)
    /// slot is a raw null pointer — identical to how a `Const::Null` literal is materialized. Used
    /// by the sealed-record field-access paths to yield the safe-access missing-key → Null result
    /// without panicking, mirroring the boxed `lin_object_get` missing-key path.
    pub(crate) fn null_value_for(&mut self, result_ty: &Type) -> BasicValueEnum<'ctx> {
        if Self::is_union_type(result_ty) {
            self.builder.call(self.rt.box_null, &[], "sealed_absent_null").try_as_basic_value().unwrap_basic()
        } else {
            self.context.ptr_type(AddressSpace::default()).const_null().into()
        }
    }

    // ── Unboxed tagged sum type (`SumNode`) — unboxed-sumtype Stage 1 ─────────────────────────────

    /// Construct a `SumNode` for the variant whose discriminant value is `disc`. Allocates a
    /// max-variant-sized node (`lin_obj_alloc` with an inline header, desc NULL — Stage 1 scalar-only), stores the
    /// dense variant tag inline at offset 16, then stores each scalar payload field by offset. The
    /// discriminant field itself is NOT stored (it is the inline tag). `field_vals` are the literal's
    /// (name, value, value_ty) — including the discriminant, which is skipped. Returns a +1 node.
    pub(crate) fn sumnode_construct(
        &mut self,
        sum_ty: &Type,
        disc: &str,
        field_vals: &[(String, BasicValueEnum<'ctx>, Type, Option<lin_ir::repr::Repr>)],
    ) -> BasicValueEnum<'ctx> {
        let canon = Type::sum_canon(sum_ty);
        let sum_ty = &canon;
        let total = Self::sumnode_total_size(sum_ty);
        let tag = Self::sumnode_variant_tag(sum_ty, disc).expect("sumnode_construct: unknown variant");
        let payload_fields = Self::sumnode_variant_by_disc(sum_ty, disc)
            .expect("sumnode_construct: unknown variant payload");
        let disc_key = Self::sum_type_discriminant(sum_ty).expect("sumnode_construct: not a sum type");
        let self_name = Self::sum_recursive_self_name(sum_ty);
        let i64_ty = self.context.i64_type();
        let i32_ty = self.context.i32_type();
        let i8_ty = self.context.i8_type();
        // The SumDesc (NULL for a scalar-only sum type — the runtime drop is then a pure rc dec+free;
        // non-NULL for a recursive sum type so the drop walk recurses into `*SumNode` children).
        let desc = self.sumnode_descriptor(sum_ty);
        let mut plain_slots = vec![(Self::SUMNODE_TAG_OFFSET, 4)];
        for (name, _, _, _) in field_vals {
            if name != &disc_key {
                if let Some(fld_ty) = payload_fields.get(name) {
                    // A tagged slot reads its old content on store, so it is zeroed, not left to the store.
                    if !Self::field_slot(fld_ty).is_tagged() {
                        plain_slots.push((Self::sumnode_field_offset(&payload_fields, name), Self::sumnode_slot_size(fld_ty)));
                    }
                }
            }
        }
        let model = std::env::var_os("LIN_MODEL_SHARED").is_some();
        let own = Self::sumnode_variant_size(&payload_fields).max(Self::SUMNODE_HEADER);
        let total = if model { own + 8 } else { total };
        let node = self.alloc_obj_inline_header(total.max(Self::SUMNODE_HEADER), desc, None, &plain_slots, "sumnode", None);
        if model {
            let lit = self.compile_string_lit(disc);
            let p = unsafe { self.builder.gep(i8_ty, node, &[i64_ty.const_int(own, false)], "model_disc_p") };
            self.builder.store(p, lit);
        }
        if std::env::var("LIN_MODEL_SHARED").as_deref() == Ok("header") {
            // id (tag + 1) in bits 16..29 of the size word; only for programs that never read a node's size.
            let word = total.max(Self::SUMNODE_HEADER) | ((tag as u64 + 1) << 16);
            let p = unsafe { self.builder.gep(i8_ty, node, &[i64_ty.const_int(4, false)], "model_word_p") };
            self.builder.store(p, i32_ty.const_int(word, false));
        }
        // Inline tag @ 16.
        let tag_p = unsafe { self.builder.gep(i8_ty, node, &[i64_ty.const_int(Self::SUMNODE_TAG_OFFSET, false)], "sumnode_tag_p") };
        self.builder.store(tag_p, i32_ty.const_int(tag as u64, false));
        // Payload fields by offset (skip the discriminant — carried by the tag).
        for (name, val, val_ty, val_repr) in field_vals {
            if name == &disc_key {
                continue;
            }
            let Some(fld_ty) = payload_fields.get(name).cloned() else {
                // A field the variant has no slot for is dropped; a sum operand `rc_insert` consumed goes with it.
                if matches!(
                    lin_check::classify::classify(val_ty),
                    lin_check::classify::TypeClass::Sum | lin_check::classify::TypeClass::NullableSum
                ) {
                    self.release_consumed_sum_operand(*val, val_ty);
                }
                continue;
            };
            let offset = Self::sumnode_field_offset(&payload_fields, name);
            let p = unsafe { self.builder.gep(i8_ty, node, &[i64_ty.const_int(offset, false)], "sumnode_set_p") };
            let is_recursive = self_name
                .as_deref()
                .is_some_and(|n| Self::is_sum_recursive_child(&fld_ty, n));
            let consumed_sum = matches!(
                lin_check::classify::classify(val_ty),
                lin_check::classify::TypeClass::Sum | lin_check::classify::TypeClass::NullableSum
            );
            if is_recursive {
                // A recursive child is an owned `*SumNode` slot: the node owns +1 of the child. The
                // child's existing +1 moves into the node (`rc_insert` consumes the child's class: the last
                // use of a fresh literal moves it, a borrowed child is retained first), so codegen must NOT
                // add another retain here
                // (that would double-count the child, never balanced by the single drop-walk release).
                self.builder.store(p, *val);
            } else if Self::field_slot(&fld_ty).heap_kind() == Some(Self::KIND_SUMNODE_FIELD) {
                // A sum-typed (non-self-recursive) field is an owned `*SumNode` slot. A value of another
                // layout (a sub-union's variant tags are positional; a sealed variant, boxed or AnyVal value)
                // is converted first, and a conversion yields a fresh +1 the node adopts. An unconverted
                // `*SumNode` operand is adopted too when `rc_insert` consumes it (every sum-class operand);
                // any other unconverted pointer is borrowed, so the node retains its own reference.
                let stored = if val_ty == &fld_ty || (consumed_sum && (Type::same_sum_tags(val_ty, &fld_ty) || matches!(fld_ty, Type::Named(_)))) {
                    *val
                } else if let Some(r) = val_repr {
                    let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
                    self.compile_ir_coerce_with_repr(*val, val_ty, &fld_ty, r, llvm_fn)
                } else {
                    self.compile_ir_coerce(*val, val_ty, &fld_ty)
                };
                self.builder.store(p, stored);
                if stored != *val {
                    if consumed_sum {
                        self.release_consumed_sum_operand(*val, val_ty);
                    }
                } else if !consumed_sum && stored.is_pointer_value() {
                    self.emit_rc_retain_inline(stored.into_pointer_value());
                }
            } else if Self::field_slot(&fld_ty).is_tagged() {
                // An inline 16-byte `TaggedVal` slot: the slot copies and retains its payload, so the
                // value stays the caller's, except a sum operand `rc_insert` consumed, which is released.
                let slot_p = p;
                let raw_nr = val.is_pointer_value()
                    && Self::nullable_sealed_record_type(val_ty).is_some()
                    && val_repr.as_ref().is_some_and(|r| r.nullable_record_fields().is_some());
                if raw_nr {
                    let boxed = self.box_value_repr(*val, val_ty, true);
                    self.store_field_slot(slot_p, &fld_ty, boxed, &fld_ty, SlotStore { owned: true, replace_old: false, raw_nullable_record: false });
                } else {
                    self.store_field_slot(slot_p, &fld_ty, *val, val_ty, SlotStore { owned: consumed_sum, replace_old: false, raw_nullable_record: false });
                }
            } else if Self::field_slot(&fld_ty).is_heap() && !Self::is_sum_scalar_field(&fld_ty) {
                // Heap field (String/Array/nested-sealed): store the heap pointer and RETAIN so the node
                // owns an independent +1 that the descriptor's drop walk releases when the node is freed;
                // the caller's temp keeps its own reference. A sum-class operand is the exception:
                // `rc_insert` consumes it, so its reference is handed over instead of retained.
                // A NULLABLE RECORD slot (PERFORMANCE.md § Nullable record fields in sums) holds the raw nullable `*sealed P`: a sealed
                // `P`, a `P | Null` (resolved or `Named`) or `null` value is already that pointer
                // (the lowerer coerced it to the slot type); `compile_ir_coerce` would box it
                // into a union because it reads the slot type as a union.
                let raw_nr = Self::is_sum_nullable_record_field(&fld_ty)
                    && val.is_pointer_value()
                    && (matches!(val_ty, Type::Null)
                        || (matches!(val_ty, Type::Object { .. }) && Self::sealed_fields(val_ty).is_some())
                        || Self::is_sum_nullable_record_field(val_ty));
                if Self::is_sum_nullable_record_field(&fld_ty) && !raw_nr && val_ty != &fld_ty {
                    // Never store a box in a sealed slot: the lowerer coerces every value to the
                    // slot's resolved record type first, so reaching here is a lowering bug.
                    panic!("sumnode_construct: a `{val_ty}` value reached the nullable record slot `{name}` unconverted");
                }
                // A boxed value read as a record slot is projected out of its box (`unbox_tagged_val_to_type`)
                // into a fresh +1 the node adopts. Every other conversion keeps the retain below.
                let project_from_box = !raw_nr
                    && val_ty != &fld_ty
                    && val.is_pointer_value()
                    && Self::is_union_type(val_ty)
                    && !Self::raw_union_repr_result(val_ty)
                    && (matches!(fld_ty, Type::Object { .. }) || Self::sealed_array_elem(&fld_ty).is_some());
                let (stored, converted_fresh) = if val_ty == &fld_ty || raw_nr {
                    (*val, false)
                } else if project_from_box && Self::sealed_array_elem(&fld_ty).is_some() {
                    let any = Type::TypeVar(u32::MAX);
                    (self.sealed_array_project_owned(*val, &any, &fld_ty, false), true)
                } else if project_from_box {
                    (self.unbox_tagged_val_to_type(*val, &fld_ty), true)
                } else {
                    (self.compile_ir_coerce(*val, val_ty, &fld_ty), false)
                };
                self.builder.store(p, stored);
                if consumed_sum {
                    if stored != *val {
                        self.release_consumed_sum_operand(*val, val_ty);
                    }
                } else if stored.is_pointer_value() && !converted_fresh {
                    self.emit_rc_retain_inline(stored.into_pointer_value());
                }
            } else if fld_ty.is_pure_int_lit_union() {
                // Pure-IntLit union: the physical slot is an inline i32, but the incoming value may
                // be a boxed TaggedVal* (the Union ABI). Unbox to the raw i32 before the store.
                let i32_val = if val.is_pointer_value() {
                    self.builder.call(self.rt.unbox_int32, &[(*val).into()], "ilu_sum_unbox")
                        .try_as_basic_value().unwrap_basic()
                } else {
                    self.builder.int_s_extend_or_bit_cast(val.into_int_value(), i32_ty, "ilu_sum_i32").into()
                };
                self.builder.store(p, i32_val);
            } else {
                // Scalar field: reconcile a wider/narrower numeric literal into the stored width.
                let stored = if val_ty == &fld_ty { *val } else { self.compile_ir_coerce(*val, val_ty, &fld_ty) };
                self.builder.store(p, stored);
            }
        }
        node.into()
    }

    /// Release the reference of a consumed sum-class operand (`*SumNode`, or the null-safe `S | Null`) that
    /// is not stored as-is (converted into another representation, or not stored at all).
    pub(crate) fn release_consumed_sum_operand(&mut self, val: BasicValueEnum<'ctx>, val_ty: &Type) {
        let sum_ty = if Self::is_sum_type(val_ty) { Some(val_ty.clone()) } else { Self::nullable_sum_type(val_ty) };
        if let (Some(sum_ty), true) = (sum_ty, val.is_pointer_value()) {
            let size = self.context.i64_type().const_int(Self::sumnode_total_size(&sum_ty), false);
            self.builder.call(self.rt.sumnode_release, &[val.into(), size.into()], "");
        }
    }

    /// Load the inline discriminant tag (u32 @ offset 16) of a `SumNode`.
    pub(crate) fn sumnode_tag_load(&mut self, node: BasicValueEnum<'ctx>) -> inkwell::values::IntValue<'ctx> {
        let i64_ty = self.context.i64_type();
        let i32_ty = self.context.i32_type();
        let i8_ty = self.context.i8_type();
        let base = node.into_pointer_value();
        let p = unsafe { self.builder.gep(i8_ty, base, &[i64_ty.const_int(Self::SUMNODE_TAG_OFFSET, false)], "sumnode_tag_p") };
        if std::env::var("LIN_MODEL_SHARED").as_deref() == Ok("header") {
            let wp = unsafe { self.builder.gep(i8_ty, base, &[i64_ty.const_int(4, false)], "model_word_p") };
            let word = self.builder.load(i32_ty, wp, "model_word").into_int_value();
            let hi = self.builder.build_right_shift(word, i32_ty.const_int(16, false), false, "model_hi").unwrap();
            let id = self.builder.build_and(hi, i32_ty.const_int(0x1FFF, false), "model_idm").unwrap();
            return self.builder.build_int_sub(id, i32_ty.const_int(1, false), "model_tag").unwrap();
        }
        let tag = self.builder.load(i32_ty, p, "sumnode_tag").into_int_value();
        let Ok(mode) = std::env::var("LIN_MODEL_SHARED") else { return tag };
        use inkwell::values::BasicValue;
        let ptr_ty = self.context.ptr_type(inkwell::AddressSpace::default());
        let desc_p = unsafe { self.builder.gep(i8_ty, base, &[i64_ty.const_int(8, false)], "model_desc_p") };
        let desc = self.builder.load(ptr_ty, desc_p, "model_desc");
        let id = self.builder.load(i64_ty, desc.into_pointer_value(), "model_id");
        if mode == "volatile" {
            desc.as_instruction_value().unwrap().set_volatile(true).unwrap();
            id.as_instruction_value().unwrap().set_volatile(true).unwrap();
        }
        // The loaded word is never 1, but LLVM cannot know it, so the loads stay.
        let one = self.builder.int_compare(inkwell::IntPredicate::EQ, id.into_int_value(), i64_ty.const_int(1, false), "model_one");
        let z = self.builder.int_z_extend(one, i32_ty, "model_z");
        self.builder.int_add(tag, z, "model_tag")
    }

    /// Read a RECURSIVE CHILD field of a `SumNode` by constant offset (unboxed-sumtype Stage 2),
    /// yielding the BORROWED interior `*SumNode` (the parent still owns it). The offset is resolved by
    /// field NAME: the recursive child field appears in exactly the variant(s) that declare it, all at
    /// the same payload offset (the access is only reachable when the tag selects such a variant). The
    /// field is loaded as a raw pointer; its repr is Packed(SumNode) of the child sum type, so a
    /// chained `evalNode(node["left"])` re-enters the tag switch. The lowerer applies retain-on-escape.
    /// Read a field of a `SumNode` by NAME, dispatching on whether the field is a recursive child
    /// (`*SumNode` pointer slot → borrowed interior pointer) or a scalar payload (const-offset value
    /// load). The variant carrying `field` is resolved by name (consistent offset across the
    /// variant(s) declaring it). Used by `compile_ir_field_get` for a narrowed-variant SumNode whose
    /// recursive children block the sealed-projection path, so EVERY field read goes direct to the
    /// node. A field absent from every variant → the Null value for `result_ty` (safe-access rule).
    pub(crate) fn sumnode_field_get_by_name(
        &mut self,
        node: BasicValueEnum<'ctx>,
        field: &str,
        sum_ty: &Type,
        result_ty: &Type,
    ) -> BasicValueEnum<'ctx> {
        let canon = Type::sum_canon(sum_ty);
        let sum_ty = &canon;
        let disc_key = match Self::sum_type_discriminant(sum_ty) {
            Some(k) => k,
            None => return self.null_value_for(result_ty),
        };
        let self_name = Self::sum_recursive_self_name(sum_ty);
        let variants = match sum_ty {
            Type::Union(vs) => vs,
            _ => return self.null_value_for(result_ty),
        };
        if field == disc_key {
            return self.sumnode_discriminant_get(node, sum_ty, &disc_key, result_ty);
        }
        // A field shared by several variants at different offsets or with different slot types has
        // no single static slot: dispatch on the node's runtime tag.
        let mut declaring: Vec<(u32, indexmap::IndexMap<String, Type>)> = Vec::new();
        let mut variant_count = 0usize;
        for (i, v) in variants.iter().enumerate() {
            if let Type::Object { fields, .. } = v {
                variant_count += 1;
                let payload = Self::sumnode_variant_payload_fields(fields, &disc_key);
                if payload.contains_key(field) {
                    declaring.push((i as u32, payload));
                }
            }
        }
        let slot_of = |p: &indexmap::IndexMap<String, Type>| {
            let fty = match p.get(field) {
                Some(Type::StrLit(_)) => Some(Type::Str),
                other => other.cloned(),
            };
            (Self::sumnode_field_offset(p, field), fty)
        };
        let first_slot = declaring.first().map(|(_, p)| slot_of(p));
        let divergent = declaring.iter().any(|(_, p)| Some(slot_of(p)) != first_slot);
        if divergent {
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            let i32_ty = self.context.i32_type();
            // A sum-typed result is the node pointer itself, not a box.
            let boxed_result = Self::is_union_type(result_ty)
                && !Self::is_sum_type(result_ty)
                && Type::nullable_sum(result_ty).is_none();
            let result_llvm: inkwell::types::BasicTypeEnum<'ctx> = if Self::is_union_type(result_ty) {
                self.context.ptr_type(AddressSpace::default()).into()
            } else {
                self.llvm_type(result_ty)
            };
            let tag = self.sumnode_tag_load(node);
            let merge_bb = self.context.append_basic_block(llvm_fn, "sumnode_fget_merge");
            let default_bb = self.context.append_basic_block(llvm_fn, "sumnode_fget_default");
            let arms: Vec<_> = declaring.iter().map(|_| self.context.append_basic_block(llvm_fn, "sumnode_fget_arm")).collect();
            let cases: Vec<_> = declaring.iter().zip(&arms).map(|((t, _), bb)| (i32_ty.const_int(*t as u64, false), *bb)).collect();
            self.builder.switch(tag, default_bb, &cases);
            let mut incoming: Vec<(BasicValueEnum<'ctx>, inkwell::basic_block::BasicBlock<'ctx>)> = Vec::new();
            self.builder.position_at_end(default_bb);
            if declaring.len() == variant_count {
                self.builder.unreachable();
            } else {
                let absent: BasicValueEnum<'ctx> = if boxed_result {
                    self.null_value_for(result_ty)
                } else {
                    result_llvm.const_zero()
                };
                incoming.push((absent, self.builder.get_insert_block().unwrap()));
                self.builder.unconditional_branch(merge_bb);
            }
            for ((_, payload), bb) in declaring.iter().zip(&arms) {
                self.builder.position_at_end(*bb);
                let fty = &payload[field];
                let is_recursive = self_name.as_deref().is_some_and(|n| Self::is_sum_recursive_child(fty, n));
                // Only a variant whose slot matches the read's type can be the node here: the others
                // were ruled out by the pattern or narrowing that typed the read.
                let slot_llvm: inkwell::types::BasicTypeEnum<'ctx> = if is_recursive {
                    self.context.ptr_type(AddressSpace::default()).into()
                } else if fty.is_pure_int_lit_union() {
                    i32_ty.into()
                } else {
                    self.llvm_type(fty)
                };
                if !boxed_result && slot_llvm != result_llvm {
                    self.builder.unreachable();
                    continue;
                }
                let val = if is_recursive {
                    let child = self.sumnode_child_load(node, field, payload);
                    if boxed_result {
                        let i64_ty = self.context.i64_type();
                        let as_int = self.builder.ptr_to_int(child.into_pointer_value(), i64_ty, "sumnode_child_i");
                        let is_null = self.builder.int_compare(inkwell::IntPredicate::EQ, as_int, i64_ty.const_zero(), "sumnode_child_null");
                        let i8_ty = self.context.i8_type();
                        let tag_v = self.builder.select(
                            is_null,
                            i8_ty.const_int(lin_common::tags::TAG_NULL as u64, false),
                            i8_ty.const_int(lin_common::tags::TAG_SUMNODE as u64, false),
                            "sumnode_child_tag",
                        ).into_int_value();
                        self.stack_view_box(tag_v, as_int).into()
                    } else {
                        child
                    }
                } else if boxed_result && !Self::is_union_type(fty) {
                    // The IR treats a union field read as a borrowed view of a box that already
                    // exists, and clones it wherever it escapes, so a slot that holds a bare value
                    // is wrapped in a scratch box rather than a heap one nobody would free.
                    let sealed = matches!(fty, Type::Object { .. }) && Self::sealed_fields(fty).is_some();
                    let boxable = Self::is_flat_scalar(fty)
                        || matches!(fty, Type::Bool | Type::Str | Type::StrLit(_) | Type::Array(_) | Type::FixedArray(_))
                        || sealed;
                    if boxable {
                        let raw = self.sumnode_field_get(node, field, payload, fty);
                        if sealed {
                            let p = self.builder.ptr_to_int(raw.into_pointer_value(), self.context.i64_type(), "sumnode_rec_i");
                            let tag_v = self.context.i8_type().const_int(lin_common::tags::TAG_RECORD as u64, false);
                            self.stack_view_box(tag_v, p).into()
                        } else {
                            self.build_tagged_val_alloca(&raw, fty).into()
                        }
                    } else {
                        self.sumnode_field_get(node, field, payload, result_ty)
                    }
                } else {
                    self.sumnode_field_get(node, field, payload, result_ty)
                };
                incoming.push((val, self.builder.get_insert_block().unwrap()));
                self.builder.unconditional_branch(merge_bb);
            }
            self.builder.position_at_end(merge_bb);
            let phi = self.builder.phi(result_llvm, "sumnode_fget_phi");
            for (v, bb) in &incoming {
                phi.add_incoming(&[(v, *bb)]);
            }
            return phi.as_basic_value();
        }
        // Find the variant payload that declares `field`, and whether it is a recursive child.
        for v in variants {
            if let Type::Object { fields, .. } = v {
                let payload = Self::sumnode_variant_payload_fields(fields, &disc_key);
                if let Some(fty) = payload.get(field) {
                    let is_recursive = self_name
                        .as_deref()
                        .is_some_and(|n| Self::is_sum_recursive_child(fty, n));
                    if is_recursive {
                        return self.sumnode_child_load(node, field, &payload);
                    }
                    // Scalar payload field: const-offset value load via the variant payload layout.
                    return self.sumnode_field_get(node, field, &payload, result_ty);
                }
            }
        }
        // Field not in any variant payload (e.g. the discriminant, or a statically-absent key) → Null.
        self.null_value_for(result_ty)
    }

    /// The discriminant is not stored as a field: the node's inline tag says which literal it is.
    fn sumnode_discriminant_get(
        &mut self,
        node: BasicValueEnum<'ctx>,
        sum_ty: &Type,
        disc_key: &str,
        result_ty: &Type,
    ) -> BasicValueEnum<'ctx> {
        let Type::Union(variants) = sum_ty else { return self.null_value_for(result_ty) };
        let tags: Vec<(u64, String)> = variants
            .iter()
            .enumerate()
            .filter_map(|(i, v)| match v {
                Type::Object { fields, .. } => match fields.get(disc_key) {
                    Some(Type::StrLit(s)) => Some((i as u64, s.clone())),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
        let i32_ty = self.context.i32_type();
        let tag = self.sumnode_tag_load(node);
        let merge_bb = self.context.append_basic_block(llvm_fn, "sumnode_disc_merge");
        let default_bb = self.context.append_basic_block(llvm_fn, "sumnode_disc_default");
        let arms: Vec<_> = tags.iter().map(|_| self.context.append_basic_block(llvm_fn, "sumnode_disc_arm")).collect();
        let cases: Vec<_> = tags.iter().zip(&arms).map(|((t, _), bb)| (i32_ty.const_int(*t, false), *bb)).collect();
        self.builder.switch(tag, default_bb, &cases);
        self.builder.position_at_end(default_bb);
        self.builder.unreachable();
        let mut incoming = Vec::new();
        for ((_, disc), bb) in tags.iter().zip(&arms) {
            self.builder.position_at_end(*bb);
            let lit = self.compile_string_lit(disc);
            // A union result is a borrowed view of a box, as for a payload field.
            let val: BasicValueEnum<'ctx> = if Self::is_union_type(result_ty) {
                self.build_tagged_val_alloca(&lit, &Type::Str).into()
            } else {
                self.compile_ir_coerce(lit, &Type::StrLit(disc.clone()), result_ty)
            };
            incoming.push((val, self.builder.get_insert_block().unwrap()));
            self.builder.unconditional_branch(merge_bb);
        }
        self.builder.position_at_end(merge_bb);
        let phi = self.builder.phi(incoming[0].0.get_type(), "sumnode_disc");
        for (v, bb) in &incoming {
            phi.add_incoming(&[(v, *bb)]);
        }
        phi.as_basic_value()
    }

    /// The borrowed `*SumNode` in the recursive child slot `field` of a node holding the variant
    /// with `variant_payload`. Variants lay their fields out independently, so the offset is that
    /// variant's own.
    pub(crate) fn sumnode_child_load(
        &mut self,
        node: BasicValueEnum<'ctx>,
        field: &str,
        variant_payload: &indexmap::IndexMap<String, Type>,
    ) -> BasicValueEnum<'ctx> {
        let offset = self.context.i64_type().const_int(Self::sumnode_field_offset(variant_payload, field), false);
        let base = node.into_pointer_value();
        let p = unsafe { self.builder.gep(self.context.i8_type(), base, &[offset], "sumnode_child_p") };
        self.builder.load(self.context.ptr_type(AddressSpace::default()), p, "sumnode_child")
    }

    /// Read a SCALAR payload field of a `SumNode` by constant offset (the value's variant is known —
    /// from a narrowed match arm — so the payload field offset is statically resolvable). For the
    /// discriminant field, materialize the variant's StrLit (the tag identifies it). `variant_payload`
    /// is the narrowed variant's payload field map.
    pub(crate) fn sumnode_field_get(
        &mut self,
        node: BasicValueEnum<'ctx>,
        field: &str,
        variant_payload: &indexmap::IndexMap<String, Type>,
        result_ty: &Type,
    ) -> BasicValueEnum<'ctx> {
        let Some(fld_ty) = variant_payload.get(field).cloned() else {
            // Field not in this variant's payload (e.g. the discriminant, or an absent key) → Null.
            return self.null_value_for(result_ty);
        };
        let offset = Self::sumnode_field_offset(variant_payload, field);
        let i64_ty = self.context.i64_type();
        let i8_ty = self.context.i8_type();
        let base = node.into_pointer_value();
        if Self::field_slot(&fld_ty).is_tagged() {
            let p = unsafe { self.builder.gep(i8_ty, base, &[i64_ty.const_int(offset, false)], "sumnode_tag_slot") };
            return self.tagged_slot_read_as(p.into(), result_ty);
        }
        let is_ilu = fld_ty.is_pure_int_lit_union();
        // A pure-IntLit-union slot is an inline i32 (4 bytes), not the 8-byte pointer `llvm_type`
        // reports for a Union.
        let llvm_fld = if is_ilu { self.context.i32_type().into() } else { self.llvm_type(&fld_ty) };
        let p = unsafe { self.builder.gep(i8_ty, base, &[i64_ty.const_int(offset, false)], "sumnode_fld_p") };
        let loaded = self.builder.load(llvm_fld, p, "sumnode_fld");
        if is_ilu {
            if result_ty.is_pure_int_lit_union() || matches!(result_ty, Type::Union(_) | Type::TypeVar(_)) {
                return self.builder.call(self.rt.box_int32, &[loaded.into()], "ilu_sum_box")
                    .try_as_basic_value().unwrap_basic();
            }
            return self.compile_ir_coerce(loaded, &Type::Int32, result_ty);
        }
        // A nullable record slot (PERFORMANCE.md § Nullable record fields in sums) read at another nullable-record form of the same record
        // (`Named(B) | Null` slot, unrolled `{..B..} | Null` result) is the same raw pointer;
        // `compile_ir_coerce` has no repr here and would box it as a union.
        if Self::is_sum_nullable_record_field(&fld_ty) && Self::is_sum_nullable_record_field(result_ty) {
            return loaded;
        }
        if &fld_ty == result_ty { loaded } else { self.compile_ir_coerce(loaded, &fld_ty, result_ty) }
    }

    /// Materialize a `SumNode` into a fresh `LinMap*` (Phase 2: open-object/TAG_MAP backing) for
    /// a dynamic edge (toString / AnyVal-serialize / keys / spread / `==` vs a non-sum value / FFI /
    /// transfer). Returns a +1 `LinMap*`. `sum_ty` is the static sum type.
    ///
    /// Emits a per-variant switch (each variant materialises its own concrete shape), merging the
    /// resulting `LinMap*` at a phi.
    pub(crate) fn sumnode_materialize_to_map(
        &mut self,
        node: BasicValueEnum<'ctx>,
        sum_ty: &Type,
        _llvm_fn: inkwell::values::FunctionValue<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        // A recursive sum type can NOT be materialized by inlining the per-variant switch (a recursive
        // child would inline another full switch → infinite codegen). Build (once) a memoized
        // per-sum-type materializer FUNCTION that calls ITSELF for recursive children (runtime
        // recursion, terminating), and call it. A non-recursive sum type uses the same function (no
        // self-call) — uniform and still O(1)-ish per node.
        let func = self.get_or_build_sumnode_materializer(sum_ty, false);
        self.builder
            .call(func, &[node.into()], "sumnode_mat")
            .try_as_basic_value()
            .unwrap_basic()
    }

    /// As `sumnode_materialize_to_map`, but a recursive child is stored as a retained `TAG_SUMNODE` slot
    /// (O(1)) instead of being materialized recursively: only the one node's own fields are copied.
    pub(crate) fn sumnode_materialize_shallow(
        &mut self,
        node: BasicValueEnum<'ctx>,
        sum_ty: &Type,
    ) -> BasicValueEnum<'ctx> {
        let func = self.get_or_build_sumnode_materializer(sum_ty, true);
        self.builder
            .call(func, &[node.into()], "sumnode_mat1")
            .try_as_basic_value()
            .unwrap_basic()
    }

    /// Backwards-compat alias.
    #[allow(dead_code)]
    pub(crate) fn sumnode_materialize_to_object(
        &mut self,
        node: BasicValueEnum<'ctx>,
        sum_ty: &Type,
        llvm_fn: inkwell::values::FunctionValue<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        self.sumnode_materialize_to_map(node, sum_ty, llvm_fn)
    }

    /// Build (and memoize) the per-sum-type materializer `lin_summat_<key>(node: ptr) -> ptr`: it
    /// reads the node's inline tag, switches to the matching variant, and builds a fresh `LinMap`
    /// with the discriminant StrLit + each payload field. A SCALAR field is boxed directly; a
    /// RECURSIVE CHILD (`*SumNode`) is materialized by a RECURSIVE CALL to this same function
    /// (so the whole tree serialises). Returns a +1 `LinMap*`. Children are BORROWED (read by
    /// const offset, never released here); the per-field box shells are reclaimed after `map_set`
    /// retains. Memoized by the sum type's shape so it is emitted once.
    pub(crate) fn get_or_build_sumnode_materializer(&mut self, sum_ty: &Type, shallow: bool) -> inkwell::values::FunctionValue<'ctx> {
        let canon = Type::sum_canon(sum_ty);
        let sum_ty = &canon;
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i32_ty = self.context.i32_type();
        let disc_key = Self::sum_type_discriminant(sum_ty).expect("sumnode_materialize: not a sum type");
        let self_name = Self::sum_recursive_self_name(sum_ty);
        let key = format!("lin_summat{}_{:x}", if shallow { "1" } else { "" }, Self::sum_layout_hash(sum_ty));
        if let Some(f) = self.module.get_function(&key) {
            return f;
        }
        let variants = match sum_ty {
            Type::Union(vs) => vs.clone(),
            _ => unreachable!(),
        };
        let saved_block = self.builder.get_insert_block();
        let saved_dbg = self.enter_helper_fn_dbg();
        let fn_ty = ptr_ty.fn_type(&[ptr_ty.into()], false);
        let func = self.module.add_function(&key, fn_ty, None);
        let entry = self.context.append_basic_block(func, "entry");
        self.builder.position_at_end(entry);
        let node: BasicValueEnum<'ctx> = func.get_nth_param(0).unwrap();
        let free_box_shell = self.get_or_declare_fn("lin_tagged_free_box", self.context.void_type().fn_type(&[ptr_ty.into()], false));
        let mut variant_bodies: Vec<(u32, indexmap::IndexMap<String, Type>, String)> = Vec::new();
        for (i, v) in variants.iter().enumerate() {
            if let Type::Object { fields, .. } = v {
                let disc_val = match fields.get(&disc_key) {
                    Some(Type::StrLit(s)) => s.clone(),
                    _ => continue,
                };
                let payload = Self::sumnode_variant_payload_fields(fields, &disc_key);
                variant_bodies.push((i as u32, payload, disc_val));
            }
        }
        let merge_bb = self.context.append_basic_block(func, "sumnode_mat_merge");
        let default_bb = self.context.append_basic_block(func, "sumnode_mat_default");
        let blocks: Vec<inkwell::basic_block::BasicBlock<'ctx>> = variant_bodies
            .iter()
            .map(|_| self.context.append_basic_block(func, "sumnode_mat_arm"))
            .collect();
        let tag = self.sumnode_tag_load(node);
        let cases: Vec<(inkwell::values::IntValue<'ctx>, inkwell::basic_block::BasicBlock<'ctx>)> = variant_bodies
            .iter()
            .enumerate()
            .map(|(idx, (tagv, _, _))| (i32_ty.const_int(*tagv as u64, false), blocks[idx]))
            .collect();
        self.builder.switch(tag, default_bb, &cases);
        let mut incoming: Vec<(inkwell::values::PointerValue<'ctx>, inkwell::basic_block::BasicBlock<'ctx>)> = Vec::new();
        // Default arm: defensive empty map (the tag is always valid).
        self.builder.position_at_end(default_bb);
        let def_obj = self.builder.call(self.rt.map_alloc, &[i32_ty.const_int(0, false).into(), i32_ty.const_zero().into()], "sumnode_mat_def").try_as_basic_value().unwrap_basic().into_pointer_value();
        let def_pred = self.builder.get_insert_block().unwrap();
        self.builder.unconditional_branch(merge_bb);
        incoming.push((def_obj, def_pred));
        for (idx, (_tagv, payload, disc_val)) in variant_bodies.iter().enumerate() {
            self.builder.position_at_end(blocks[idx]);
            let nfields = (payload.len() + 1) as u64;
            let obj = self.builder.call(self.rt.map_alloc, &[i32_ty.const_int(nfields, false).into(), i32_ty.const_zero().into()], "sumnode_mat_obj").try_as_basic_value().unwrap_basic().into_pointer_value();
            let dk = self.compile_string_lit(&disc_key).into_pointer_value();
            let dv_raw = self.compile_string_lit(disc_val);
            let dv_box = self.box_value(dv_raw, &Type::Str);
            self.builder.call(self.rt.map_set, &[obj.into(), dk.into(), dv_box.into()], "");
            if dv_box.is_pointer_value() {
                self.builder.call(free_box_shell, &[dv_box.into()], "");
            }
            for (k, fty) in payload.iter() {
                let key_str = self.compile_string_lit(k).into_pointer_value();
                let is_recursive = self_name
                    .as_deref()
                    .is_some_and(|n| Self::is_sum_recursive_child(fty, n));
                if is_recursive {
                    // Recursive child: read the borrowed `*SumNode`, materialize it via a SELF-CALL,
                    // box as TAG_MAP. Child is borrowed — not released; the materialized map is
                    // a fresh +1 that `map_set` retains, so we release our copy after.
                    let child = self.sumnode_child_load(node, k, payload);
                    let nullable = self_name.as_deref().is_some_and(|n| Self::is_sum_nullable_child(fty, n));
                    if shallow {
                        let join_bb = self.context.append_basic_block(func, "sumnode_mat1_cjoin");
                        if nullable {
                            let i64_ty = self.context.i64_type();
                            let pi = self.builder.ptr_to_int(child.into_pointer_value(), i64_ty, "sumnode_mat1_c2i");
                            let is_null = self.builder.int_compare(inkwell::IntPredicate::EQ, pi, i64_ty.const_zero(), "sumnode_mat1_cnull");
                            let null_bb = self.context.append_basic_block(func, "sumnode_mat1_cnull");
                            let nn_bb = self.context.append_basic_block(func, "sumnode_mat1_cnn");
                            self.builder.conditional_branch(is_null, null_bb, nn_bb);
                            self.builder.position_at_end(null_bb);
                            let nb = self.builder.call(self.rt.box_null, &[], "sumnode_mat1_nullbox").try_as_basic_value().unwrap_basic();
                            self.builder.call(self.rt.map_set, &[obj.into(), key_str.into(), nb.into()], "");
                            self.builder.call(self.rt.tagged_release, &[nb.into()], "");
                            self.builder.unconditional_branch(join_bb);
                            self.builder.position_at_end(nn_bb);
                        }
                        let kp = self.compile_ir_box_keep_sumnode(child);
                        self.builder.call(self.rt.map_set, &[obj.into(), key_str.into(), kp.into()], "");
                        self.builder.call(free_box_shell, &[kp.into()], "");
                        self.builder.unconditional_branch(join_bb);
                        self.builder.position_at_end(join_bb);
                        continue;
                    }
                    let boxed: BasicValueEnum<'ctx> = if nullable {
                        // Nullable child slot (PERFORMANCE.md § Nullable sum children): null → the null box (a null pointer, so
                        // the release below is a no-op), else materialize as for a plain child.
                        let i64_ty = self.context.i64_type();
                        let pi = self.builder.ptr_to_int(child.into_pointer_value(), i64_ty, "sumnode_mat_c2i");
                        let is_null = self.builder.int_compare(inkwell::IntPredicate::EQ, pi, i64_ty.const_zero(), "sumnode_mat_cnull");
                        let null_bb = self.context.append_basic_block(func, "sumnode_mat_cnull");
                        let nn_bb = self.context.append_basic_block(func, "sumnode_mat_cnn");
                        let join_bb = self.context.append_basic_block(func, "sumnode_mat_cjoin");
                        self.builder.conditional_branch(is_null, null_bb, nn_bb);
                        self.builder.position_at_end(null_bb);
                        let null_box = self.builder.call(self.rt.box_null, &[], "sumnode_mat_nullbox").try_as_basic_value().unwrap_basic();
                        let null_pred = self.builder.get_insert_block().unwrap();
                        self.builder.unconditional_branch(join_bb);
                        self.builder.position_at_end(nn_bb);
                        let child_obj = self.builder.call(func, &[child.into()], "sumnode_mat_child").try_as_basic_value().unwrap_basic();
                        let b = self.box_map_of(child_obj);
                        let nn_pred = self.builder.get_insert_block().unwrap();
                        self.builder.unconditional_branch(join_bb);
                        self.builder.position_at_end(join_bb);
                        let phi = self.builder.phi(ptr_ty, "sumnode_mat_cphi");
                        phi.add_incoming(&[(&null_box, null_pred), (&b, nn_pred)]);
                        phi.as_basic_value()
                    } else {
                        let child_obj = self.builder.call(func, &[child.into()], "sumnode_mat_child").try_as_basic_value().unwrap_basic();
                        self.box_map_of(child_obj)
                    };
                    self.builder.call(self.rt.map_set, &[obj.into(), key_str.into(), boxed.into()], "");
                    if boxed.is_pointer_value() {
                        self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
                    }
                    continue;
                }
                // Heap-field SumNode Stage 3: a heap field (String/Array/nested-sealed) is stored
                // as an owned interior pointer in the node. Read it directly (BORROWED — the node
                // still owns it), box it, set it in the map (map_set retains), then free the
                // box shell. The node remains the sole RC owner; the map takes its own reference
                // via map_set's retain (+1). When the map is later released it decrements back to
                // the original RC; the SumDesc drop walk performs the final decrement on release.
                //
                // CRITICAL: use `lin_tagged_free_box` (shell-only) NOT `lin_tagged_release`
                // (inner+shell). `lin_tagged_release` would decrement the inner payload RC, leaving
                // the map holding it at the original RC with NO extra ref — when the map is then
                // released the inner RC hits 0 and the payload is freed. The SumDesc walk then
                // tries a second release → double-free (observed as `lin_string_release: refcount
                // underflow`). The exception is when `box_value` yields a FRESH +1 (nested sealed
                // record → materialized map; sum-type child → materialized map): in those cases
                // the boxed value is independently owned, so `tagged_release` IS correct.
                if Self::is_sum_nullable_record_field(fty) {
                    // Nullable record slot (PERFORMANCE.md § Nullable record fields in sums): a raw nullable `*sealed P` (borrowed). Box
                    // it as the null box or a fresh TAG_RECORD box (which retains the struct);
                    // `map_set` takes its own copy, so release ours (shell + the extra retain).
                    let v = self.sumnode_field_get(node, k, payload, fty);
                    let boxed = self.box_nullable_record(v.into_pointer_value(), func);
                    self.builder.call(self.rt.map_set, &[obj.into(), key_str.into(), boxed.into()], "");
                    self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
                    continue;
                }
                if Self::field_slot(fty).is_tagged() {
                    // The inline slot is a borrowed `TaggedVal*`: `map_set` copies it and retains the payload.
                    let off = self.context.i64_type().const_int(Self::sumnode_field_offset(payload, k), false);
                    let slot = unsafe { self.builder.gep(self.context.i8_type(), node.into_pointer_value(), &[off], "sumnode_mat_tslot") };
                    self.builder.call(self.rt.map_set, &[obj.into(), key_str.into(), slot.into()], "");
                    continue;
                }
                if Self::field_slot(fty).is_heap() && !Self::is_sum_scalar_field(fty) {
                    let v = self.sumnode_field_get(node, k, payload, fty);
                    let boxed = self.box_value(v, fty);
                    self.builder.call(self.rt.map_set, &[obj.into(), key_str.into(), boxed.into()], "");
                    if boxed.is_pointer_value() {
                        if Self::box_value_yields_fresh_owned(fty) {
                            self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
                        } else {
                            self.builder.call(free_box_shell, &[boxed.into()], "");
                        }
                    }
                    continue;
                }
                let v = self.sumnode_field_get(node, k, payload, fty);
                let boxed = self.box_value(v, fty);
                self.builder.call(self.rt.map_set, &[obj.into(), key_str.into(), boxed.into()], "");
                if boxed.is_pointer_value() {
                    self.builder.call(self.rt.tagged_release, &[boxed.into()], "");
                }
            }
            let pred = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(merge_bb);
            incoming.push((obj, pred));
        }
        self.builder.position_at_end(merge_bb);
        let phi = self.builder.phi(ptr_ty, "sumnode_mat_phi");
        let refs: Vec<(&dyn inkwell::values::BasicValue<'ctx>, inkwell::basic_block::BasicBlock<'ctx>)> =
            incoming.iter().map(|(v, b)| (v as &dyn inkwell::values::BasicValue<'ctx>, *b)).collect();
        phi.add_incoming(&refs);
        self.builder.r#return(Some(&phi.as_basic_value()));
        // Restore the caller's insertion point.
        if let Some(b) = saved_block {
            self.builder.position_at_end(b);
        }
        self.leave_helper_fn_dbg(saved_dbg);
        func
    }

    /// Project a `SumNode` source into a FRESH sealed-record struct of `target_fields` (the matched
    /// variant record, inside a narrowed `match` arm). The variant is known statically from
    /// `target_fields`' discriminant value. Each scalar payload field is copied from the node by
    /// const offset; the discriminant field (a StrLit) is materialized as the interned literal. Used
    /// by `compile_ir_coerce` for a sum→variant-record Coerce (the arm-entry narrowing). Non-mutating:
    /// the source SumNode keeps its own ownership. Returns a +1 sealed struct.
    pub(crate) fn sumnode_project_to_sealed(
        &mut self,
        node: BasicValueEnum<'ctx>,
        sum_ty: &Type,
        target_fields: &indexmap::IndexMap<String, Type>,
    ) -> BasicValueEnum<'ctx> {
        let canon = Type::sum_canon(sum_ty);
        let sum_ty = &canon;
        let disc_key = Self::sum_type_discriminant(sum_ty).expect("sumnode_project: not a sum type");
        // The target variant's discriminant value (its StrLit in target_fields).
        let disc_val = match target_fields.get(&disc_key) {
            Some(Type::StrLit(s)) => s.clone(),
            _ => {
                // Target is not a single concrete variant — cannot project; return null (defensive).
                return self.context.ptr_type(AddressSpace::default()).const_null().into();
            }
        };
        let payload = Self::sumnode_variant_by_disc(sum_ty, &disc_val).unwrap_or_default();
        let vals: Vec<(String, BasicValueEnum<'ctx>, Type, bool)> = target_fields
            .iter()
            .map(|(k, fty)| {
                if k == &disc_key {
                    // discriminant StrLit → interned immortal LinString (already-owned, no retain).
                    let s = self.compile_string_lit(&disc_val);
                    (k.clone(), s, fty.clone(), true)
                } else {
                    let v = self.sumnode_field_get(node, k, &payload, fty);
                    (k.clone(), v, fty.clone(), false)
                }
            })
            .collect();
        self.sealed_construct(target_fields, &vals)
    }

    /// Reconstruct a fresh `SumNode` from a BOXED object / AnyVal source (`src`, statically `src_ty`):
    /// the reverse boundary (an AnyVal value coerced into a sum type, e.g. `fromJson`). Reads the
    /// discriminant key, switches on its string value to the matching variant, and builds that
    /// variant's node by reading each scalar payload field with `lin_object_get`+unbox. Returns a +1
    /// SumNode. Defensive default arm builds the first variant's node (the checker guarantees a valid
    /// discriminant for a well-typed coercion).
    pub(crate) fn sumnode_project_from_boxed(
        &mut self,
        src: BasicValueEnum<'ctx>,
        src_ty: &Type,
        sum_ty: &Type,
        _llvm_fn: inkwell::values::FunctionValue<'ctx>,
    ) -> BasicValueEnum<'ctx> {
        self.sumnode_from_boxed(src, src_ty, sum_ty, false)
    }

    /// [`Codegen::sumnode_project_from_boxed`]. Where the box holds a node of another layout the
    /// result is a copy, which refuses writes unless it is the slot's `own`.
    pub(crate) fn sumnode_from_boxed(
        &mut self,
        src: BasicValueEnum<'ctx>,
        src_ty: &Type,
        sum_ty: &Type,
        own: bool,
    ) -> BasicValueEnum<'ctx> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        // KEEP-PACKED-THROUGH-RECORD-FIELDS fast path: when `src` is a BOXED union/AnyVal value (so it
        // is a `TaggedVal*`), its payload MAY be a keep-packed `*SumNode` (TAG_SUMNODE — the cursor
        // zero-copy store) or a materialized `LinMap` (TAG_MAP). Tag-dispatch: a TAG_SUMNODE box's
        // payload IS already the projected node, so just unwrap it + retain (zero copy); TAG_MAP →
        // unbox to the LinMap and run the per-type projector (rebuild). This centralizes the
        // keep-packed read-back so EVERY caller (the arg/slot Coerce, `unbox_tagged_val_to_type`,
        // Index) gets it. Only when `src_ty` is a union is `src` a box we may probe; a non-union
        // `src` is a raw `LinMap*` (e.g. a match-narrowed, already-unboxed scrutinee) whose first
        // bytes are NOT a tag — never probe it, project directly. The runtime-tag dispatch is the
        // soundness mechanism: no static store/read agreement is required.
        if Self::is_union_type(src_ty) && src.is_pointer_value() {
            let llvm_fn = self.builder.get_insert_block().unwrap().get_parent().unwrap();
            let i8_ty = self.context.i8_type();
            let tag = self.builder.call(self.rt.get_tag, &[src.into()], "pfb_tag").try_as_basic_value().unwrap_basic().into_int_value();
            let is_kp = self.builder.int_compare(
                inkwell::IntPredicate::EQ, tag, i8_ty.const_int(lin_common::tags::TAG_SUMNODE as u64, false), "pfb_is_kp");
            let kp_bb = self.context.append_basic_block(llvm_fn, "pfb_kp");
            let kp_same_bb = self.context.append_basic_block(llvm_fn, "pfb_kp_same");
            let proj_bb = self.context.append_basic_block(llvm_fn, "pfb_proj");
            let merge_bb = self.context.append_basic_block(llvm_fn, "pfb_merge");
            // Built before branching: it may emit the materializer (which restores the insert point).
            let want_desc = self.sumnode_descriptor(sum_ty);
            self.builder.conditional_branch(is_kp, kp_bb, proj_bb);
            // KEEP-PACKED: the payload is a `*SumNode`, but of WHICH sum type? A node of a different
            // sum type has a different layout, so reusing it would read its fields at the wrong
            // offsets. Compare the node's descriptor pointer (offset 8; one global per sum-type shape)
            // with the target's: equal -> reuse (unwrap + retain, zero copy); otherwise fall to the
            // materialize-and-project path below, which reads it by field name (and faults with a clear
            // error if it is not this sum type).
            self.builder.position_at_end(kp_bb);
            let node = self.builder.call(self.rt.unbox_ptr, &[src.into()], "pfb_kp_node").try_as_basic_value().unwrap_basic();
            let i64_ty = self.context.i64_type();
            let desc_p = unsafe { self.builder.gep(i8_ty, node.into_pointer_value(), &[i64_ty.const_int(8, false)], "pfb_kp_descp") };
            let have_desc = self.builder.load(ptr_ty, desc_p, "pfb_kp_desc");
            let same = self.builder.int_compare(
                inkwell::IntPredicate::EQ,
                have_desc.into_pointer_value(),
                want_desc,
                "pfb_kp_samety",
            );
            // A node of another sum that holds sums may contain itself, which only the copier follows.
            // The copier also makes a writable node, where the map a node is read as refuses writes.
            let canon = Type::sum_canon(sum_ty);
            let other_bb = if own || self.sum_holds_sums(&canon) {
                self.context.append_basic_block(llvm_fn, "pfb_kp_other")
            } else {
                proj_bb
            };
            self.builder.conditional_branch(same, kp_same_bb, other_bb);
            let mut copied = None;
            if other_bb != proj_bb {
                self.builder.position_at_end(other_bb);
                let copy = self.sumnode_copy(node, sum_ty);
                if !own {
                    let mark = self.get_or_declare_fn("lin_sumnode_mark_copy", self.context.void_type().fn_type(&[ptr_ty.into()], false));
                    self.builder.call(mark, &[copy.into()], "");
                }
                copied = Some((copy, self.builder.get_insert_block().unwrap()));
                self.builder.unconditional_branch(merge_bb);
            }
            self.builder.position_at_end(kp_same_bb);
            self.emit_rc_retain_inline(node.into_pointer_value());
            let kp_pred = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(merge_bb);
            // MATERIALIZED (TAG_MAP) box: unbox to the LinMap and run the projector.
            self.builder.position_at_end(proj_bb);
            // The box holds a TAG_MAP, or (stage 7 / D2: every anonymous record literal is a packed
            // struct now) a TAG_RECORD. `map_force` yields the `LinMap` either way (+1, retained for a
            // map, materialised for a record); the projector reads it by key, then we drop it.
            let container = self.builder.call(self.rt.map_force, &[src.into()], "sumnode_pfb_unbox").try_as_basic_value().unwrap_basic();
            let func = self.get_or_build_sumnode_projector(sum_ty);
            let map_release = self.rt.map_release;
            let proj = self
                .with_unwind_release(container, map_release, |cg| cg.builder.call(func, &[container.into()], "sumnode_pfb"))
                .try_as_basic_value()
                .unwrap_basic();
            self.builder.call(self.rt.map_release, &[container.into()], "");
            let proj_pred = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(merge_bb);
            self.builder.position_at_end(merge_bb);
            let phi = self.builder.phi(ptr_ty, "pfb_phi");
            phi.add_incoming(&[(&node, kp_pred), (&proj, proj_pred)]);
            if let Some((copy, pred)) = copied {
                phi.add_incoming(&[(&copy, pred)]);
            }
            return phi.as_basic_value();
        }
        // Non-union `src`: a raw `LinObject*` (or already-unboxed) — project directly, no tag probe.
        let func = self.get_or_build_sumnode_projector(sum_ty);
        self.builder
            .call(func, &[src.into()], "sumnode_pfb")
            .try_as_basic_value()
            .unwrap_basic()
    }

    /// Structural key of a sum type for naming its descriptor / projector / materializer globals. The
    /// `Debug` form includes the DISPLAY-ONLY `Object::name` / `Map::name`, so a node built where names
    /// were erased (a monomorphised specialisation) would never match the descriptor of the named
    /// target and every read would fall to the slow materialise-and-reproject path (#429).
    /// `erase_lambda_sets` already strips those names (it is what the monomorphization key uses).
    fn sum_layout_key(sum_ty: &Type) -> String {
        format!("{:?}", sum_ty.erase_lambda_sets())
    }

    pub(crate) fn sum_layout_hash(sum_ty: &Type) -> u64 {
        // FNV-1a: stable across toolchains, since the value is part of generated symbol names.
        Self::sum_layout_key(sum_ty)
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3))
    }

    /// `lin_tagged_int_fits` kind code of an integer payload field type (`None` for any other type).
    fn sumproj_int_kind(fty: &Type) -> Option<(u32, &'static str)> {
        match fty {
            Type::Int8 => Some((0, "Int8")),
            Type::Int16 => Some((1, "Int16")),
            Type::Int32 => Some((2, "Int32")),
            Type::Int64 => Some((3, "Int64")),
            Type::UInt8 => Some((4, "UInt8")),
            Type::UInt16 => Some((5, "UInt16")),
            Type::UInt32 => Some((6, "UInt32")),
            Type::UInt64 => Some((7, "UInt64")),
            _ => None,
        }
    }

    /// Integer boxed tags whose payload ALWAYS fits integer kind `kind` (a `lin_tagged_int_fits` code), as a
    /// bitmask over the tag byte: the common cases the generated check decides without a runtime call (#440).
    fn sumproj_int_always_fits_mask(kind: u32) -> u64 {
        use lin_common::tags::*;
        let bit = |t: u8| 1u64 << t;
        match kind {
            0 => bit(TAG_INT8),
            1 => bit(TAG_INT8) | bit(TAG_INT16) | bit(TAG_UINT8),
            2 => bit(TAG_INT8) | bit(TAG_INT16) | bit(TAG_INT32) | bit(TAG_UINT8) | bit(TAG_UINT16),
            3 => bit(TAG_INT8) | bit(TAG_INT16) | bit(TAG_INT32) | bit(TAG_INT64) | bit(TAG_UINT8) | bit(TAG_UINT16) | bit(TAG_UINT32),
            4 => bit(TAG_UINT8),
            5 => bit(TAG_UINT8) | bit(TAG_UINT16),
            6 => bit(TAG_UINT8) | bit(TAG_UINT16) | bit(TAG_UINT32),
            7 => bit(TAG_UINT8) | bit(TAG_UINT16) | bit(TAG_UINT32) | bit(TAG_UINT64),
            other => {
                debug_assert!(false, "sumproj_int_always_fits_mask: unknown kind {other}");
                0
            }
        }
    }

    /// Inclusive signed range of integer kind `kind` as read from a `TAG_INT64` payload (`lo..=hi`, as i64).
    fn sumproj_int_i64_range(kind: u32) -> (i64, i64) {
        match kind {
            0 => (i8::MIN as i64, i8::MAX as i64),
            1 => (i16::MIN as i64, i16::MAX as i64),
            2 => (i32::MIN as i64, i32::MAX as i64),
            3 => (i64::MIN, i64::MAX),
            4 => (0, u8::MAX as i64),
            5 => (0, u16::MAX as i64),
            6 => (0, u32::MAX as i64),
            7 => (0, i64::MAX),
            other => {
                debug_assert!(false, "sumproj_int_i64_range: unknown kind {other}");
                (0, -1)
            }
        }
    }

    /// For a boxed integer at `tagged` (tag already known to be an integer tag): `(is_i32_or_i64, value)`
    /// where `value` is the payload as an i64 -- a `TAG_INT32` payload is sign-extended from its low 32
    /// bits (what `num_as_i128` does), a `TAG_INT64` payload is taken whole. Every scalar boxer produces
    /// only these two tags (Int8/16/32 -> `lin_box_int32` sign-extended; UInt8/16/32 and Int64 ->
    /// `lin_box_int64`; UInt64 -> `lin_box_uint64`), so the other integer tags (flat-array element
    /// tags) and UInt64 take the runtime-call slow path.
    fn emit_boxed_int_inline(
        &mut self,
        tagged: inkwell::values::PointerValue<'ctx>,
    ) -> (inkwell::values::IntValue<'ctx>, inkwell::values::IntValue<'ctx>) {
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let tag = self.builder.load(i8_ty, tagged, "sumproj_itag").into_int_value();
        let payload_p = unsafe { self.builder.gep(i8_ty, tagged, &[i64_ty.const_int(8, false)], "sumproj_ipayp") };
        let payload = self.builder.load(i64_ty, payload_p, "sumproj_ipay").into_int_value();
        let is32 = self.builder.int_compare(
            inkwell::IntPredicate::EQ, tag, i8_ty.const_int(lin_common::tags::TAG_INT32 as u64, false), "sumproj_iis32");
        let is64 = self.builder.int_compare(
            inkwell::IntPredicate::EQ, tag, i8_ty.const_int(lin_common::tags::TAG_INT64 as u64, false), "sumproj_iis64");
        let lo32 = self.builder.int_truncate(payload, i32_ty, "sumproj_ilo32");
        let ext32 = self.builder.int_s_extend(lo32, i64_ty, "sumproj_iext32");
        let value = self.builder.select(is32, ext32, payload, "sumproj_ival").into_int_value();
        let either = self.builder.or(is32, is64, "sumproj_iok");
        (either, value)
    }

    /// After the tag check passed: reject an integer that does not fit the field's width instead of
    /// silently truncating it (#429). The tag decides the common cases INLINE (no runtime call): a tag
    /// whose whole range fits the target (`sumproj_int_always_fits_mask`), or a `TAG_INT32` /
    /// `TAG_INT64` payload compared against the target's bounds (`emit_boxed_int_inline`). Only the
    /// remaining cases (UInt64, the flat-array element tags) call `lin_tagged_int_fits`, which must
    /// agree with the inline path (tested). (A sum with an `Int32 | Null` field is not a `*SumNode`
    /// sum, so this projector never sees one.)
    fn emit_int_range_check(
        &mut self,
        func: inkwell::values::FunctionValue<'ctx>,
        tagged: inkwell::values::PointerValue<'ctx>,
        kind: u32,
        msg: &str,
    ) {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let i32_ty = self.context.i32_type();
        let i64_ty = self.context.i64_type();
        let ok_bb = self.context.append_basic_block(func, "sumproj_range_ok");
        let slow_bb = self.context.append_basic_block(func, "sumproj_range_slow");
        let fail_bb = self.context.append_basic_block(func, "sumproj_range_bad");
        let (is_i32_or_i64, value) = self.emit_boxed_int_inline(tagged);
        let tag = self.builder.load(i8_ty, tagged, "sumproj_rtag").into_int_value();
        let tag64 = self.builder.int_z_extend(tag, i64_ty, "sumproj_rtag64");
        let in_range = self.builder.int_compare(inkwell::IntPredicate::ULT, tag64, i64_ty.const_int(64, false), "sumproj_rinrange");
        let shamt = self.builder.select(in_range, tag64, i64_ty.const_zero(), "sumproj_rshamt").into_int_value();
        let shifted = self.builder.right_shift(i64_ty.const_int(Self::sumproj_int_always_fits_mask(kind), false), shamt, false, "sumproj_rshr");
        let low = self.builder.and(shifted, i64_ty.const_int(1, false), "sumproj_rlow");
        let hit = self.builder.int_compare(inkwell::IntPredicate::NE, low, i64_ty.const_zero(), "sumproj_rhit");
        let always = self.builder.and(hit, in_range, "sumproj_ralways");
        let (lo, hi) = Self::sumproj_int_i64_range(kind);
        let ge_lo = self.builder.int_compare(inkwell::IntPredicate::SGE, value, i64_ty.const_int(lo as u64, true), "sumproj_rge");
        let le_hi = self.builder.int_compare(inkwell::IntPredicate::SLE, value, i64_ty.const_int(hi as u64, true), "sumproj_rle");
        let in_bounds = self.builder.and(ge_lo, le_hi, "sumproj_rbounds");
        let bounds_ok = self.builder.and(is_i32_or_i64, in_bounds, "sumproj_rboundsok");
        let fast = self.builder.or(always, bounds_ok, "sumproj_rfast");
        self.builder.conditional_branch(fast, ok_bb, slow_bb);
        self.builder.position_at_end(slow_bb);
        let fits_fn = self.get_or_declare_fn("lin_tagged_int_fits", i8_ty.fn_type(&[ptr_ty.into(), i32_ty.into()], false));
        let fits = self.builder.call(fits_fn, &[tagged.into(), i32_ty.const_int(kind as u64, false).into()], "sumproj_fits")
            .try_as_basic_value().unwrap_basic().into_int_value();
        let ok = self.builder.int_compare(inkwell::IntPredicate::NE, fits, i8_ty.const_zero(), "sumproj_fits_ok");
        self.builder.conditional_branch(ok, ok_bb, fail_bb);
        self.builder.position_at_end(fail_bb);
        let m = self.compile_string_lit(msg);
        self.builder.call(self.rt.type_fault, &[m.into()], "");
        self.builder.unreachable();
        self.builder.position_at_end(ok_bb);
    }

    /// `IntLit(n)` field: after the integer tag check, require the value to equal `n` (it used to accept
    /// any integer, #440). A `TAG_INT32`/`TAG_INT64` payload is compared inline against the constant;
    /// any other integer tag (UInt64, flat element tags) calls `lin_tagged_int_is`.
    fn emit_int_lit_check(
        &mut self,
        func: inkwell::values::FunctionValue<'ctx>,
        tagged: inkwell::values::PointerValue<'ctx>,
        lit: i64,
        msg: &str,
    ) {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let ok_bb = self.context.append_basic_block(func, "sumproj_lit_ok");
        let slow_bb = self.context.append_basic_block(func, "sumproj_lit_slow");
        let fail_bb = self.context.append_basic_block(func, "sumproj_lit_bad");
        let (is_i32_or_i64, value) = self.emit_boxed_int_inline(tagged);
        let eq = self.builder.int_compare(inkwell::IntPredicate::EQ, value, i64_ty.const_int(lit as u64, true), "sumproj_lit_eqv");
        let fast = self.builder.and(is_i32_or_i64, eq, "sumproj_lit_fast");
        self.builder.conditional_branch(fast, ok_bb, slow_bb);
        self.builder.position_at_end(slow_bb);
        let is_fn = self.get_or_declare_fn("lin_tagged_int_is", i8_ty.fn_type(&[ptr_ty.into(), i64_ty.into()], false));
        let r = self.builder.call(is_fn, &[tagged.into(), i64_ty.const_int(lit as u64, true).into()], "sumproj_lit_eq")
            .try_as_basic_value().unwrap_basic().into_int_value();
        let ok = self.builder.int_compare(inkwell::IntPredicate::NE, r, i8_ty.const_zero(), "sumproj_lit_okc");
        self.builder.conditional_branch(ok, ok_bb, fail_bb);
        self.builder.position_at_end(fail_bb);
        let m = self.compile_string_lit(msg);
        self.builder.call(self.rt.type_fault, &[m.into()], "");
        self.builder.unreachable();
        self.builder.position_at_end(ok_bb);
    }

    /// Accepted boxed tags (bitmask) and a description for a required sum payload field type, or
    /// `None` for a field kind the projector does not tag-check (nullable / union / dynamic).
    fn sumproj_field_tag_mask(fty: &Type) -> Option<(u64, &'static str)> {
        use lin_common::tags::*;
        let bit = |t: u8| 1u64 << t;
        let ints = bit(TAG_INT8) | bit(TAG_INT16) | bit(TAG_INT32) | bit(TAG_INT64)
            | bit(TAG_UINT8) | bit(TAG_UINT16) | bit(TAG_UINT32) | bit(TAG_UINT64);
        match fty {
            Type::Int8 | Type::Int16 | Type::Int32 | Type::Int64 | Type::IntLit(_)
            | Type::UInt8 | Type::UInt16 | Type::UInt32 | Type::UInt64 => Some((ints, "an integer")),
            // A whole-number JSON value (`3`) is boxed as an integer; `lin_unbox_float64` converts it.
            Type::Float32 | Type::Float64 => Some((ints | bit(TAG_FLOAT32) | bit(TAG_FLOAT64), "a number")),
            Type::Bool => Some((bit(TAG_BOOL), "a boolean")),
            Type::Str | Type::StrLit(_) => Some((bit(TAG_STR), "a string")),
            Type::Array(_) => Some((bit(TAG_ARRAY), "an array")),
            Type::Object { .. } => Some((bit(TAG_MAP) | bit(TAG_RECORD) | bit(TAG_SUMNODE), "an object")),
            _ => None,
        }
    }

    /// Emit `if tagged is null || !(mask has tag(tagged)) { fault(msg) }` and continue in the ok block.
    fn emit_tag_mask_check(
        &mut self,
        func: inkwell::values::FunctionValue<'ctx>,
        tagged: inkwell::values::PointerValue<'ctx>,
        mask: u64,
        msg: &str,
    ) {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let i8_ty = self.context.i8_type();
        let i64_ty = self.context.i64_type();
        let nn_bb = self.context.append_basic_block(func, "sumproj_nn");
        let fail_bb = self.context.append_basic_block(func, "sumproj_bad");
        let ok_bb = self.context.append_basic_block(func, "sumproj_ok");
        let is_null = self.builder.int_compare(inkwell::IntPredicate::EQ, tagged, ptr_ty.const_null(), "sumproj_isnull");
        self.builder.conditional_branch(is_null, fail_bb, nn_bb);
        self.builder.position_at_end(nn_bb);
        let tag = self.builder.load(i8_ty, tagged, "sumproj_tag").into_int_value();
        let tag64 = self.builder.int_z_extend(tag, i64_ty, "sumproj_tag64");
        // `mask >> tag` is poison for tag >= 64: clamp the shift amount and require tag < 64.
        let in_range = self.builder.int_compare(inkwell::IntPredicate::ULT, tag64, i64_ty.const_int(64, false), "sumproj_inrange");
        let shamt = self.builder.select(in_range, tag64, i64_ty.const_zero(), "sumproj_shamt").into_int_value();
        let shifted = self.builder.right_shift(i64_ty.const_int(mask, false), shamt, false, "sumproj_shr");
        let low = self.builder.and(shifted, i64_ty.const_int(1, false), "sumproj_low");
        let hit = self.builder.int_compare(inkwell::IntPredicate::NE, low, i64_ty.const_zero(), "sumproj_hit");
        let good = self.builder.and(hit, in_range, "sumproj_good");
        self.builder.conditional_branch(good, ok_bb, fail_bb);
        self.builder.position_at_end(fail_bb);
        let m = self.compile_string_lit(msg);
        self.builder.call(self.rt.type_fault, &[m.into()], "");
        self.builder.unreachable();
        self.builder.position_at_end(ok_bb);
    }

    /// Build (and memoize) the per-sum-type projector `lin_sumproj_<key>(boxed_obj: ptr) -> *SumNode`:
    /// reads the boxed `LinObject`'s discriminant string, switches to the matching variant, reads each
    /// scalar payload field (+unbox) and each RECURSIVE child (via a SELF-CALL on the child's boxed
    /// object), and `sumnode_construct`s the +1 node. The reverse of the materializer. Memoized by the
    /// sum type's shape so it is emitted once and the recursion terminates at runtime.
    pub(crate) fn get_or_build_sumnode_projector(&mut self, sum_ty: &Type) -> inkwell::values::FunctionValue<'ctx> {
        self.sumnode_projector(sum_ty, false)
    }

    /// The projector of `sum_ty`, `(map) -> node`. A `copying` one, `(map, source node) -> node`, is the
    /// half of [`Self::get_or_build_sumnode_copier`] that reads the source's map: it enters the new node
    /// in the conversion's table before it fills the fields that hold sums.
    fn sumnode_projector(&mut self, sum_ty: &Type, copying: bool) -> inkwell::values::FunctionValue<'ctx> {
        let canon = Type::sum_canon(sum_ty);
        let sum_ty = &canon;
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let disc_key = Self::sum_type_discriminant(sum_ty).expect("project_from_boxed: not a sum type");
        let self_name = Self::sum_recursive_self_name(sum_ty);
        let prefix = if copying { "lin_sumfill" } else { "lin_sumproj" };
        let key = format!("{prefix}_{:x}", Self::sum_layout_hash(sum_ty));
        if let Some(f) = self.module.get_function(&key) {
            return f;
        }
        let variants = match sum_ty {
            Type::Union(vs) => vs.clone(),
            _ => unreachable!(),
        };
        let saved_block = self.builder.get_insert_block();
        let saved_dbg = self.enter_helper_fn_dbg();
        let params: &[inkwell::types::BasicMetadataTypeEnum<'ctx>] =
            if copying { &[ptr_ty.into(), ptr_ty.into()] } else { &[ptr_ty.into()] };
        let func = self.module.add_function(&key, ptr_ty.fn_type(params, false), None);
        let entry = self.context.append_basic_block(func, "entry");
        self.builder.position_at_end(entry);
        let container: BasicValueEnum<'ctx> = func.get_nth_param(0).unwrap();
        // Read the discriminant string value (boxed) for the switch.
        let dk = self.compile_string_lit(&disc_key).into_pointer_value();
        // Phase 2: container is now LinMap* (materializer returns LinMap*). Use map_get.
        let disc_box = self.emit_map_get(container, dk, "sumnode_pfb_disc").try_as_basic_value().unwrap_basic();
        let mut variant_info: Vec<(String, indexmap::IndexMap<String, Type>)> = Vec::new();
        let mut variant_full: Vec<indexmap::IndexMap<String, Type>> = Vec::new();
        for v in &variants {
            if let Type::Object { fields, .. } = v {
                if let Some(Type::StrLit(s)) = fields.get(&disc_key) {
                    variant_info.push((s.clone(), Self::sumnode_variant_payload_fields(fields, &disc_key)));
                    variant_full.push(fields.clone().into());
                }
            }
        }
        let merge_bb = self.context.append_basic_block(func, "sumnode_pfb_merge");
        let mut incoming: Vec<(inkwell::values::PointerValue<'ctx>, inkwell::basic_block::BasicBlock<'ctx>)> = Vec::new();
        let n = variant_info.len();
        // No variant matched: the value is not this sum type (an `AnyVal` narrowed to a sum, e.g. a
        // worker's Error reply). Fail with a clear error instead of reading the last variant's fields
        // out of a foreign map (which recursed through the missing recursive children forever).
        let fail_bb = self.context.append_basic_block(func, "sumnode_pfb_nomatch");
        for (idx, (disc_val, payload)) in variant_info.iter().enumerate() {
            let arm_bb = self.context.append_basic_block(func, "sumnode_pfb_arm");
            let next_bb = if idx + 1 < n {
                self.context.append_basic_block(func, "sumnode_pfb_next")
            } else {
                fail_bb
            };
            {
                let lit_raw = self.compile_string_lit(disc_val);
                let lit = self.box_value(lit_raw, &Type::Str);
                let eq_fn = self.get_or_declare_fn("lin_tagged_eq", self.context.i8_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false));
                let eq_i8 = self.builder.call(eq_fn, &[disc_box.into(), lit.into()], "sumnode_pfb_eq").try_as_basic_value().unwrap_basic().into_int_value();
                let eq = self.builder.int_truncate_or_bit_cast(eq_i8, self.context.bool_type(), "sumnode_pfb_eqb");
                if lit.is_pointer_value() {
                    let free_box_shell = self.get_or_declare_fn("lin_tagged_free_box", self.context.void_type().fn_type(&[ptr_ty.into()], false));
                    self.builder.call(free_box_shell, &[lit.into()], "");
                }
                self.builder.conditional_branch(eq, arm_bb, next_bb);
            }
            self.builder.position_at_end(arm_bb);
            // Fresh +1 nullable-record projections (PERFORMANCE.md § Nullable record fields in sums): `sumnode_construct` retains the String/Array/
            // sealed fields it stores, so the projector releases its own reference after the build. A
            // `*SumNode` child (recursive, or a sum-typed field) is adopted: its fresh +1 becomes the
            // node's, and is not released here.
            let mut fresh_records: Vec<BasicValueEnum<'ctx>> = Vec::new();
            let mut fresh_tagged: Vec<BasicValueEnum<'ctx>> = Vec::new();
            let mut fresh_maps: Vec<BasicValueEnum<'ctx>> = Vec::new();
            let mut fresh_arrays: Vec<(BasicValueEnum<'ctx>, Type)> = Vec::new();
            // Fields of a copy that hold sums, filled once the node is in the table.
            let mut deferred: Vec<(String, Type, Type)> = Vec::new();
            let field_vals: Vec<(String, BasicValueEnum<'ctx>, Type, Option<lin_ir::repr::Repr>)> = {
                let mut v = Vec::new();
                v.push((disc_key.clone(), self.compile_string_lit(disc_val), Type::StrLit(disc_val.clone()), None));
                for (k, fty) in payload.iter() {
                    if let Some(child) = self.sum_field_of(fty, sum_ty, self_name.as_deref()).filter(|_| copying) {
                        deferred.push((k.clone(), fty.clone(), child));
                        if !Self::field_slot(fty).is_tagged() {
                            v.push((k.clone(), ptr_ty.const_null().into(), fty.clone(), None));
                            continue;
                        }
                    }
                    // Each field is read into a slot of its own call site.
                    let key_str = self.compile_string_lit(k).into_pointer_value();
                    let tagged = self.emit_map_get(container, key_str, "sumnode_pfb_get").try_as_basic_value().unwrap_basic();
                    let is_recursive = self_name.as_deref().is_some_and(|n| Self::is_sum_recursive_child(fty, n));
                    let is_nullable_child = self_name.as_deref().is_some_and(|n| Self::is_sum_nullable_child(fty, n));
                    if is_recursive {
                        if !is_nullable_child {
                            let mask = (1u64 << lin_common::tags::TAG_MAP)
                                | (1u64 << lin_common::tags::TAG_RECORD)
                                | (1u64 << lin_common::tags::TAG_SUMNODE);
                            let msg = format!(
                                "Type error: narrowing to a sum type: required field \"{k}\" of variant \"{disc_val}\" is missing or is not an object"
                            );
                            self.emit_tag_mask_check(func, tagged.into_pointer_value(), mask, &msg);
                        }
                    } else if let Some((mask, what)) = Self::sumproj_field_tag_mask(fty) {
                        let msg = format!(
                            "Type error: narrowing to a sum type: field \"{k}\" of variant \"{disc_val}\" is missing or is not {what}"
                        );
                        self.emit_tag_mask_check(func, tagged.into_pointer_value(), mask, &msg);
                        // NOTE: only the TOP-LEVEL integer payload of a variant is range-checked; integers nested
                        // inside an object/array payload (`{ "xs": Int32[] }`) are not (#440 item 2). The
                        // descriptor-driven validation in `decode.rs` could be reused for that.
                        if let Some((kind, tname)) = Self::sumproj_int_kind(fty) {
                            let rmsg = format!(
                                "Type error: narrowing to a sum type: field \"{k}\" of variant \"{disc_val}\" is out of range for {tname}"
                            );
                            self.emit_int_range_check(func, tagged.into_pointer_value(), kind, &rmsg);
                        } else if let Type::IntLit(n) = fty {
                            let rmsg = format!(
                                "Type error: narrowing to a sum type: field \"{k}\" of variant \"{disc_val}\" must be the integer {n}"
                            );
                            self.emit_int_lit_check(func, tagged.into_pointer_value(), *n, &rmsg);
                        }
                    }
                    // A RECURSIVE CHILD field (typed `Named(self)`) is projected into a fresh `*SumNode`
                    // of the SAME sum type via a SELF-CALL on the child's boxed object; `sumnode_construct`
                    // stores it as the owned recursive child pointer. A scalar field is unboxed.
                    let is_recursive = self_name
                        .as_deref()
                        .is_some_and(|n| Self::is_sum_recursive_child(fty, n));
                    let val = if is_recursive {
                        // The child slot holds EITHER a nested materialized map (TAG_MAP) or a
                        // still-packed node (TAG_SUMNODE — a SumNode value stored into a boxed
                        // literal, e.g. `{ "k": "two", "l": acc, "r": {..} }` built boxed and then
                        // projected). Unboxing a TAG_SUMNODE payload and projecting it as a map read
                        // the node as a `LinMap` (heap-buffer-overflow). Tag-dispatch: both arms
                        // yield a +1 node, exactly like the former self-call.
                        let llvm_fn = func;
                        if self_name.as_deref().is_some_and(|n| Self::is_sum_nullable_child(fty, n)) {
                            // Nullable child slot (PERFORMANCE.md § Nullable sum children): a missing key / `TAG_NULL` → null.
                            self.project_nullable_sumnode(tagged, &Type::TypeVar(u32::MAX), sum_ty, llvm_fn)
                        } else {
                            self.sumnode_project_from_boxed(tagged, &Type::TypeVar(u32::MAX), sum_ty, llvm_fn)
                        }
                    } else if let Some((rn, rf)) = Self::is_sum_nullable_record_field(fty)
                        .then(|| Self::sum_nullable_record_slot(fty, &variant_full[idx]))
                        .flatten()
                    {
                        // Nullable record slot (PERFORMANCE.md § Nullable record fields in sums): `TAG_NULL` / a missing key → null, else a
                        // fresh +1 sealed projection (released after the construct below).
                        let child = self.project_named_nullable_field(tagged, &rn, &rf);
                        fresh_records.push(child);
                        child
                    } else if Self::field_slot(fty).is_tagged() {
                        // The entry is borrowed: take an owned copy for the construct to copy from.
                        let clone_fn = self.get_or_declare_fn("lin_tagged_clone", ptr_ty.fn_type(&[ptr_ty.into()], false));
                        let owned = self.builder.call(clone_fn, &[tagged.into()], "sumnode_pfb_tclone").try_as_basic_value().unwrap_basic();
                        fresh_tagged.push(owned);
                        owned
                    } else {
                        let sealed_array = Self::sealed_array_elem(fty).is_some();
                        let projected = if sealed_array {
                            let any = Type::TypeVar(u32::MAX);
                            self.sealed_array_project_owned(tagged, &any, fty, false)
                        } else {
                            self.unbox_tagged_val_to_type(tagged, fty)
                        };
                        if sealed_array && projected.is_pointer_value() {
                            fresh_arrays.push((projected, fty.clone()));
                        }
                        // A sealed record is projected out of the box into a fresh +1 struct, but
                        // `sumnode_construct` retains the heap field it stores: drop the projection's own.
                        if matches!(fty, Type::Object { .. }) && projected.is_pointer_value() {
                            if Self::sealed_scalar_fields(fty).is_some() {
                                fresh_records.push(projected);
                            } else {
                                fresh_maps.push(projected);
                            }
                        }
                        projected
                    };
                    // A tagged field's value is the boxed `TaggedVal*` clone, whatever the slot type is.
                    let val_ty = if Self::field_slot(fty).is_tagged() { Type::TypeVar(u32::MAX) } else { fty.clone() };
                    v.push((k.clone(), val, val_ty, None));
                }
                v
            };
            let node = self.sumnode_construct(sum_ty, disc_val, &field_vals);
            if copying {
                let source = func.get_nth_param(1).unwrap();
                self.fill_copied_sum(func, sum_ty, payload, node, source, container, &deferred);
            }
            for (arr, aty) in fresh_arrays {
                self.emit_release(arr, &aty);
            }
            for t in fresh_tagged {
                self.builder.call(self.rt.tagged_release, &[t.into()], "");
            }
            for m in fresh_maps {
                self.builder.call(self.rt.map_release, &[m.into()], "");
            }
            if !fresh_records.is_empty() {
                let rel = self.get_or_declare_fn(
                    "lin_sealed_release_self",
                    self.context.void_type().fn_type(&[ptr_ty.into()], false),
                );
                for r in fresh_records {
                    self.builder.call(rel, &[r.into()], "");
                }
            }
            let pred = self.builder.get_insert_block().unwrap();
            self.builder.unconditional_branch(merge_bb);
            incoming.push((node.into_pointer_value(), pred));
            if idx + 1 < n {
                self.builder.position_at_end(next_bb);
            }
        }
        self.builder.position_at_end(fail_bb);
        let nomatch_msg = self.compile_string_lit(&format!(
            "Type error: value is not of the expected sum type: its \"{}\" field is missing or matches none of the variants (an AnyVal narrowed to the wrong type, or a worker Error reply)",
            disc_key
        ));
        // No source location: the projector is shared by every narrowing site of this sum type, so
        // there is no single span to report (`lin_panic`'s `0:0` was a fake one).
        //
        // LEAK NOTE: this projector is emitted by hand, not lowered from IR, so it has no unwind cleanup
        // (#439): when the fault is caught at an async/worker/server boundary, the fields this and the
        // ancestor projector frames already projected are not released. The lowered frames that called it
        // do release what they own.
        self.builder.call(self.rt.type_fault, &[nomatch_msg.into()], "");
        self.builder.unreachable();
        self.builder.position_at_end(merge_bb);
        let phi = self.builder.phi(ptr_ty, "sumnode_pfb_phi");
        let refs: Vec<(&dyn inkwell::values::BasicValue<'ctx>, inkwell::basic_block::BasicBlock<'ctx>)> =
            incoming.iter().map(|(v, b)| (v as &dyn inkwell::values::BasicValue<'ctx>, *b)).collect();
        phi.add_incoming(&refs);
        // The map may be a view of another sum's node, or of a record read as a union.
        let inherit = self.get_or_declare_fn(
            "lin_sumnode_inherit_mark",
            self.context.void_type().fn_type(&[ptr_ty.into(), ptr_ty.into()], false),
        );
        self.builder.call(inherit, &[container.into(), phi.as_basic_value().into()], "");
        self.builder.r#return(Some(&phi.as_basic_value()));
        if let Some(b) = saved_block {
            self.builder.position_at_end(b);
        }
        self.leave_helper_fn_dbg(saved_dbg);
        func
    }
}
