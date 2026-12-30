//! Reading a narrowed `AnyVal` out as a typed value (issues #1067, #1069).
//!
//! `is` accepts a value whose storage differs from what typed code reads: a parsed object is a
//! record where the type says `{ String: V }`, and a number list another thread can read stays
//! tagged where the type says it is packed. Where such a value leaves the narrowed name as a typed
//! value, `lin_view_as` gives it the type's storage: the value itself if it already has it, else a
//! copy. Such a copy is read-only, so a write to it cannot be lost unnoticed.

use crate::array::{
    lin_array_alloc, lin_array_get_tagged, lin_push_dyn, LinArray, SEALED_ARRAY_TAG, SEALED_PTR_ARRAY_TAG,
};
use crate::decode::{number_tag, unwrap_node, Desc, KIND_ARRAY, KIND_FIXED, KIND_MAP, KIND_OBJECT, KIND_UNION};
use crate::map::LinMap;
use lin_common::tags::{
    NKIND_ARRAY, NKIND_INT16, NKIND_INT32, NKIND_INT64, NKIND_INT8, NKIND_MAP, NKIND_SEALED, NKIND_TAGGED, NKIND_UINT16,
    NKIND_UINT32, NKIND_UINT64, NKIND_UINT8,
};
use lin_common::shape::{self as shape_bits, Shape};
use crate::string::LinString;
use crate::tagged::*;
use std::sync::atomic::{AtomicU32, Ordering};
use crate::typed_decode::{
    key_bytes, layout_children, member_accepts, Child, Layout, LIST, MAP, NUMBER_LIST, OPEN_RECORD, RECORD,
    RECORD_LIST, SUM, TUPLE, UNION,
};

const MAX_DEPTH: u32 = 256;

/// Whether another thread can read `header`'s storage, so it can be neither repacked nor written.
unsafe fn is_shared(refcount: u32) -> bool {
    crate::string::rc_is_frozen(refcount) || crate::frozen::is_shared_rc(refcount)
}

/// Whether some value of the node at `node` can need a different storage: a map anywhere below, or
/// a number list.
unsafe fn may_convert(desc: &Desc, node: usize, depth: u32) -> bool {
    let n = unwrap_node(desc, node);
    if depth > 32 {
        return true;
    }
    match desc.u8_at(n) {
        KIND_MAP => true,
        KIND_ARRAY => {
            let elem = desc.u32_at(n + 1) as usize;
            number_tag(desc, elem).is_some() || may_convert(desc, elem, depth + 1)
        }
        KIND_FIXED => (0..desc.u32_at(n + 1) as usize)
            .any(|i| may_convert(desc, desc.u32_at(n + 5 + i * 4) as usize, depth + 1)),
        KIND_UNION => (0..desc.u32_at(n + 1) as usize)
            .any(|i| may_convert(desc, desc.u32_at(n + 5 + i * 4) as usize, depth + 1)),
        KIND_OBJECT => desc.object_fields(n).any(|(_, val)| may_convert(desc, val, depth + 1)),
        _ => false,
    }
}

/// Convert the sum node `node` to a record type: through a map of its own, so the result is a copy.
unsafe fn of_sumnode(node: u64, convert: impl FnOnce(*const TaggedVal) -> Option<*mut u8>) -> Option<*mut u8> {
    let map = crate::sumnode::lin_sumnode_materialize(node as *mut u8);
    let boxed = crate::tagged::lin_box_map(map);
    match convert(boxed as *const TaggedVal) {
        Some(converted) => {
            crate::tagged::lin_tagged_release(boxed);
            Some(converted)
        }
        None => Some(boxed),
    }
}

/// An owned box holding `value` in the storage of the type at `node`, or `None` when it already has
/// it. `value` is borrowed.
unsafe fn view(value: *const TaggedVal, desc: &Desc, node: usize, depth: u32) -> Option<*mut u8> {
    if value.is_null() || depth > MAX_DEPTH || !may_convert(desc, node, 0) {
        return None;
    }
    let n = unwrap_node(desc, node);
    let (tag, payload) = ((*value).tag, (*value).payload);
    match desc.u8_at(n) {
        KIND_OBJECT if tag == TAG_SUMNODE => of_sumnode(payload, |map| view(map, desc, node, depth)),
        KIND_UNION => {
            let variant = (0..desc.u32_at(n + 1) as usize)
                .map(|i| desc.u32_at(n + 5 + i * 4) as usize)
                .find(|&v| crate::decode::is_test(value as *const u8, desc, v))?;
            view(value, desc, variant, depth + 1)
        }
        KIND_MAP if matches!(tag, TAG_MAP | TAG_RECORD | TAG_SUMNODE) => {
            let val_node = desc.u32_at(n + 1) as usize;
            view_map(value, |_| Some(val_node), tag != TAG_MAP, depth, at(desc))
        }
        KIND_OBJECT if matches!(tag, TAG_MAP | TAG_RECORD) => {
            let fields: Vec<(&str, usize)> = desc.object_fields(n).collect();
            let field = |key: &[u8]| fields.iter().find(|(k, _)| k.as_bytes() == key).map(|&(_, v)| v);
            view_map(value, field, false, depth, at(desc))
        }
        KIND_ARRAY if tag == TAG_ARRAY && payload != 0 => {
            let elem = desc.u32_at(n + 1) as usize;
            let arr = payload as *mut LinArray;
            if let Some(packed) = number_tag(desc, elem) {
                return view_numbers(arr, packed);
            }
            view_list(arr, |_| elem, depth, at(desc))
        }
        KIND_FIXED if tag == TAG_ARRAY && payload != 0 => {
            let count = desc.u32_at(n + 1) as usize;
            let position = |i: usize| desc.u32_at(n + 5 + i.min(count.saturating_sub(1)) * 4) as usize;
            let arr = payload as *mut LinArray;
            let first = (count > 0).then(|| number_tag(desc, position(0))).flatten();
            match first {
                Some(t) if (1..count).all(|i| number_tag(desc, position(i)) == Some(t)) => view_numbers(arr, t),
                _ => view_list(arr, position, depth, at(desc)),
            }
        }
        _ => None,
    }
}

/// [`view`] at a node of `desc`, for the walkers shared with [`view_layout`].
unsafe fn at<'a>(desc: &'a Desc) -> impl Fn(*const TaggedVal, usize, u32) -> Option<*mut u8> + 'a {
    move |value, node, depth| view(value, desc, node, depth)
}

/// A tagged number list that can no longer be repacked in place is copied; a private one was packed
/// by the test that narrowed it.
unsafe fn view_numbers(arr: *mut LinArray, tag: u8) -> Option<*mut u8> {
    let frozen = is_shared(crate::string::rc_peek(&(*arr).refcount)) || (*arr)._pad3[1] != 0;
    if (*arr).elem_tag != 0xFF || (*arr).len == 0 || !frozen {
        return None;
    }
    let packed = crate::array::lin_array_as_flat(arr, tag);
    Some(alloc_tagged(TAG_ARRAY, packed as u64))
}

/// A tagged or record-packed list, its elements viewed at the node `node` gives for their position.
unsafe fn view_list<N: Copy>(
    arr: *mut LinArray,
    node: impl Fn(usize) -> N,
    depth: u32,
    view: impl Fn(*const TaggedVal, N, u32) -> Option<*mut u8>,
) -> Option<*mut u8> {
    if !matches!((*arr).elem_tag, 0xFF | SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG) {
        return None;
    }
    let len = (*arr).len as usize;
    let mut changed: Vec<(usize, *mut u8)> = Vec::new();
    for i in 0..len {
        let elem = lin_array_get_tagged(arr, i as i64);
        if let Some(new) = view(elem, node(i), depth + 1) {
            changed.push((i, new));
        }
        lin_tagged_release(elem as *mut u8);
    }
    if changed.is_empty() {
        return None;
    }
    let out = lin_array_alloc(len as u64);
    let mut next = changed.into_iter().peekable();
    for i in 0..len {
        let elem = match next.next_if(|&(at, _)| at == i) {
            Some((_, new)) => new,
            None => lin_array_get_tagged(arr, i as i64) as *mut u8,
        };
        lin_push_dyn(out, elem as *const TaggedVal);
        lin_tagged_release(elem);
    }
    crate::array::seal_copy(out);
    Some(alloc_tagged(TAG_ARRAY, out as u64))
}

