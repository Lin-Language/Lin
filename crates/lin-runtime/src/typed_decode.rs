//! Storage for `T.fromJson(v)` results (issue #1089).
//!
//! Typed code reads a `T` in T's own storage: records as structs, lists of records as pointer
//! arrays, number lists packed. A decoded value that kept the parsed storage would be converted to
//! a fresh copy at every use, so writes through one use never reach the next. After validation the
//! value is rebuilt once, following a layout tree codegen emits for `T`. Every list, record and map
//! `T` describes is new, so writes to the result never reach `v`; strings and the parts `T` types
//! `AnyVal` are shared.

use crate::array::{lin_array_alloc, lin_array_get_tagged, lin_push_dyn, LinArray, SEALED_ARRAY_TAG, SEALED_PTR_ARRAY_TAG};
use crate::decode::{is_error, passes_through, decode, Desc};
use crate::map::LinMap;
use crate::string::LinString;
use crate::tagged::*;

pub(crate) const RECORD: u32 = 1;
pub(crate) const RECORD_LIST: u32 = 2;
pub(crate) const NUMBER_LIST: u32 = 3;
pub(crate) const LIST: u32 = 4;
pub(crate) const TUPLE: u32 = 5;
pub(crate) const OPEN_RECORD: u32 = 6;
pub(crate) const MAP: u32 = 7;
pub(crate) const UNION: u32 = 8;
pub(crate) const SUM: u32 = 9;

/// One node of the layout tree; `count` children follow the header.
#[repr(C)]
pub struct Layout {
    pub(crate) kind: u32,
    count: u32,
    /// Struct size (record) or element tag (number list).
    pub(crate) extra: u64,
    /// Named descriptor (record, record list) or projector (sum).
    pub(crate) a: *const u8,
    /// Heap descriptor (record, record list).
    pub(crate) b: *const u8,
    /// Element drop function (record list).
    pub(crate) c: *const u8,
}

#[repr(C)]
pub(crate) struct Child {
    /// Field name, for records.
    pub(crate) key: *const LinString,
    /// Null when the value is shared.
    pub(crate) layout: *const Layout,
    /// The `fromJson` descriptor of a union member.
    pub(crate) desc: *const u8,
}

pub(crate) unsafe fn layout_children<'a>(layout: *const Layout) -> &'a [Child] {
    std::slice::from_raw_parts(layout.add(1) as *const Child, (*layout).count as usize)
}

pub(crate) unsafe fn key_bytes<'a>(key: *const LinString) -> &'a [u8] {
    std::slice::from_raw_parts((*key).data.as_ptr(), (*key).len as usize)
}

/// An owned box holding `value` in the storage `layout` describes. `value` is borrowed.
#[inline]
pub(crate) unsafe fn typed_value(value: *const TaggedVal, layout: *const Layout) -> *mut u8 {
    if value.is_null() || layout.is_null() {
        return lin_tagged_clone(value as *const u8);
    }
    crate::deep::walk(|| typed_level(value, layout))
}

#[inline(always)]
unsafe fn typed_level(value: *const TaggedVal, layout: *const Layout) -> *mut u8 {
    // `value` may be a map's scratch slot, which the reads below would overwrite.
    let held = std::ptr::read(value);
    let value = &held as *const TaggedVal;
    let (tag, payload) = (held.tag, held.payload);
    let l = &*layout;
    let is_object = matches!(tag, TAG_MAP | TAG_RECORD);
    match l.kind {
        RECORD if is_object => alloc_tagged(TAG_RECORD, typed_struct(value, layout) as u64),
        RECORD_LIST if tag == TAG_ARRAY && payload != 0 => {
            let arr = payload as *mut LinArray;
            let len = (*arr).len;
            let out = crate::array::lin_sealed_ptr_array_alloc_d(len.max(1), l.a, l.b, l.c);
            let element = layout_children(layout)[0].layout;
            for i in 0..len as i64 {
                let elem = lin_array_get_tagged(arr, i);
                crate::array::lin_sealed_ptr_array_push_owned(out, typed_struct(elem, element));
                lin_tagged_release(elem as *mut u8);
            }
            alloc_tagged(TAG_ARRAY, out as u64)
        }
        NUMBER_LIST if tag == TAG_ARRAY && payload != 0 => {
            let arr = payload as *mut LinArray;
            let packed = if (*arr).elem_tag == l.extra as u8 {
                crate::array::lin_array_clone_flat(arr)
            } else {
                crate::array::lin_array_as_flat(arr, l.extra as u8)
            };
            alloc_tagged(TAG_ARRAY, packed as u64)
        }
        LIST | TUPLE if tag == TAG_ARRAY && payload != 0 => {
            let arr = payload as *mut LinArray;
            if !matches!((*arr).elem_tag, 0xFF | SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG) {
                return alloc_tagged(TAG_ARRAY, crate::array::lin_array_clone_flat(arr) as u64);
            }
            let len = (*arr).len;
            let out = lin_array_alloc(len);
            let parts = layout_children(layout);
            for i in 0..len as usize {
                let part = if l.kind == LIST { parts[0].layout } else { parts.get(i).map_or(std::ptr::null(), |c| c.layout) };
                let elem = lin_array_get_tagged(arr, i as i64);
                let new = typed_value(elem, part);
                lin_push_dyn(out, new as *const TaggedVal);
                lin_tagged_release(new);
                lin_tagged_release(elem as *mut u8);
            }
            alloc_tagged(TAG_ARRAY, out as u64)
        }
        OPEN_RECORD | MAP if is_object => alloc_tagged(TAG_MAP, typed_entries(value, layout) as u64),
        UNION => {
            let member = layout_children(layout).iter().find(|c| member_accepts(value, c.desc));
            typed_value(value, member.map_or(std::ptr::null(), |c| c.layout))
        }
        SUM if is_object => {
            let project: unsafe extern "C-unwind" fn(*mut LinMap) -> *mut u8 = std::mem::transmute(l.a);
            let mut source = crate::map::dynamic_to_map(value);
            // A decoded value is the reader's own, so it is writable.
            if (*source).read_only & crate::map::MAP_UNION_COPIES != 0 {
                if tag == TAG_MAP {
                    source = crate::view::copy_map(source);
                } else {
                    (*source).read_only = 0;
                }
            }
            let node = project(source);
            crate::map::lin_map_release(source);
            alloc_tagged(TAG_SUMNODE, node as u64)
        }
        _ => lin_tagged_clone(value as *const u8),
    }
}

