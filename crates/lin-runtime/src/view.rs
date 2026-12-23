//! Reading a narrowed `AnyVal` out as a typed value (issues #1067, #1069).
//!
//! `is` accepts a value whose storage differs from what typed code reads: a parsed object is a
//! record where the type says `{ String: V }`, and a number list another thread can read stays
//! tagged where the type says it is packed. Where such a value leaves the narrowed name as a typed
//! value, `lin_view_as` gives it the type's storage: the value itself if it already has it, else a
//! copy. A copy of parsed data is read-only, so a write to it cannot be lost unnoticed.

use crate::array::{
    lin_array_alloc, lin_array_get_tagged, lin_push_dyn, LinArray, SEALED_ARRAY_TAG, SEALED_PTR_ARRAY_TAG,
};
use crate::decode::{number_tag, unwrap_node, Desc, KIND_ARRAY, KIND_FIXED, KIND_MAP, KIND_OBJECT, KIND_UNION};
use crate::map::LinMap;
use crate::string::LinString;
use crate::tagged::*;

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

/// An owned box holding `value` in the storage of the type at `node`, or `None` when it already has
/// it. `value` is borrowed.
unsafe fn view(value: *const TaggedVal, desc: &Desc, node: usize, depth: u32) -> Option<*mut u8> {
    if value.is_null() || depth > MAX_DEPTH || !may_convert(desc, node, 0) {
        return None;
    }
    let n = unwrap_node(desc, node);
    let (tag, payload) = ((*value).tag, (*value).payload);
    match desc.u8_at(n) {
        KIND_UNION => {
            let variant = (0..desc.u32_at(n + 1) as usize)
                .map(|i| desc.u32_at(n + 5 + i * 4) as usize)
                .find(|&v| crate::decode::is_test(value as *const u8, desc, v))?;
            view(value, desc, variant, depth + 1)
        }
        KIND_MAP if matches!(tag, TAG_MAP | TAG_RECORD | TAG_SUMNODE) => {
            let val_node = desc.u32_at(n + 1) as usize;
            view_map(value, |_| Some(val_node), tag != TAG_MAP, desc, depth)
        }
        KIND_OBJECT if matches!(tag, TAG_MAP | TAG_RECORD) => {
            let fields: Vec<(&str, usize)> = desc.object_fields(n).collect();
            let field = |key: &[u8]| fields.iter().find(|(k, _)| k.as_bytes() == key).map(|&(_, v)| v);
            view_map(value, field, false, desc, depth)
        }
        KIND_ARRAY if tag == TAG_ARRAY && payload != 0 => {
            let elem = desc.u32_at(n + 1) as usize;
            let arr = payload as *mut LinArray;
            if let Some(packed) = number_tag(desc, elem) {
                return view_numbers(arr, packed);
            }
            view_list(arr, |_| elem, desc, depth)
        }
        KIND_FIXED if tag == TAG_ARRAY && payload != 0 => {
            let count = desc.u32_at(n + 1) as usize;
            let position = |i: usize| desc.u32_at(n + 5 + i.min(count.saturating_sub(1)) * 4) as usize;
            let arr = payload as *mut LinArray;
            let first = (count > 0).then(|| number_tag(desc, position(0))).flatten();
            match first {
                Some(t) if (1..count).all(|i| number_tag(desc, position(i)) == Some(t)) => view_numbers(arr, t),
                _ => view_list(arr, position, desc, depth),
            }
        }
        _ => None,
    }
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
unsafe fn view_list(arr: *mut LinArray, node: impl Fn(usize) -> usize, desc: &Desc, depth: u32) -> Option<*mut u8> {
    if !matches!((*arr).elem_tag, 0xFF | SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG) {
        return None;
    }
    let len = (*arr).len as usize;
    let mut changed: Vec<(usize, *mut u8)> = Vec::new();
    for i in 0..len {
        let elem = lin_array_get_tagged(arr, i as i64);
        if let Some(new) = view(elem, desc, node(i), depth + 1) {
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
    (*out)._pad3[2] = 1;
    Some(alloc_tagged(TAG_ARRAY, out as u64))
}

/// The map or record `value`, its entries viewed at the node `node` gives for their key. `copy`
/// says the value is not a map, so the result is one even when no entry changes.
unsafe fn view_map(
    value: *const TaggedVal,
    node: impl Fn(&[u8]) -> Option<usize>,
    copy: bool,
    desc: &Desc,
    depth: u32,
) -> Option<*mut u8> {
    let map = crate::map::dynamic_to_map(value);
    let mut changed: Vec<(*mut LinString, *mut u8)> = Vec::new();
    let keys = crate::map::lin_map_keys(map);
    for i in 0..(*keys).len as i64 {
        let key = lin_array_get_tagged(keys, i);
        if (*key).tag == TAG_STR {
            let name = (*key).payload as *mut LinString;
            let text = std::slice::from_raw_parts((*name).data.as_ptr(), (*name).len as usize);
            if let Some(at) = node(text) {
                let entry = crate::map::lin_map_get(map, name);
                if let Some(new) = view(entry, desc, at, depth + 1) {
                    crate::string::rc_inc!(name as *mut u32);
                    changed.push((name, new));
                }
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
    for (name, new) in changed {
        crate::map::lin_map_set(out, name, new as *const TaggedVal);
        crate::string::lin_string_release(name);
        lin_tagged_release(new);
    }
    (*out).read_only = 1;
    Some(alloc_tagged(TAG_MAP, out as u64))
}

unsafe fn copy_map(map: *mut LinMap) -> *mut LinMap {
    let key_kind = (*map).key_kind
        | if (*map).key_unsigned != 0 { crate::map::KEY_FLAG_UNSIGNED } else { 0 };
    let out = crate::map::lin_map_alloc((*map).len, key_kind);
    crate::map::lin_map_merge(out, map);
    crate::map::lin_map_release(map);
    out
}

/// See the module documentation. Returns an owned box; `value` is borrowed.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_view_as(value: *const u8, desc: *const u8) -> *mut u8 {
    let d = Desc { base: desc };
    view(value as *const TaggedVal, &d, 0, 0).unwrap_or_else(|| lin_tagged_clone(value))
}

const READ_ONLY: &str =
    "Runtime error: cannot write to a copy of parsed data; the write would not reach the original. Decode it with fromJson instead";

/// Fault a write to a list `lin_view_as` made.
#[cold]
pub(crate) fn fault_read_only() -> ! {
    crate::fault::runtime_fault(READ_ONLY)
}

// The map writers of a program that can hold a copy. The ordinary writers cannot unwind and do not
// look for one, so codegen calls these instead only in a program that reads a value through
// `lin_view_as`.

unsafe fn check_writable(map: *const LinMap) {
    if !map.is_null() && (*map).read_only != 0 {
        fault_read_only();
    }
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_set_checked(map: *mut LinMap, key: *mut LinString, val: *const TaggedVal) {
    check_writable(map);
    crate::map::lin_map_set(map, key, val);
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_set_int_checked(map: *mut LinMap, key: i64, val: *const TaggedVal) {
    check_writable(map);
    crate::map::lin_map_set_int(map, key, val);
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
    if !map.is_null() && (*map).read_only != 0 {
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
    if !map.is_null() && (*map).read_only != 0 {
        *is_new_out = 0;
        return std::ptr::null_mut();
    }
    crate::map::lin_map_upsert_slot_int(map, key, value_tag, is_new_out)
}

#[no_mangle]
pub unsafe extern "C" fn lin_map_upsert_slot_bytes_checked(
    map: *mut LinMap,
    key_ptr: *const u8,
    key_len: u32,
    value_tag: u8,
    is_new_out: *mut u8,
) -> *mut u8 {
    if !map.is_null() && (*map).read_only != 0 {
        *is_new_out = 0;
        return std::ptr::null_mut();
    }
    crate::map::lin_map_upsert_slot_bytes(map, key_ptr, key_len, value_tag, is_new_out)
}