/// The map or record `value`, its entries viewed at the node `node` gives for their key. `copy`
/// says the value is not a map, so the result is one even when no entry changes.
unsafe fn view_map<N>(
    value: *const TaggedVal,
    node: impl Fn(&[u8]) -> Option<N>,
    copy: bool,
    depth: u32,
    view: impl Fn(*const TaggedVal, N, u32) -> Option<*mut u8>,
) -> Option<*mut u8> {
    let map = crate::map::dynamic_to_map(value);
    // Each changed entry, with its name or, without one, its number key.
    let mut changed: Vec<(*mut LinString, i64, *mut u8)> = Vec::new();
    let keys = crate::map::lin_map_keys(map);
    for i in 0..(*keys).len as i64 {
        let key = lin_array_get_tagged(keys, i);
        if (*key).tag == TAG_STR {
            let name = (*key).payload as *mut LinString;
            let text = std::slice::from_raw_parts((*name).data.as_ptr(), (*name).len as usize);
            if let Some(at) = node(text) {
                let entry = crate::map::map_value(map, name);
                if let Some(new) = view(entry.as_ref().map_or(std::ptr::null(), |entry| entry), at, depth + 1) {
                    crate::string::rc_inc!(name as *mut u32);
                    changed.push((name, 0, new));
                }
            }
        } else if let Some(at) = node(b"") {
            let number = (*key).payload as i64;
            let entry = crate::map::map_value_int(map, number);
            if let Some(new) = view(entry.as_ref().map_or(std::ptr::null(), |entry| entry), at, depth + 1) {
                changed.push((std::ptr::null_mut(), number, new));
            }
        }
        lin_tagged_release(key as *mut u8);
    }
    crate::array::lin_array_release(keys);
    if !copy && changed.is_empty() {
        crate::map::lin_map_release(map);
        return None;
    }
    // `dynamic_to_map` hands a map back as itself, which must not be written to.
    let out = if (*value).tag == TAG_MAP { copy_map(map) } else { map };
    for (name, number, new) in changed {
        if name.is_null() {
            crate::map::map_store_int(out, number, new as *const TaggedVal);
        } else {
            crate::map::map_store(out, name, new as *const TaggedVal);
            crate::string::lin_string_release(name);
        }
        lin_tagged_release(new);
    }
    (*out).read_only = 1;
    Some(alloc_tagged(TAG_MAP, out as u64))
}

pub(crate) unsafe fn copy_map(map: *mut LinMap) -> *mut LinMap {
    let key_kind = (*map).key_kind
        | if (*map).key_unsigned() { crate::map::KEY_FLAG_UNSIGNED } else { 0 };
    let out = crate::map::lin_map_alloc((*map).len, key_kind);
    crate::map::lin_map_merge(out, map);
    crate::map::lin_map_release(map);
    out
}

/// [`view`] following a layout tree, which also says where typed code reads a struct or a pointer
/// array of structs.
pub(crate) unsafe fn view_layout<const TESTED: bool>(value: *const TaggedVal, layout: *const Layout, depth: u32) -> Option<*mut u8> {
    if value.is_null() || layout.is_null() || depth > MAX_DEPTH {
        return None;
    }
    // `value` may be a map's scratch slot, which the reads below would overwrite.
    let held = std::ptr::read(value);
    let value = &held as *const TaggedVal;
    let (tag, payload) = (held.tag, held.payload);
    let parts = layout_children(layout);
    let is_object = matches!(tag, TAG_MAP | TAG_RECORD);
    match (*layout).kind {
        RECORD | OPEN_RECORD if tag == TAG_SUMNODE => of_sumnode(payload, |map| view_layout::<TESTED>(map, layout, depth)),
        UNION if is_object && (*layout).extra != 0 => view_union_source(value),
        UNION => {
            let member = parts.iter().find(|c| member_accepts(value, c.desc))?;
            view_layout::<TESTED>(value, member.layout, depth + 1)
        }
        MAP if is_object || tag == TAG_SUMNODE => {
            view_map(value, |_| Some(parts[0].layout), tag != TAG_MAP, depth, if TESTED { view_entry } else { by_layout::<false> })
        }
        OPEN_RECORD if is_object => view_map(value, |key| Some(field_layout(parts, key)), false, depth, by_layout::<TESTED>),
        // A record of another layout is projected from its fields where it is read; only fields
        // typed code cannot read as they are need replacing first.
        RECORD if is_object => {
            let own = tag == TAG_RECORD
                && if TESTED {
                    record_within(*((payload as *const u8).add(16) as *const *const u8), (*layout).a, 0)
                } else {
                    crate::sealed::lin_named_desc_same(*((payload as *const u8).add(16) as *const *const u8), (*layout).a) != 0
                };
            let fields = view_map(value, |key| Some(field_layout(parts, key)), false, depth, by_layout::<TESTED>)?;
            if !own {
                return Some(fields);
            }
            let record = crate::typed_decode::typed_struct_of(fields as *const TaggedVal, layout);
            lin_tagged_release(fields);
            Some(alloc_tagged(TAG_RECORD, record as u64))
        }
        SUM if is_object => view_union_source(value),
        NUMBER_LIST if tag == TAG_ARRAY && payload != 0 => view_numbers(payload as *mut LinArray, (*layout).extra as u8),
        RECORD_LIST if tag == TAG_ARRAY && payload != 0 => view_record_list::<TESTED>(payload as *mut LinArray, layout, depth),
        LIST if tag == TAG_ARRAY && payload != 0 && holds_union_values(parts[0].layout) => {
            view_union_elements::<TESTED>(payload as *mut LinArray, parts[0].layout, depth);
            None
        }
        LIST if tag == TAG_ARRAY && payload != 0 => view_list(payload as *mut LinArray, |_| parts[0].layout, depth, by_layout::<TESTED>),
        // A tuple a test still sees stamped was declared as the very type tested: a wider one has
        // already been replaced by a copy.
        TUPLE if TESTED && tag == TAG_ARRAY && payload != 0 && !crate::shape::list_shape(payload as *const LinArray).is_null() => None,
        TUPLE if tag == TAG_ARRAY && payload != 0 => {
            let part = |i: usize| parts.get(i).map_or(std::ptr::null(), |c| c.layout);
            view_list(payload as *mut LinArray, part, depth, by_layout::<TESTED>)
        }
        _ => None,
    }
}

/// [`view_layout`] for a map's value. As a list's element does, a record there needs the layout's
/// own storage: a parsed object or a record of another layout can change under its owner, so it is
/// copied, and the copy may not be written.
fn view_entry(value: *const TaggedVal, layout: *const Layout, depth: u32) -> Option<*mut u8> {
    unsafe {
        if value.is_null() || layout.is_null() || depth > MAX_DEPTH {
            return None;
        }
        let held = std::ptr::read(value);
        let value = &held as *const TaggedVal;
        let is_object = matches!(held.tag, TAG_MAP | TAG_RECORD);
        match (*layout).kind {
            RECORD if held.tag == TAG_SUMNODE => of_sumnode(held.payload, |map| view_entry(map, layout, depth)),
            UNION if is_object && (*layout).extra == 0 => {
                let member = layout_children(layout).iter().find(|c| member_accepts(value, c.desc))?;
                view_entry(value, member.layout, depth + 1)
            }
            RECORD if is_object => {
                if held.tag == TAG_RECORD {
                    let desc = *((held.payload as *const u8).add(16) as *const *const u8);
                    if record_within(desc, (*layout).a, 0) {
                        return None;
                    }
                    // A parsed record states no shapes, so declares nothing wider: it stays itself,
                    // with what typed code cannot read as it is replaced.
                    if crate::sealed::lin_named_desc_same(desc, (*layout).a) != 0 && !declared_wider(desc, (*layout).a, 0) {
                        return view_layout::<false>(value, layout, depth);
                    }
                }
                let fields = view_layout::<true>(value, layout, depth);
                let _fields = fields.map(crate::deep::Boxed);
                let source = fields.map_or(value, |f| f as *const TaggedVal);
                let record = crate::typed_decode::typed_struct_of(source, layout);
                make_read_only(record);
                Some(alloc_tagged(TAG_RECORD, record as u64))
            }
            _ => view_layout::<true>(value, layout, depth),
        }
    }
}

/// Whether two shapes are of one type.
pub(crate) unsafe fn shapes_of_one_type(of: *const Shape, target: *const Shape) -> bool {
    !of.is_null() && !target.is_null() && (std::ptr::eq(of, target) || (*of).id != 0 && (*of).id == (*target).id)
}

/// Whether every value a container of shape `of` can be given fits `target`. A null target takes
/// anything; an unknown or undescribed shape proves nothing.
unsafe fn within(of: *const Shape, target: *const Shape, depth: u32) -> bool {
    if target.is_null() || shapes_of_one_type(of, target) {
        return true;
    }
    if of.is_null() || (*target).accepts & (shape_bits::UNDESCRIBED | shape_bits::LITERAL) != 0 || depth > 32 {
        return false;
    }
    let (of, target) = (&*of, &*target);
    of.accepts & !(target.accepts | shape_bits::LITERAL) == 0
        && (of.accepts & shape_bits::NUMBER == 0 || target.number == 0 || of.number == target.number)
        && (of.accepts & shape_bits::LIST == 0 || within(of.list, target.list, depth + 1))
        && (of.accepts & shape_bits::OBJECT == 0
            || within(of.map, target.map, depth + 1)
                && (target.record.is_null() || !of.record.is_null() && record_within(of.record, target.record, depth + 1)))
}

/// The kind and nested slot of each field of a named descriptor, by name.
unsafe fn rows(desc: *const u8) -> impl Iterator<Item = (&'static str, u32, *const u8)> {
    let mut at = 8usize;
    (0..(desc as *const u32).read_unaligned()).map(move |_| {
        let (_, kind, nested, name, next) = crate::sealed::read_named_field(desc, at);
        at = next;
        (name, kind, nested)
    })
}