pub(crate) unsafe fn member_accepts(value: *const TaggedVal, desc: *const u8) -> bool {
    match decode(value as *const u8, &Desc { base: desc }, 0, &mut String::new(), false) {
        Ok(converted) => {
            if let Some(b) = converted {
                lin_tagged_release(b);
            }
            true
        }
        Err(_) => false,
    }
}

/// An owned struct of the record `layout` describes, from a map or record `value`.
unsafe fn typed_struct(value: *const TaggedVal, layout: *const Layout) -> *mut u8 {
    let Some(_open) = crate::deep::open((*value).payload as usize, layout as usize) else {
        crate::fault::runtime_fault(crate::deep::CYCLIC_COPY)
    };
    struct_of(value, layout, |entry, part| typed_value(entry, part))
}

unsafe fn struct_of(
    value: *const TaggedVal,
    layout: *const Layout,
    stored: impl Fn(*const TaggedVal, *const Layout) -> *mut u8,
) -> *mut u8 {
    let l = &*layout;
    let source = crate::map::dynamic_to_map(value);
    let _source = crate::shape::Owned::new(TAG_MAP, source as u64);
    let out = crate::sealed::lin_sealed_alloc(l.extra as usize, l.b, l.a);
    let partial = crate::sealed::Partial(out);
    for field in layout_children(layout) {
        let Some(entry) = crate::map::map_value(source, field.key).filter(|entry| entry.tag != TAG_NULL) else {
            continue;
        };
        let new = stored(&entry, field.layout);
        let boxed = crate::deep::Boxed(new);
        if let Some((offset, nkind, nested)) = crate::sealed::record_find_field(l.a, key_bytes(field.key)) {
            crate::sealed::pack_named_field(out.add(offset as usize), nkind, nested, new as *const TaggedVal);
        }
        drop(boxed);
    }
    std::mem::forget(partial);
    out
}

/// An owned struct of the record `layout` describes, holding `value`'s entries as they are.
pub(crate) unsafe fn typed_struct_of(value: *const TaggedVal, layout: *const Layout) -> *mut u8 {
    struct_of(value, layout, |entry, _| lin_tagged_clone(entry as *const u8))
}

/// A new map with `value`'s entries, each in the storage the layout gives for it.
unsafe fn typed_entries(value: *const TaggedVal, layout: *const Layout) -> *mut LinMap {
    let l = &*layout;
    let source = crate::map::dynamic_to_map(value);
    let key_kind = (*source).key_kind
        | if (*source).key_unsigned() { crate::map::KEY_FLAG_UNSIGNED } else { 0 };
    let out = crate::map::lin_map_alloc((*source).len, key_kind);
    if layout_children(layout).iter().all(|c| c.layout.is_null()) {
        crate::map::lin_map_merge(out, source);
        crate::map::lin_map_release(source);
        return out;
    }
    let keys = crate::map::lin_map_keys(source);
    for i in 0..(*keys).len as i64 {
        let key = lin_array_get_tagged(keys, i);
        if (*key).tag == TAG_STR {
            let text = (*key).payload as *mut LinString;
            let part = if l.kind == MAP {
                layout_children(layout)[0].layout
            } else {
                layout_children(layout).iter().find(|c| key_bytes(c.key) == key_bytes(text)).map_or(std::ptr::null(), |c| c.layout)
            };
            let entry = crate::map::map_value(source, text);
            let new = typed_value(entry.as_ref().map_or(std::ptr::null(), |entry| entry), part);
            crate::map::lin_map_set(out, text, new as *const TaggedVal);
            lin_tagged_release(new);
        } else {
            let number = (*key).payload as i64;
            let part = if l.kind == MAP { layout_children(layout)[0].layout } else { std::ptr::null() };
            let entry = crate::map::map_value_int(source, number);
            let new = typed_value(entry.as_ref().map_or(std::ptr::null(), |entry| entry), part);
            crate::map::lin_map_set_int(out, number, new as *const TaggedVal);
            lin_tagged_release(new);
        }
        lin_tagged_release(key as *mut u8);
    }
    crate::array::lin_array_release(keys);
    crate::map::lin_map_release(source);
    out
}

/// `lin_from_json`, giving a successful result the storage of the target type.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_from_json_typed(value: *const u8, desc: *const u8, layout: *const Layout) -> *mut u8 {
    let d = Desc { base: desc };
    if passes_through(value, &d) {
        return lin_tagged_clone(value);
    }
    let mut path = String::from("$");
    match decode(value, &d, 0, &mut path, false) {
        Ok(None) => typed_value(value as *const TaggedVal, layout),
        Ok(Some(converted)) => {
            let out = typed_value(converted as *const TaggedVal, layout);
            lin_tagged_release(converted);
            out
        }
        Err(_) if is_error(value) => lin_tagged_clone(value),
        Err(msg) => crate::fs::make_decode_error(&msg, &path),
    }
}