/// Whether a record described by `of` is a value of the record `target` describes and every list or
/// map in it can only be given what `target`'s field takes. The layout comparison alone does not look
/// at the element types of list and map fields.
pub(crate) unsafe fn record_within(of: *const u8, target: *const u8, depth: u32) -> bool {
    if of == target {
        return !of.is_null();
    }
    if of.is_null() || target.is_null() || depth > 32 || crate::sealed::lin_named_desc_same(of, target) == 0 {
        return false;
    }
    rows(target).all(|(name, kind, want)| {
        let Some((_, _, have)) = rows(of).find(|row| row.0 == name) else { return false };
        match kind {
            NKIND_ARRAY | NKIND_MAP | NKIND_TAGGED => within(have as *const Shape, want as *const Shape, depth + 1),
            // A pair already being compared is taken to hold.
            NKIND_SEALED => (have == of && want == target) || record_within(have, want, depth + 1),
            _ => true,
        }
    })
}

/// Whether a record described by `desc` has a list or map somewhere in it.
unsafe fn record_holds_containers(desc: *const u8, depth: u32) -> bool {
    depth > 8
        || rows(desc).any(|(_, kind, nested)| match kind {
            NKIND_ARRAY | NKIND_MAP => true,
            NKIND_TAGGED => holds_containers(nested as *const Shape, depth + 1),
            NKIND_SEALED => !nested.is_null() && record_holds_containers(nested, depth + 1),
            _ => false,
        })
}

/// Whether a container of shape `shape` can hold containers that need looking at.
unsafe fn holds_containers(shape: *const Shape, depth: u32) -> bool {
    if shape.is_null() {
        return false;
    }
    let shape = &*shape;
    depth > 8
        || shape.accepts & shape_bits::UNDESCRIBED != 0
        || !shape.list.is_null()
        || !shape.map.is_null()
        || !shape.record.is_null() && record_holds_containers(shape.record, depth + 1)
}

unsafe fn is_walked_list(arr: *const LinArray) -> bool {
    matches!((*arr).elem_tag, 0xFF | SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG)
}

/// A read-only copy of `arr`, its elements as `element` gives them.
unsafe fn copy_list(arr: *mut LinArray, element: impl Fn(*const TaggedVal) -> Option<*mut u8>) -> *mut u8 {
    let out = lin_array_alloc((*arr).len);
    for i in 0..(*arr).len as i64 {
        let elem = lin_array_get_tagged(arr, i);
        let changed = element(elem);
        lin_push_dyn(out, changed.map_or(elem as *const TaggedVal, |c| c as *const TaggedVal));
        if let Some(changed) = changed {
            lin_tagged_release(changed);
        }
        lin_tagged_release(elem as *mut u8);
    }
    crate::array::seal_copy(out);
    alloc_tagged(TAG_ARRAY, out as u64)
}

/// An owned box holding the tuple `value` itself where it was declared as the very type of `target`,
/// and otherwise a read-only copy of it that the declared owner's later writes do not reach. A
/// tuple of numbers stored as a buffer is rebuilt instead, and stays writable. `value` is borrowed.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_tuple_convert(value: *const u8, target: *const Shape) -> *mut u8 {
    let held = value as *const TaggedVal;
    if held.is_null() || target.is_null() || (*held).tag != TAG_ARRAY || (*held).payload == 0 {
        return lin_tagged_clone(value);
    }
    if shapes_of_one_type(crate::shape::list_shape((*held).payload as *const LinArray), (*target).list) {
        return lin_tagged_clone(value);
    }
    copy_containers(held, 0).unwrap_or_else(|| {
        let copy = crate::transfer::transfer_clone_value::<false>(&*held);
        crate::shape::clear_shapes(&copy, 0);
        alloc_tagged(copy.tag, copy.payload)
    })
}

/// An owned box holding the list `value` itself where the element shape it was stamped with fits
/// `target`, or it has none, and otherwise a read-only copy. A list of records fits only the layout
/// it is stored in. Only a copy walks the list. `value` is borrowed.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_list_convert(value: *const u8, target: *const Shape) -> *mut u8 {
    let held = value as *const TaggedVal;
    if held.is_null() || target.is_null() || (*held).tag != TAG_ARRAY || (*held).payload == 0 || (*target).list.is_null() {
        return lin_tagged_clone(value);
    }
    if crate::decode::take_whole_float() {
        if let Some(converted) = integral(&*held, target, 0) {
            let converted = converted.take();
            let boxed = alloc_tagged(converted.tag, converted.payload);
            let out = lin_list_convert(boxed, target);
            lin_tagged_release(boxed as *mut u8);
            return out;
        }
    }
    let arr = (*held).payload as *mut LinArray;
    let element = (*target).list;
    let fits = match (*arr).elem_tag {
        0xFF => {
            let of = crate::shape::list_shape(arr);
            of.is_null() || within(of, element, 0)
        }
        // A list of records states what they were declared in its descriptor.
        SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG => {
            let of = (*arr).elem_named_desc;
            let target = (*element).record;
            of.is_null()
                || target.is_null()
                || crate::sealed::lin_named_desc_same(of, target) != 0 && !declared_wider(of, target, 0)
        }
        _ => true,
    };
    if fits {
        return lin_tagged_clone(value);
    }
    if matches!((*arr).elem_tag, SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG) {
        let record = (*element).record;
        return copy_list(arr, |v| unsafe {
            let copy = copy_containers(v, 1);
            if let Some(copy) = copy {
                whole_floats(&*(copy as *const TaggedVal), record, 0);
            }
            copy
        });
    }
    copy_list(arr, |v| unsafe { narrow_containers(v, element, 1) })
}

/// How a record held as a map is copied: the fields the copy does not share (codegen's constants).
#[repr(C)]
pub struct CopyNode {
    count: usize,
    fields: *const CopyField,
}

#[repr(C)]
struct CopyField {
    key: *mut LinString,
    /// The node a record under the field is copied by, or null to share nothing of its value.
    child: *const CopyNode,
    /// Rebuilds a packed record under the field in the layout the copy's type gives it.
    convert: Option<unsafe extern "C-unwind" fn(*mut u8) -> *mut u8>,
}

/// The record `value` holds, as a map of the copy's own, which takes writes of any field type.
unsafe fn map_of_record(value: &TaggedVal) -> *mut LinMap {
    let map = crate::map::dynamic_to_map(value);
    (*map).read_only = 0;
    map
}

/// A copy still to be filled: it holds the source's own values until then.
enum Unfilled {
    Record(*mut LinMap, *const CopyNode),
    Map(*mut LinMap),
    List(*mut LinArray),
}

/// Copies a graph of containers as a graph: what the source reaches twice, or through itself, the copy
/// reaches twice or through itself. It works off a list, not the stack, and allocates none of its
/// tables for a record that holds no container.
struct RecordCopier {
    root: (u64, *const CopyNode, u64),
    unfilled: Vec<Unfilled>,
}

/// The copy being built, released if a conversion faults part way.
struct Unfinished(*mut LinMap);

impl Drop for Unfinished {
    fn drop(&mut self) {
        unsafe { crate::map::lin_map_release(self.0) }
    }
}

unsafe fn shallow_map(map: *mut LinMap) -> *mut LinMap {
    let copy = crate::map::lin_map_alloc_like(map);
    crate::map::lin_map_merge(copy, map);
    copy
}

/// The descriptor of the record `shape` takes. A self-referencing type's shape holds it apart.
fn record_of(shape: &Shape) -> *const u8 {
    if shape.accepts & shape_bits::RECURSIVE != 0 {
        shape.own
    } else {
        shape.record
    }
}

/// `value`, checked to be of `shape`, with every whole float that stands where an integer is wanted
/// made one: a copy of each list and map on the way to such a float, or `None` when there is none.
unsafe fn integral(value: &TaggedVal, shape: *const Shape, depth: u32) -> Option<crate::shape::Owned> {
    if shape.is_null() || depth > MAX_DEPTH {
        return None;
    }
    let shape = &*shape;
    match value.tag {
        TAG_FLOAT32 | TAG_FLOAT64 if shape.number != 0 => crate::shape::one_store(|| crate::shape::conform(shape, value)).ok().flatten(),
        TAG_ARRAY if !shape.list.is_null() && (*(value.payload as *const LinArray)).elem_tag == 0xFF => {
            let arr = value.payload as *const LinArray;
            let slot = |i: usize| &*((*arr).data.add(i) as *const TaggedVal);
            let changes: Vec<_> = (0..(*arr).len as usize)
                .filter_map(|i| integral(slot(i), shape.list, depth + 1).map(|new| (i, new)))
                .collect();
            if changes.is_empty() {
                return None;
            }
            let out = lin_array_alloc((*arr).len.max(4));
            let mut changes = changes.into_iter().peekable();
            for i in 0..(*arr).len as usize {
                let new = changes.next_if(|(at, _)| *at == i);
                let element = new.as_ref().map_or(slot(i), |(_, new)| &new.0);
                lin_push_dyn(out, element);
            }
            Some(crate::shape::Owned::new(TAG_ARRAY, out as u64))
        }
        TAG_MAP if !record_of(shape).is_null() => {
            let map = value.payload as *mut LinMap;
            let mut changes = Vec::new();
            crate::sealed::record_walk_fields(record_of(shape), |name, _, nkind, nested| {
                let key = crate::sealed::field_name_key(name);
                let Some(field) = crate::map::map_value(map, key) else {
                    return;
                };
                let new = match nkind {
                    NKIND_INT8 | NKIND_INT16 | NKIND_INT32 | NKIND_INT64 | NKIND_UINT8 | NKIND_UINT16 | NKIND_UINT32 | NKIND_UINT64
                        if matches!(field.tag, TAG_FLOAT32 | TAG_FLOAT64) =>
                    {
                        crate::shape::one_store(|| crate::shape::conform_field(nkind, nested, &field)).ok().flatten()
                    }
                    NKIND_SEALED => {
                        let mut inner = *shape;
                        inner.record = nested;
                        inner.accepts &= !shape_bits::RECURSIVE;
                        integral(&field, &inner, depth + 1)
                    }
                    NKIND_ARRAY | NKIND_TAGGED => integral(&field, nested as *const Shape, depth + 1),
                    _ => None,
                };
                if let Some(new) = new {
                    changes.push((key, new));
                }
            });
            if changes.is_empty() {
                return None;
            }
            let out = shallow_map(map);
            for (key, new) in &changes {
                crate::map::map_store(out, *key, &new.0);
            }
            Some(crate::shape::Owned::new(TAG_MAP, out as u64))
        }
        _ => None,
    }
}

unsafe fn shallow_list(arr: *mut LinArray) -> *mut LinArray {
    let copy = lin_array_alloc((*arr).len);
    for i in 0..(*arr).len as i64 {
        let element = lin_array_get_tagged(arr, i);
        lin_push_dyn(copy, element as *const TaggedVal);
        lin_tagged_release(element as *mut u8);
    }
    copy
}

impl RecordCopier {
    /// The value to hold in a copy in place of `value`, as an owned reference, or `None` to leave it.
    /// `node` copies a record held as a map; without one nothing of the value is shared.
    unsafe fn replacement(&mut self, value: TaggedVal, node: *const CopyNode) -> Option<TaggedVal> {
        let graph = match value.tag {
            TAG_SUMNODE => true,
            TAG_RECORD => !node.is_null(),
            TAG_MAP => !crate::string::rc_is_frozen(crate::string::rc_peek(&(*(value.payload as *const LinMap)).refcount)),
            TAG_ARRAY => {
                let arr = value.payload as *const LinArray;
                (*arr).elem_tag == 0xFF && !crate::string::rc_is_frozen(crate::string::rc_peek(&(*arr).refcount))
            }
            _ => false,
        };
        if !graph {
            if !matches!(value.tag, TAG_MAP | TAG_ARRAY | TAG_RECORD) {
                return None;
            }
            let deep = crate::transfer::transfer_clone_value::<false>(&value);
            crate::shape::clear_shapes(&deep, 0);
            return Some(deep);
        }
        let node = if matches!(value.tag, TAG_MAP | TAG_RECORD) { node } else { std::ptr::null() };
        let (root, root_node, root_copy) = self.root;
        // The root stands for itself wherever it is reached again, also where its type is not stated.
        let found = if value.payload == root && (node == root_node || node.is_null()) {
            Some(root_copy)
        } else {
            let copy = crate::copy_memo::lin_copy_memo_find(value.payload as *const u8, node.cast());
            (!copy.is_null()).then_some(copy as u64)
        };
        if let Some(payload) = found {
            let tag = if value.tag == TAG_ARRAY { TAG_ARRAY } else { TAG_MAP };
            let copy = TaggedVal { tag, _pad: [0; 7], payload };
            retain_tagged_payload(&copy);
            return Some(copy);
        }
        // A sum node is copied as the record it holds, as it crosses a thread: its children are nodes
        // still, which may lead back to it.
        let tag = if value.tag == TAG_ARRAY { TAG_ARRAY } else { TAG_MAP };
        let payload = if value.tag == TAG_SUMNODE {
            let copy = crate::sumnode::lin_sumnode_materialize(value.payload as *mut u8) as *mut LinMap;
            self.unfilled.push(Unfilled::Map(copy));
            copy as u64
        } else if value.tag == TAG_ARRAY {
            let copy = shallow_list(value.payload as *mut LinArray);
            self.unfilled.push(Unfilled::List(copy));
            copy as u64
        } else {
            let copy = if value.tag == TAG_RECORD { map_of_record(&value) } else { shallow_map(value.payload as *mut LinMap) };
            self.unfilled.push(if node.is_null() { Unfilled::Map(copy) } else { Unfilled::Record(copy, node) });
            copy as u64
        };
        crate::copy_memo::lin_copy_memo_put(value.payload as *const u8, node.cast(), payload as *mut u8);
        Some(TaggedVal { tag, _pad: [0; 7], payload })
    }

    unsafe fn fill_record(&mut self, copy: *mut LinMap, node: *const CopyNode) {
        for i in 0..(*node).count {
            let field = &*(*node).fields.add(i);
            let Some(value) = crate::map::map_value(copy, field.key) else {
                continue;
            };
            let new = match field.convert {
                Some(convert) if value.tag == TAG_RECORD => {
                    Some(TaggedVal { tag: TAG_RECORD, _pad: [0; 7], payload: convert(value.payload as *mut u8) as u64 })
                }
                Some(convert) if value.tag == TAG_SUMNODE => {
                    Some(TaggedVal { tag: TAG_SUMNODE, _pad: [0; 7], payload: convert(value.payload as *mut u8) as u64 })
                }
                _ => self.replacement(value, field.child),
            };
            if let Some(new) = new {
                crate::map::map_store(copy, field.key, &new);
                release_tagged_payload_pub(&new);
            }
        }
    }

    unsafe fn fill_copies(&mut self) {
        while let Some(next) = self.unfilled.pop() {
            match next {
                Unfilled::Record(copy, node) => self.fill_record(copy, node),
                Unfilled::Map(copy) => {
                    let mut held = Vec::new();
                    crate::map::map_for_each_slot(copy, |key, value| {
                        if matches!(value.tag, TAG_MAP | TAG_ARRAY | TAG_RECORD | TAG_SUMNODE) {
                            held.push((key, value));
                        }
                    });
                    for (key, value) in held {
                        if let Some(new) = self.replacement(value, std::ptr::null()) {
                            crate::map::lin_map_set_raw_key(copy, key, &new);
                            release_tagged_payload_pub(&new);
                        }
                    }
                }
                Unfilled::List(copy) => {
                    for i in 0..(*copy).len as usize {
                        let slot = (*copy).data.add(i) as *mut TaggedVal;
                        let value = std::ptr::read(slot);
                        if let Some(new) = self.replacement(value, std::ptr::null()) {
                            std::ptr::write(slot, new);
                            release_tagged_payload_pub(&value);
                        }
                    }
                }
            }
        }
    }
}

/// Fill `copy`, a map of its own of the fields of the record at `source`, by `node`.
unsafe fn record_copy(source: u64, copy: *mut LinMap, node: *const CopyNode) -> *mut LinMap {
    let copy = Unfinished(copy);
    let mut copier = RecordCopier {
        root: (source, node, copy.0 as u64),
        unfilled: Vec::new(),
    };
    crate::copy_memo::lin_copy_begin();
    copier.fill_record(copy.0, node);
    copier.fill_copies();
    crate::copy_memo::lin_copy_end();
    let built = copy.0;
    std::mem::forget(copy);
    built
}

/// An owned copy of the record `map` by `node`, or null for no record. `map` is borrowed.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_record_copy_map(map: *mut LinMap, node: *const CopyNode) -> *mut LinMap {
    if map.is_null() {
        return map;
    }
    record_copy(map as u64, shallow_map(map), node)
}

/// A new list of the records of `arr`, each held as a map copied by `node`. `arr` is borrowed.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_record_copy_list(arr: *mut LinArray, node: *const CopyNode) -> *mut LinArray {
    if arr.is_null() {
        return arr;
    }
    let copy = shallow_list(arr);
    let mut copier = RecordCopier { root: (0, std::ptr::null(), 0), unfilled: Vec::new() };
    crate::copy_memo::lin_copy_begin();
    for i in 0..(*copy).len as usize {
        let slot = (*copy).data.add(i) as *mut TaggedVal;
        let value = std::ptr::read(slot);
        if matches!(value.tag, TAG_MAP | TAG_RECORD) {
            if let Some(new) = copier.replacement(value, node) {
                std::ptr::write(slot, new);
                release_tagged_payload_pub(&value);
            }
        }
    }
    copier.fill_copies();
    crate::copy_memo::lin_copy_end();
    copy
}

/// A new list of the sum nodes of `arr`, each made again by `copy`, which takes a boxed node and
/// returns a box of the new one. `arr` is borrowed.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sum_copy_list(
    arr: *mut LinArray,
    copy: unsafe extern "C-unwind" fn(*const u8) -> *mut u8,
) -> *mut LinArray {
    if arr.is_null() {
        return arr;
    }
    let list = shallow_list(arr);
    crate::copy_memo::lin_copy_begin();
    for i in 0..(*list).len as usize {
        let slot = (*list).data.add(i) as *mut TaggedVal;
        let value = std::ptr::read(slot);
        if matches!(value.tag, TAG_SUMNODE | TAG_MAP | TAG_RECORD) {
            let new = copy(&value as *const TaggedVal as *const u8);
            std::ptr::write(slot, std::ptr::read(new as *const TaggedVal));
            lin_tagged_free_box(new);
            release_tagged_payload_pub(&value);
        }
    }
    crate::copy_memo::lin_copy_end();
    list
}

/// [`lin_record_copy_map`] for a boxed value: any other value than a record held as a map is itself.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_record_copy_boxed(value: *const u8, node: *const CopyNode) -> *mut u8 {
    let held = value as *const TaggedVal;
    if held.is_null() || !matches!((*held).tag, TAG_MAP | TAG_RECORD) || (*held).payload == 0 {
        return lin_tagged_clone(value);
    }
    let source = (*held).payload;
    let map = if (*held).tag == TAG_RECORD { map_of_record(&*held) } else { shallow_map(source as *mut LinMap) };
    let copy = record_copy(source, map, node);
    alloc_tagged(TAG_MAP, copy as u64)
}

/// Make every whole float of `value`, a copy of a record held as a map, an integer where the record
/// `desc` has an integer field, as a conversion to it does.
unsafe fn whole_floats(value: &TaggedVal, desc: *const u8, depth: u32) {
    if value.tag != TAG_MAP || desc.is_null() || depth > MAX_DEPTH {
        return;
    }
    let map = value.payload as *mut LinMap;
    crate::sealed::record_walk_fields(desc, |name, _, nkind, nested| {
        let key = crate::sealed::field_name_key(name);
        let Some(field) = crate::map::map_value(map, key) else {
            return;
        };
        if nkind == NKIND_SEALED {
            whole_floats(&field, nested, depth + 1);
        } else if matches!(field.tag, TAG_FLOAT32 | TAG_FLOAT64)
            && matches!(nkind, NKIND_INT8 | NKIND_INT16 | NKIND_INT32 | NKIND_INT64 | NKIND_UINT8 | NKIND_UINT16 | NKIND_UINT32 | NKIND_UINT64)
        {
            if let Ok(Some(number)) = crate::shape::one_store(|| crate::shape::conform_field(nkind, nested, &field)) {
                crate::map::map_store(map, key, &number.0);
            }
        }
    });
}

/// A read-only copy of every list, map and record in `value`, for where no shape can prove they may be
/// shared, or `None` when there is none.
unsafe fn copy_containers(value: *const TaggedVal, depth: u32) -> Option<*mut u8> {
    if value.is_null() || depth > MAX_DEPTH {
        return None;
    }
    let held = std::ptr::read(value);
    let value = &held as *const TaggedVal;
    let each = |v: *const TaggedVal, _: (), d: u32| unsafe { copy_containers(v, d) };
    match held.tag {
        TAG_MAP => view_map(value, |_| Some(()), true, depth, each),
        TAG_RECORD => view_map(value, |_| Some(()), true, depth, each),
        TAG_ARRAY if held.payload != 0 && is_walked_list(held.payload as *const LinArray) => {
            Some(copy_list(held.payload as *mut LinArray, |v| unsafe { copy_containers(v, depth + 1) }))
        }
        _ => None,
    }
}

/// An owned box holding `value` with every list and map in it that its owner may still give what
/// `target` does not allow replaced by a read-only copy, or `None` when there is none. `value` is
/// borrowed. A container that states no shape is parsed data or an `AnyVal` literal, which has no
/// typed owner: `is` gives it the target's shape, which its later stores are checked against.
unsafe fn narrow_containers(value: *const TaggedVal, target: *const Shape, depth: u32) -> Option<*mut u8> {
    if value.is_null() || target.is_null() || depth > MAX_DEPTH {
        return None;
    }
    let held = std::ptr::read(value);
    let value = &held as *const TaggedVal;
    let target_shape = &*target;
    if target_shape.accepts & shape_bits::UNDESCRIBED != 0 {
        if target_shape.accepts & shape_bits::OPAQUE != 0 {
            // A tuple declared as this very type holds nothing wider.
            if held.tag == TAG_ARRAY && shapes_of_one_type(crate::shape::list_shape(held.payload as *const LinArray), target_shape.list) {
                return None;
            }
            // A record held as a map stays shared when it was declared as this very type.
            if held.tag == TAG_MAP
                && (*target_shape).id != 0
                && crate::shape::declared_record(held.payload as *const LinMap) == (*target_shape).id
            {
                return None;
            }
            return copy_containers(value, depth);
        }
        return narrow_choice(value, target, depth);
    }
    let narrow = |v: *const TaggedVal, s: *const Shape, d: u32| unsafe { narrow_containers(v, s, d) };
    let opaque = |element: *const Shape| unsafe { (*element).accepts & shape_bits::OPAQUE != 0 };
    let wider = |of: *const Shape, element: *const Shape| unsafe {
        opaque(element) || !of.is_null() && !within(of, element, 0)
    };
    match held.tag {
        TAG_MAP if !target_shape.map.is_null() => {
            let element = target_shape.map;
            let of = crate::shape::map_shape(held.payload as *const LinMap);
            if shapes_of_one_type(of, element) {
                return None;
            }
            let copy = wider(of, element);
            if !copy && !holds_containers(element, 0) {
                return None;
            }
            let out = view_map(value, |_| Some(element), copy, depth, narrow)?;
            let map = (*(out as *const TaggedVal)).payload as *mut LinMap;
            (*map).shape.store(element as *mut Shape, Ordering::Relaxed);
            Some(out)
        }
        // A typed record's lists and maps state no shape; its descriptor says what they were declared.
        TAG_RECORD if !target_shape.map.is_null() => {
            let element = target_shape.map;
            let desc = *((held.payload as *const u8).add(16) as *const *const u8);
            let containers = (*element).accepts & (shape_bits::LIST | shape_bits::OBJECT) != 0;
            if !containers || desc.is_null() || !record_holds_containers(desc, 0) {
                return None;
            }
            let declared = |name: &[u8]| rows(desc).find(|row| row.0.as_bytes() == name).map(|row| (row.1, row.2));
            view_map(value, |name| Some(declared(name)), false, depth, |v, row, d| match row {
                Some((NKIND_ARRAY | NKIND_MAP | NKIND_TAGGED, of)) if within(of as *const Shape, element, 0) => None,
                _ => unsafe { copy_containers(v, d) },
            })
        }
        TAG_SUMNODE if target_shape.map.is_null() && !target_shape.record.is_null() => {
            of_sumnode(held.payload, |map| unsafe { narrow_containers(map, target, depth) })
        }
        TAG_MAP | TAG_RECORD if target_shape.map.is_null() && !target_shape.record.is_null() => {
            let record = target_shape.record;
            if held.tag == TAG_RECORD {
                let desc = *((held.payload as *const u8).add(16) as *const *const u8);
                if record_within(desc, record, 0) {
                    return None;
                }
                if !desc.is_null() && declared_wider(desc, record, 0) {
                    return view_map(value, |_| Some(()), true, depth, |v, _, d| unsafe { copy_containers(v, d) });
                }
            }
            view_map(value, |name| Some(field_narrowing(record, name)), false, depth, narrow_field)
        }
        TAG_ARRAY if !target_shape.list.is_null() && held.payload != 0 => {
            let element = target_shape.list;
            let arr = held.payload as *mut LinArray;
            if !is_walked_list(arr) {
                return None;
            }
            if shapes_of_one_type(crate::shape::list_shape(arr), element) {
                return None;
            }
            if (*arr).elem_tag == 0xFF && wider(crate::shape::list_shape(arr), element) {
                return Some(copy_list(arr, |v| unsafe { narrow_containers(v, element, depth + 1) }));
            }
            if !holds_containers(element, 0) {
                return None;
            }
            view_list(arr, |_| element, depth, narrow)
        }
        _ => None,
    }
}

/// Whether the record described by `of` declares a field to hold more than `target` allows. A
/// parsed record declares nothing.
unsafe fn declared_wider(of: *const u8, target: *const u8, depth: u32) -> bool {
    if of == target {
        return false;
    }
    depth > 32
        || rows(target).any(|(name, kind, want)| {
            let Some((_, held, have)) = rows(of).find(|row| row.0 == name) else { return false };
            match held {
                NKIND_ARRAY | NKIND_MAP | NKIND_TAGGED if !have.is_null() => match kind {
                    NKIND_ARRAY | NKIND_MAP | NKIND_TAGGED => !within(have as *const Shape, want as *const Shape, depth + 1),
                    _ => true,
                },
                NKIND_SEALED if kind == NKIND_SEALED && !have.is_null() && !want.is_null() => {
                    (have != of || want != target) && declared_wider(have, want, depth + 1)
                }
                _ => false,
            }
        })
}

/// What a field of a record read from parsed data is narrowed to: the shape of a list, map or union
/// field, or the descriptor of a record field.
#[derive(Clone, Copy)]
enum FieldNarrowing {
    Keep,
    Shape(*const Shape),
    Record(*const u8),
}

unsafe fn field_narrowing(record: *const u8, name: &[u8]) -> FieldNarrowing {
    match rows(record).find(|row| row.0.as_bytes() == name) {
        Some((_, NKIND_ARRAY | NKIND_MAP | NKIND_TAGGED, nested)) => FieldNarrowing::Shape(nested as *const Shape),
        Some((_, NKIND_SEALED, nested)) => FieldNarrowing::Record(nested),
        _ => FieldNarrowing::Keep,
    }
}

fn narrow_field(value: *const TaggedVal, to: FieldNarrowing, depth: u32) -> Option<*mut u8> {
    unsafe {
        match to {
            FieldNarrowing::Keep => None,
            FieldNarrowing::Shape(shape) => narrow_containers(value, shape, depth),
            FieldNarrowing::Record(record) => {
                if record.is_null() {
                    return None;
                }
                let shape = Shape {
                    accepts: shape_bits::OBJECT,
                    number: 0,
                    list: std::ptr::null(),
                    map: std::ptr::null(),
                    record,
                    id: 0,
                    slots: std::ptr::null(),
                    schema: std::ptr::null(),
                    own: std::ptr::null(),
                    members: std::ptr::null(),
                };
                narrow_containers(value, &shape, depth)
            }
        }
    }
}

/// [`narrow_containers`] where the target is one of several records, lists or maps: a shape cannot
/// say which a container with a shape of its own was declared to hold.
unsafe fn narrow_choice(value: *const TaggedVal, target: *const Shape, depth: u32) -> Option<*mut u8> {
    let held = std::ptr::read(value);
    let value = &held as *const TaggedVal;
    let narrow = |v: *const TaggedVal, _: (), d: u32| unsafe { narrow_containers(v, target, d) };
    match held.tag {
        TAG_MAP => {
            let of = crate::shape::map_shape(held.payload as *const LinMap);
            if !of.is_null() {
                return if shapes_of_one_type(of, (*target).map) { None } else { copy_containers(value, depth) };
            }
            view_map(value, |_| Some(()), false, depth, narrow)
        }
        TAG_RECORD => {
            let desc = *((held.payload as *const u8).add(16) as *const *const u8);
            if desc.is_null() || !record_holds_containers(desc, 0) {
                return None;
            }
            copy_containers(value, depth)
        }
        TAG_ARRAY if held.payload != 0 => {
            let arr = held.payload as *mut LinArray;
            if !is_walked_list(arr) {
                return None;
            }
            let of = crate::shape::list_shape(arr);
            if !of.is_null() {
                return if shapes_of_one_type(of, (*target).list) { None } else { copy_containers(value, depth) };
            }
            view_list(arr, |_| (), depth, narrow)
        }
        _ => None,
    }
}

/// [`narrow_containers`] for a value an `is` test has proven: an owned box, or null when `value`
/// is to be used as it is.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_view_narrow(value: *const u8, target: *const Shape) -> *mut u8 {
    narrow_containers(value as *const TaggedVal, target, 0).unwrap_or(std::ptr::null_mut())
}

/// [`lin_view_narrow`] returning an owned box either way.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_view_narrow_boxed(value: *const TaggedVal, target: *const Shape) -> *mut u8 {
    narrow_containers(value, target, 0).unwrap_or_else(|| crate::tagged::lin_tagged_clone(value as *const u8))
}

/// [`lin_view_narrow`] for a list held as itself. Returns an owned reference.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_view_narrow_list(list: *mut LinArray, target: *const Shape) -> *mut LinArray {
    let held = TaggedVal { tag: TAG_ARRAY, _pad: [0; 7], payload: list as u64 };
    match narrow_containers(&held, target, 0) {
        Some(boxed) => {
            let out = (*(boxed as *const TaggedVal)).payload as *mut LinArray;
            crate::tagged::lin_tagged_free_box(boxed);
            out
        }
        None => {
            crate::string::rc_inc!(list as *mut u32);
            list
        }
    }
}

/// [`view_layout`] as the walkers' callback.
fn by_layout<const TESTED: bool>(value: *const TaggedVal, layout: *const Layout, depth: u32) -> Option<*mut u8> {
    unsafe { view_layout::<TESTED>(value, layout, depth) }
}

unsafe fn field_layout(parts: &[Child], key: &[u8]) -> *const Layout {
    parts.iter().find(|c| key_bytes(c.key) == key).map_or(std::ptr::null(), |c| c.layout)
}

/// `arr` itself if it is a pointer array of the layout, else a read-only one over the same records
/// where they can be shared.
unsafe fn view_record_list<const TESTED: bool>(arr: *mut LinArray, layout: *const Layout, depth: u32) -> Option<*mut u8> {
    if (*arr).elem_tag == SEALED_PTR_ARRAY_TAG
        && record_within((*arr).elem_named_desc, (*layout).a, 0)
    {
        return None;
    }
    let row = layout_children(layout)[0].layout;
    let len = (*arr).len;
    let out = crate::array::lin_sealed_ptr_array_alloc_d(len.max(1), (*layout).a, (*layout).b, (*layout).c);
    for i in 0..len as i64 {
        let elem = lin_array_get_tagged(arr, i);
        let viewed = view_layout::<TESTED>(elem, row, depth + 1);
        let value = viewed.unwrap_or(elem as *mut u8) as *const TaggedVal;
        let own = (*value).tag == TAG_RECORD
            && record_within(*(((*value).payload as *const u8).add(16) as *const *const u8), (*row).a, 0);
        if own {
            crate::array::lin_sealed_ptr_array_push(out, (*value).payload as *mut u8);
        } else {
            let copy = crate::typed_decode::typed_struct_of(value, row);
            make_read_only(copy);
            crate::array::lin_sealed_ptr_array_push_owned(out, copy);
        }
        if let Some(viewed) = viewed {
            lin_tagged_release(viewed);
        }
        lin_tagged_release(elem as *mut u8);
    }
    crate::array::seal_read_only_copy(out);
    Some(alloc_tagged(TAG_ARRAY, out as u64))
}

unsafe fn holds_union_values(layout: *const Layout) -> bool {
    !layout.is_null() && ((*layout).kind == SUM || (*layout).kind == UNION && (*layout).extra != 0)
}

/// [`view_union_source`] on each element of `arr`, which keeps being the same list. An element that
/// cannot be flagged is replaced by a flagged copy, unless another thread can read the list.
unsafe fn view_union_elements<const TESTED: bool>(arr: *mut LinArray, layout: *const Layout, depth: u32) {
    let writable = (*arr).elem_tag == 0xFF && !is_shared(crate::string::rc_peek(&(*arr).refcount));
    for i in 0..(*arr).len as i64 {
        let elem = lin_array_get_tagged(arr, i);
        if let Some(copy) = view_layout::<TESTED>(elem, layout, depth + 1) {
            if writable {
                let slot = (*arr).data.add(i as usize) as *mut TaggedVal;
                let old = std::ptr::read(slot);
                std::ptr::write(slot, std::ptr::read(copy as *const TaggedVal));
                crate::tagged::lin_tagged_free_box(copy);
                crate::tagged::release_tagged_payload_pub(&old);
            } else {
                lin_tagged_release(copy);
            }
        }
        lin_tagged_release(elem as *mut u8);
    }
}

/// Typed code reads the object `value` as a union value by copying it, so it is flagged for the
/// copy to be read-only. The flag is only ever set, atomically, since other threads may read the
/// object. A constant object is in read-only memory: a flagged copy to stand in for it is returned.
unsafe fn view_union_source(value: *const TaggedVal) -> Option<*mut u8> {
    let (tag, payload) = ((*value).tag, (*value).payload as *mut u8);
    let constant = crate::string::rc_is_frozen(crate::string::rc_peek(payload as *const u32));
    let (word, flag) = if tag == TAG_MAP {
        (std::ptr::addr_of_mut!((*(payload as *mut LinMap)).read_only), crate::map::MAP_UNION_COPIES)
    } else {
        ((payload as *mut u32).add(1), crate::sealed::UNION_COPIES_BIT)
    };
    let word = AtomicU32::from_ptr(word);
    if word.load(Ordering::Relaxed) & flag != 0 {
        return None;
    }
    if !constant {
        word.fetch_or(flag, Ordering::Relaxed);
        return None;
    }
    let mut map = crate::map::dynamic_to_map(value);
    if tag == TAG_MAP {
        map = copy_map(map);
    }
    (*map).read_only |= crate::map::MAP_UNION_COPIES;
    Some(alloc_tagged(TAG_MAP, map as u64))
}

/// Marks the union value `node`, just copied from `source`, read-only if `source` is flagged.
#[no_mangle]
pub unsafe extern "C" fn lin_sumnode_inherit_mark(source: *const LinMap, node: *mut u8) {
    if source.is_null() {
        return;
    }
    let flags = (*source).read_only;
    if flags & (crate::map::MAP_UNION_COPIES | crate::map::MAP_FROZEN) != 0 {
        make_node_read_only(node);
    }
    if flags & crate::map::MAP_FROZEN != 0 {
        *((node as *mut u32).add(1)) |= crate::sealed::FROZEN_BIT;
    }
}

unsafe fn make_node_read_only(node: *mut u8) {
    use crate::sumnode::VariantSlot;
    *((node as *mut u32).add(1)) |= crate::sealed::READ_ONLY_BIT;
    let desc = *((node.add(8)) as *const *const u8);
    crate::sumnode::for_each_variant_slot(node, desc, false, |slot| match slot {
        VariantSlot::Child(p) if is_copy(*p) => make_node_read_only(*p),
        VariantSlot::Sealed(p) if is_copy(*p) => make_read_only(*p),
        VariantSlot::Array(p) if is_copy(*p) => make_array_read_only(*p as *mut LinArray),
        VariantSlot::Tagged(value) if (*value).tag == TAG_RECORD && is_copy((*value).payload as *const u8) => {
            make_read_only((*value).payload as *mut u8)
        }
        VariantSlot::Tagged(value) if (*value).tag == TAG_ARRAY && is_copy((*value).payload as *const u8) => {
            make_array_read_only((*value).payload as *mut LinArray)
        }
        _ => {}
    });
}

/// Marks a node copied from a sum of another layout, and every node copied with it, read-only. A node
/// reached twice, as in a value that contains itself, is marked once.
#[no_mangle]
pub unsafe extern "C" fn lin_sumnode_mark_copy(node: *mut u8) {
    use crate::sumnode::VariantSlot;
    let mut seen = std::collections::HashSet::new();
    let mut pending = vec![node];
    while let Some(node) = pending.pop() {
        if node.is_null() || !seen.insert(node as usize) {
            continue;
        }
        *((node as *mut u32).add(1)) |= crate::sealed::READ_ONLY_BIT;
        let desc = *((node.add(8)) as *const *const u8);
        crate::sumnode::for_each_variant_slot(node, desc, false, |slot| match slot {
            VariantSlot::Child(p) => pending.push(*p),
            VariantSlot::Sealed(p) if is_copy(*p) => make_read_only(*p),
            VariantSlot::Array(p) if is_copy(*p) => make_array_read_only(*p as *mut LinArray),
            VariantSlot::Tagged(value) if (*value).tag == crate::tagged::TAG_SUMNODE => {
                pending.push((*value).payload as *mut u8)
            }
            VariantSlot::Tagged(value) if (*value).tag == TAG_RECORD && is_copy((*value).payload as *const u8) => {
                make_read_only((*value).payload as *mut u8)
            }
            VariantSlot::Tagged(value) if (*value).tag == TAG_ARRAY && is_copy((*value).payload as *const u8) => {
                make_array_read_only((*value).payload as *mut LinArray)
            }
            _ => {}
        });
    }
}

/// `lin_view_as` for a type holding lists of records.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_view_records(value: *const u8, layout: *const Layout) -> *mut u8 {
    view_layout::<false>(value as *const TaggedVal, layout, 0).unwrap_or_else(|| lin_tagged_clone(value))
}

/// [`lin_view_records`] for a name an `is` test narrowed.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_view_records_tested(value: *const u8, layout: *const Layout) -> *mut u8 {
    view_entry(value as *const TaggedVal, layout, 0).unwrap_or_else(|| lin_tagged_clone(value))
}

/// See the module documentation. Returns an owned box; `value` is borrowed.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_view_as(value: *const u8, desc: *const u8) -> *mut u8 {
    let d = Desc { base: desc };
    view(value as *const TaggedVal, &d, 0, 0).unwrap_or_else(|| lin_tagged_clone(value))
}

const READ_ONLY: &str =
    "Runtime error: cannot write to this copy: the value was declared with a wider type, or came from parsed data, so the write would not reach the original. Decode it with fromJson instead";

/// Fault a write to a list `lin_view_as` made, from generated code.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_fault_read_only_list(arr: *const LinArray) {
    fault_read_only(arr)
}

/// Only a build with `LIN_VERIFY_FROZEN` calls this: a write the compiler left unchecked met a
/// frozen value.
#[no_mangle]
pub extern "C-unwind" fn lin_fault_frozen_analysis() -> ! {
    crate::fault::runtime_fault("Runtime error: frozen-write analysis bug: a write without a check reached a frozen value")
}

const FROZEN: &str = "Runtime error: cannot write to a frozen value: `frozen(...)` makes a value read-only. Write to a copy of your own instead (`deepClone(value)` from std/object; `[...list]` and `{ ...value }` copy only the list or record itself)";

#[cold]
pub(crate) fn fault_frozen() -> ! {
    crate::fault::runtime_fault(FROZEN)
}

/// Fault a write to a list `lin_view_as` made.
#[cold]
pub(crate) unsafe fn fault_read_only(arr: *const LinArray) -> ! {
    if (*arr)._pad3[2] & crate::array::FROZEN_LIST != 0 {
        fault_frozen()
    }
    fault_copy()
}

#[cold]
fn fault_copy() -> ! {
    crate::fault::runtime_fault(READ_ONLY)
}

const READ_ONLY_RECORD_MAP: &str = "Runtime error: this value is a record, copied to be read as a map, so a write to it would be lost. Write to it where `is` has narrowed it to its record type, or write to a copy of your own (`{ ...value }`)";

#[cold]
pub(crate) unsafe fn fault_read_only_map(map: *const LinMap) -> ! {
    if (*map).read_only & crate::map::MAP_FROZEN != 0 {
        fault_frozen()
    }
    if (*map).read_only & crate::map::MAP_RECORD_COPY != 0 {
        crate::fault::runtime_fault(READ_ONLY_RECORD_MAP)
    }
    fault_copy()
}

const READ_ONLY_RECORD: &str = "Runtime error: this record was copied when it was converted to its type, so a write to it would be lost. Decode it with `T.fromJson(value)` (`T[].fromJson(value)` for a list) to get records you can change";

#[cold]
pub(crate) fn fault_read_only_record() -> ! {
    crate::fault::runtime_fault(READ_ONLY_RECORD)
}

#[cold]
pub(crate) unsafe fn fault_read_only_record_at(record: *const u8) -> ! {
    if crate::sealed::header_flags(record) & crate::sealed::FROZEN_BIT != 0 {
        fault_frozen()
    }
    if crate::sealed::header_flags(record) & crate::sealed::CALL_COPY_BIT == 0 {
        fault_read_only_record()
    }
    let kept = crate::sealed::record_field_names(record);
    crate::fault::runtime_fault(&format!(
        "Runtime error: this record is a copy holding only {kept}, made because a wider record was passed through a \
         function value to a narrower parameter, so the write would not reach the original. To change the original, \
         declare the parameter with the wider type, or an inline record type on a function called by name; to change a \
         copy, make it first (`val copy: T = value`) and pass that"
    ))
}

#[cold]
pub(crate) unsafe fn fault_read_only_node(node: *const u8) -> ! {
    if crate::sealed::header_flags(node) & crate::sealed::FROZEN_BIT != 0 {
        fault_frozen()
    }
    if crate::sealed::header_flags(node) & crate::sealed::CALL_COPY_BIT == 0 {
        fault_read_only_record()
    }
    crate::fault::runtime_fault(
        "Runtime error: this value is a copy, made because a record was passed through a function value to a \
         parameter of a sum type, so the write would not reach the original. To change the original, declare the \
         parameter with the record's type; to change a copy, make it first and pass that",
    )
}

/// The fault of a store that generated code makes into a read-only record.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_fault_read_only_record(record: *const u8) {
    fault_read_only_record_at(record)
}

/// Mark the sum node `copy`, converted from `source` to call a function value, if it is a copy.
#[no_mangle]
pub unsafe extern "C" fn lin_sumnode_mark_call_copy(copy: *mut u8, source: *const u8) {
    if copy.is_null() || copy as *const u8 == source {
        return;
    }
    make_node_read_only(copy);
    *((copy as *mut u32).add(1)) |= crate::sealed::CALL_COPY_BIT;
}

/// [`lin_sumnode_mark_call_copy`] for a node converted out of the boxed argument `source`.
#[no_mangle]
pub unsafe extern "C" fn lin_sumnode_mark_boxed_call_copy(copy: *mut u8, source: *const u8) {
    let source = source as *const crate::tagged::TaggedVal;
    if !source.is_null() && (*source).tag != crate::tagged::TAG_NULL {
        lin_sumnode_mark_call_copy(copy, (*source).payload as *const u8);
    }
}

/// Mark `copy`, made from the record `source` to call a function value, if it is a copy at all.
/// `source` is null where the record converted was not a struct.
#[no_mangle]
pub unsafe extern "C" fn lin_record_mark_call_copy(copy: *mut u8, source: *const u8) {
    if copy.is_null() || copy as *const u8 == source {
        return;
    }
    make_read_only(copy);
    mark_call_copies(copy);
}

/// Give `record`, and each record copied with it, the fault that names a call.
unsafe fn mark_call_copies(record: *mut u8) {
    *((record as *mut u32).add(1)) |= crate::sealed::CALL_COPY_BIT;
    let desc = *((record.add(8)) as *const *const u8);
    crate::sealed::for_each_slot(record, desc, 0, |slot| {
        if let crate::sealed::Slot::Ptr(crate::sealed::PtrKind::Sealed, p) = slot {
            if is_copy(*p) {
                mark_call_copies(*p);
            }
        }
    });
}

/// [`lin_record_mark_call_copy`] for a record converted out of the boxed argument `source`.
#[no_mangle]
pub unsafe extern "C" fn lin_record_mark_boxed_call_copy(copy: *mut u8, source: *const u8) {
    let source = source as *const crate::tagged::TaggedVal;
    if source.is_null() {
        return;
    }
    match (*source).tag {
        TAG_RECORD => lin_record_mark_call_copy(copy, (*source).payload as *const u8),
        TAG_MAP => lin_record_mark_call_copy(copy, std::ptr::null()),
        _ => {}
    }
}

/// Mark a record that a conversion made by copying, so that a write to it faults rather than being
/// lost. The program's stores look for the mark only in the records listed in `CopiedRecords`.
#[no_mangle]
pub unsafe extern "C" fn lin_record_make_read_only(record: *mut u8) {
    if !record.is_null() {
        make_read_only(record);
    }
}

/// Whether `value` is held by the copy being built and by nothing else. A value the source also holds
/// is the original, and stays writable.
unsafe fn is_copy(value: *const u8) -> bool {
    !value.is_null() && crate::string::rc_peek(value as *const u32) == 1
}

/// Make a record that was copied for a view, and everything copied with it, fault when written.
unsafe fn make_read_only(record: *mut u8) {
    *((record as *mut u32).add(1)) |= crate::sealed::READ_ONLY_BIT;
    let desc = *((record.add(8)) as *const *const u8);
    crate::deep::walk(|| crate::sealed::for_each_slot(record, desc, 0, |slot| make_slot_read_only(slot)));
}

unsafe fn make_slot_read_only(slot: crate::sealed::Slot) {
    use crate::sealed::{PtrKind, Slot};
    match slot {
        Slot::Ptr(PtrKind::Sealed, p) if is_copy(*p) => make_read_only(*p),
        Slot::Ptr(PtrKind::Array, p) if is_copy(*p) => make_array_read_only(*p as *mut LinArray),
        Slot::Tagged(value) if (*value).tag == TAG_RECORD && is_copy((*value).payload as *const u8) => {
            make_read_only((*value).payload as *mut u8)
        }
        Slot::Tagged(value) if (*value).tag == TAG_ARRAY && is_copy((*value).payload as *const u8) => {
            make_array_read_only((*value).payload as *mut LinArray)
        }
        _ => {}
    }
}

unsafe fn make_array_read_only(arr: *mut LinArray) {
    if (*arr).elem_tag != SEALED_PTR_ARRAY_TAG {
        return;
    }
    for i in 0..(*arr).len as usize {
        let record = *((*arr).data as *const *mut u8).add(i);
        if is_copy(record) {
            make_read_only(record);
        }
    }
    crate::array::seal_read_only_copy(arr);
}

/// Whether a record laid out as `narrow` leaves out a field of one laid out as `wide`, itself or in a
/// record it holds.
unsafe fn narrows(wide: *const u8, narrow: *const u8, seen: &mut Vec<(*const u8, *const u8)>) -> bool {
    if wide == narrow || wide.is_null() || narrow.is_null() || seen.contains(&(wide, narrow)) {
        return false;
    }
    seen.push((wide, narrow));
    let rows = |desc: *const u8| {
        let mut cur = 8usize;
        (0..(desc as *const u32).read_unaligned()).map(move |_| {
            let (_, kind, nested, name, next) = crate::sealed::read_named_field(desc, cur);
            cur = next;
            (kind, nested, name)
        })
    };
    if (wide as *const u32).read_unaligned() > (narrow as *const u32).read_unaligned() {
        return true;
    }
    rows(narrow).any(|(kind, nested, name)| {
        kind == lin_common::tags::NKIND_SEALED
            && rows(wide).any(|(k, wider, n)| k == kind && n == name && narrows(wider, nested, seen))
    })
}

/// Mark `out`, a record just projected from the value `source`, read-only if `source` is. A narrower
/// record than a frozen `source` is a copy of its own, which can be written.
#[no_mangle]
pub unsafe extern "C" fn lin_record_inherit_mark(source: *const TaggedVal, out: *mut u8) {
    if source.is_null() || out.is_null() || (*source).payload == 0 || (*source).payload as *mut u8 == out {
        return;
    }
    let named = |record: *const u8| *(record.add(16) as *const *const u8);
    let (read_only, frozen, narrowed) = match (*source).tag {
        TAG_MAP => {
            let map = (*source).payload as *const LinMap;
            let flags = (*map).read_only;
            let narrowed = !named(out).is_null() && (*map).len as usize > (named(out) as *const u32).read_unaligned() as usize;
            (flags & crate::map::MAP_READ_ONLY != 0, flags & crate::map::MAP_FROZEN != 0, narrowed)
        }
        TAG_RECORD => {
            let record = (*source).payload as *const u8;
            let flags = crate::sealed::header_flags(record);
            let frozen = flags & crate::sealed::FROZEN_BIT != 0;
            let narrowed = frozen && narrows(named(record), named(out), &mut Vec::new());
            (flags & crate::sealed::READ_ONLY_BIT != 0, frozen, narrowed)
        }
        _ => (false, false, false),
    };
    if frozen && narrowed {
        return;
    }
    if read_only {
        make_read_only(out);
    }
    if frozen {
        *(out as *mut u32).add(1) |= crate::sealed::FROZEN_BIT;
    }
}

/// Mark `out`, a list just rebuilt from the list `source`, as a read-only copy if `source` is one.
#[no_mangle]
pub unsafe extern "C" fn lin_array_inherit_mark(source: *const LinArray, out: *mut LinArray) {
    if source.is_null() || out.is_null() || (*source)._pad3[2] & !crate::array::FIXED_LENGTH == 0 || std::ptr::eq(source, out) {
        return;
    }
    if (*out).elem_tag == SEALED_PTR_ARRAY_TAG {
        make_array_read_only(out);
    } else {
        crate::array::seal_copy(out);
    }
    (*out)._pad3[2] |= (*source)._pad3[2] & crate::array::FROZEN_LIST;
}

// The map writers of a program that can hold a copy. The ordinary writers cannot unwind and do not
// look for one, so codegen calls these instead only in a program that reads a value through
// `lin_view_as`.

pub(crate) unsafe fn check_writable(map: *const LinMap) {
    if !map.is_null() && (*map).read_only & crate::map::MAP_READ_ONLY != 0 {
        fault_read_only_map(map);
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_set_checked(map: *mut LinMap, key: *mut LinString, val: *const TaggedVal) {
    check_writable(map);
    crate::map::map_set_inline(map, key, val);
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_set_int_checked(map: *mut LinMap, key: i64, val: *const TaggedVal) {
    crate::map::map_set_int_refusing(map, key, val);
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_set_bytes_checked(
    map: *mut LinMap,
    key_ptr: *const u8,
    key_len: u32,
    val: *const TaggedVal,
) {
    check_writable(map);
    crate::map::lin_map_set_bytes(map, key_ptr, key_len, val);
}

// A null slot makes a fused read-then-write fall back to a checked set.

#[no_mangle]
pub unsafe extern "C" fn lin_map_upsert_slot_checked(
    map: *mut LinMap,
    key: *mut LinString,
    value_tag: u8,
    is_new_out: *mut u8,
) -> *mut u8 {
    if !map.is_null() && (*map).read_only & crate::map::MAP_READ_ONLY != 0 {
        *is_new_out = 0;
        return std::ptr::null_mut();
    }
    crate::map::lin_map_upsert_slot(map, key, value_tag, is_new_out)
}

#[no_mangle]
pub unsafe extern "C" fn lin_map_upsert_slot_int_checked(
    map: *mut LinMap,
    key: i64,
    value_tag: u8,
    is_new_out: *mut u8,
) -> *mut u8 {
    if !map.is_null() && (*map).read_only & crate::map::MAP_READ_ONLY != 0 {
        *is_new_out = 0;
        return std::ptr::null_mut();
    }
    crate::map::lin_map_upsert_slot_int(map, key, value_tag, is_new_out)
}

#[no_mangle]
pub unsafe extern "C" fn lin_map_upsert_value_i32_checked(map: *mut LinMap, key: i64, out: *mut [u8; 2]) -> *mut u8 {
    if !map.is_null() && (*map).read_only & crate::map::MAP_READ_ONLY != 0 {
        *out = [0, 0];
        return std::ptr::null_mut();
    }
    crate::map::lin_map_upsert_value_i32(map, key, out)
}

#[no_mangle]
pub unsafe extern "C" fn lin_map_upsert_slot_bytes_checked(
    map: *mut LinMap,
    key_ptr: *const u8,
    key_len: u32,
    value_tag: u8,
    is_new_out: *mut u8,
) -> *mut u8 {
    if !map.is_null() && (*map).read_only & crate::map::MAP_READ_ONLY != 0 {
        *is_new_out = 0;
        return std::ptr::null_mut();
    }
    crate::map::lin_map_upsert_slot_bytes(map, key_ptr, key_len, value_tag, is_new_out)
}
