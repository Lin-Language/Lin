//! Lists of records behind `AnyVal` narrowed with `is` (issue #1089).
//!
//! Typed code reads a `P[]` as a pointer array of structs, while the list `is` accepted may hold
//! tagged values. Where nothing else can tell, a successful test converts the list in place, so every
//! name keeps seeing one list: each element is already a record of the layout, or an object only the
//! list holds, with exactly the record's fields. Otherwise the list is left alone, and typed code
//! reads it through a copy that cannot be pushed to.

use lin_common::shape::Shape;
use crate::array::{lin_array_get_tagged, LinArray, SEALED_PTR_ARRAY_TAG};
use crate::map::LinMap;
use crate::string::LinString;
use crate::tagged::*;
use crate::typed_decode::{
    key_bytes, layout_children, member_accepts, Layout, LIST, MAP, NUMBER_LIST, OPEN_RECORD, RECORD,
    RECORD_LIST, UNION,
};

const MAX_DEPTH: u32 = 128;

unsafe fn element(arr: *const LinArray, i: usize) -> *const TaggedVal {
    (*arr).data.add(i) as *const TaggedVal
}

unsafe fn has_layout(value: *const TaggedVal, layout: *const Layout) -> bool {
    let source = (*value).payload as *const u8;
    crate::sealed::lin_named_desc_same(*(source.add(16) as *const *const u8), (*layout).a) != 0
}

/// Run `f` on the field `key` of the record `value`, as a borrowed view; null if absent.
unsafe fn with_field<R>(value: *const TaggedVal, key: *const LinString, f: impl FnOnce(*const TaggedVal) -> R) -> R {
    let field = crate::sealed::record_get_field_bytes((*value).payload as *const u8, key_bytes(key)) as *const TaggedVal;
    let out = f(field);
    if !field.is_null() {
        lin_tagged_release(field as *mut u8);
    }
    out
}

/// Whether the map or record `value` can be a struct of `layout` without anything noticing.
unsafe fn can_become_record(value: *const TaggedVal, layout: *const Layout, depth: u32) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    let fields = layout_children(layout);
    match (*value).tag {
        // The record itself stays, so it may be held anywhere; its lists must be convertible.
        TAG_RECORD if has_layout(value, layout) => fields.iter().filter(|f| !f.layout.is_null()).all(|field| {
            with_field(value, field.key, |held| {
                held.is_null()
                    || (*held).tag == TAG_NULL
                    || match (*field.layout).kind {
                        RECORD => (*held).tag == TAG_RECORD && has_layout(held, field.layout) && can_become_record(held, field.layout, depth + 1),
                        _ => can_be_field(held, field.layout, depth + 1),
                    }
            })
        }),
        // Another layout is replaced, so only the list may hold it, and it has no parts to check.
        TAG_RECORD => {
            let source = (*value).payload as *const u8;
            let desc = *(source.add(16) as *const *const u8);
            !desc.is_null()
                && crate::string::rc_peek(source as *const u32) == 1
                && (desc as *const u32).read_unaligned() as usize == fields.len()
                && fields.iter().all(|f| f.layout.is_null() && crate::sealed::record_find_field(desc, key_bytes(f.key)).is_some())
        }
        TAG_MAP => {
            let map = (*value).payload as *const LinMap;
            crate::string::rc_peek(&(*map).refcount) == 1
                && (*map).read_only & crate::map::MAP_READ_ONLY == 0
                && (*map).len as usize == fields.len()
                && fields.iter().all(|field| {
                    let Some(held) = crate::map::map_value(map, field.key) else {
                        return false;
                    };
                    can_be_field(&held, field.layout, depth + 1)
                })
        }
        _ => false,
    }
}

/// Whether a record field can hold `value` itself (or, for a record, the struct made from it).
unsafe fn can_be_field(value: *const TaggedVal, layout: *const Layout, depth: u32) -> bool {
    if layout.is_null() || (*value).tag == TAG_NULL {
        return true;
    }
    let tag = (*value).tag;
    let list = (*value).payload as *const LinArray;
    match (*layout).kind {
        RECORD => can_become_record(value, layout, depth),
        RECORD_LIST => tag == TAG_ARRAY && can_convert(list, layout, depth),
        NUMBER_LIST => tag == TAG_ARRAY && (*list).elem_tag == (*layout).extra as u8,
        LIST | MAP => layout_children(layout).iter().all(|c| c.layout.is_null()),
        _ => false,
    }
}

/// Whether a list declared with the element shape `declared` can hold only records of `desc`.
unsafe fn declares_only(declared: *const Shape, desc: *const u8) -> bool {
    declared.is_null()
        || crate::shape::is_record_list(&*declared) && crate::view::record_within((*declared).record, desc, 0)
}

/// Whether the list `arr` is, or can be made, the pointer array `layout` describes.
unsafe fn can_convert(arr: *const LinArray, layout: *const Layout, depth: u32) -> bool {
    if (*arr).elem_tag == SEALED_PTR_ARRAY_TAG {
        return crate::sealed::lin_named_desc_same((*arr).elem_named_desc, (*layout).a) != 0;
    }
    let row = layout_children(layout)[0].layout;
    (*arr).elem_tag == 0xFF
        && crate::narrow::can_repack(arr)
        && (*arr)._pad3[2] & !crate::array::FIXED_LENGTH == 0
        && declares_only(crate::shape::list_shape(arr), (*layout).a)
        && (0..(*arr).len as usize).all(|i| can_become_record(element(arr, i), row, depth + 1))
}

/// An owned struct of `layout` holding the entries of `value`, which [`can_become_record`] accepted.
unsafe fn take_record(value: *const TaggedVal, layout: *const Layout) -> *mut u8 {
    if (*value).tag == TAG_RECORD && has_layout(value, layout) {
        let source = (*value).payload as *mut u8;
        crate::memory::lin_rc_retain(source as *mut u32);
        convert(value, layout, 0);
        return source;
    }
    let out = crate::sealed::lin_sealed_alloc((*layout).extra as usize, (*layout).b, (*layout).a);
    for field in layout_children(layout) {
        let Some((offset, nkind, nested)) = crate::sealed::record_find_field((*layout).a, key_bytes(field.key)) else {
            continue;
        };
        let slot = out.add(offset as usize);
        if (*value).tag == TAG_RECORD {
            with_field(value, field.key, |held| {
                if !held.is_null() && (*held).tag != TAG_NULL {
                    crate::sealed::pack_named_field(slot, nkind, nested, held);
                }
            });
            continue;
        }
        let held = crate::map::map_value((*value).payload as *const LinMap, field.key).unwrap_unchecked();
        if held.tag == TAG_NULL {
            continue;
        }
        match field.layout.as_ref().map(|l| l.kind) {
            Some(RECORD) => {
                let record = take_record(&held, field.layout);
                let boxed = TaggedVal { tag: TAG_RECORD, payload: record as u64, ..held };
                crate::sealed::pack_named_field(slot, nkind, nested, &boxed);
                crate::sealed::lin_sealed_release_self(record);
            }
            Some(RECORD_LIST) => {
                convert_list(held.payload as *mut LinArray, field.layout);
                crate::sealed::pack_named_field(slot, nkind, nested, &held);
            }
            _ => crate::sealed::pack_named_field(slot, nkind, nested, &held),
        }
    }
    out
}

/// Turn the tagged list `arr`, which [`can_convert`] accepted, into a pointer array.
unsafe fn convert_list(arr: *mut LinArray, layout: *const Layout) {
    if (*arr).elem_tag == SEALED_PTR_ARRAY_TAG {
        return;
    }
    let row = layout_children(layout)[0].layout;
    let len = (*arr).len as usize;
    let out = crate::array::lin_sealed_ptr_array_alloc_d((len as u64).max(1), (*layout).a, (*layout).b, (*layout).c);
    for i in 0..len {
        crate::array::lin_sealed_ptr_array_push_owned(out, take_record(element(arr, i), row));
    }
    // The header keeps its address and count; the old slots leave with the temporary one.
    std::ptr::swap_nonoverlapping(arr, out, 1);
    std::mem::swap(&mut (*arr).refcount, &mut (*out).refcount);
    crate::array::lin_array_release(out);
}

/// Convert every record list in `value` that can be converted.
unsafe fn convert(value: *const TaggedVal, layout: *const Layout, depth: u32) {
    if value.is_null() || layout.is_null() || depth > MAX_DEPTH {
        return;
    }
    let held = std::ptr::read(value);
    // A value with a second owner may be reached again, or hold itself: converting it once is enough.
    if matches!(held.tag, TAG_ARRAY | TAG_MAP | TAG_RECORD)
        && held.payload != 0
        && crate::string::rc_peek(held.payload as *const u32) > 1
        && crate::deep::meet(value, layout as usize, 0).is_none()
    {
        return;
    }
    let kind = (*layout).kind;
    if kind == UNION {
        if let Some(member) = layout_children(layout).iter().find(|c| member_accepts(&held, c.desc)) {
            convert(&held, member.layout, depth + 1);
        }
        return;
    }
    match held.tag {
        TAG_ARRAY if held.payload != 0 => {
            let arr = held.payload as *mut LinArray;
            if kind == RECORD_LIST && can_convert(arr, layout, depth) {
                convert_list(arr, layout);
            } else if (kind == LIST || kind == RECORD_LIST) && (*arr).elem_tag == 0xFF {
                let part = layout_children(layout)[0].layout;
                for i in 0..(*arr).len as usize {
                    convert(element(arr, i), part, depth + 1);
                }
            }
        }
        TAG_MAP if matches!(kind, RECORD | OPEN_RECORD | MAP) => {
            let map = held.payload as *const LinMap;
            if kind == MAP {
                let part = layout_children(layout)[0].layout;
                if part.is_null() {
                    return;
                }
                let keys = crate::map::lin_map_keys(map);
                for i in 0..(*keys).len as i64 {
                    let key = lin_array_get_tagged(keys, i);
                    if (*key).tag == TAG_STR {
                        if let Some(entry) = crate::map::map_value(map, (*key).payload as *const _) {
                            convert(&entry, part, depth + 1);
                        }
                    } else {
                        if let Some(entry) = crate::map::map_value_int(map, (*key).payload as i64) {
                            convert(&entry, part, depth + 1);
                        }
                    }
                    lin_tagged_release(key as *mut u8);
                }
                crate::array::lin_array_release(keys);
            } else {
                for field in layout_children(layout) {
                    if let Some(entry) = crate::map::map_value(map, field.key) {
                        convert(&entry, field.layout, depth + 1);
                    }
                }
            }
        }
        // A parsed object read as a map or open record: walk a map view, which shares its lists.
        TAG_RECORD if matches!(kind, MAP | OPEN_RECORD) => {
            let map = crate::map::lin_union_force_to_map(value as *const u8);
            let view = TaggedVal { tag: TAG_MAP, payload: map as u64, ..held };
            convert(&view, layout, depth + 1);
            crate::map::lin_map_release(map);
        }
        TAG_RECORD if kind == RECORD => {
            for field in layout_children(layout).iter().filter(|f| !f.layout.is_null()) {
                with_field(&held, field.key, |part| convert(part, field.layout, depth + 1));
            }
        }
        _ => {}
    }
}

/// `lin_matches_schema`, converting the record lists of a value that matches.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_matches_schema_typed(value: *const u8, desc: *const u8, layout: *const Layout) -> u8 {
    let tv = value as *const TaggedVal;
    if !tv.is_null() && (*layout).kind == RECORD_LIST && (*layout).extra != 0 && (*tv).tag == TAG_ARRAY && (*tv).payload != 0 {
        let arr = (*tv).payload as *const LinArray;
        if (*arr).elem_tag == SEALED_PTR_ARRAY_TAG && crate::sealed::lin_named_desc_same((*arr).elem_named_desc, (*layout).a) != 0 {
            return 1;
        }
    }
    let matched = crate::decode::lin_matches_schema(value, desc);
    if matched != 0 {
        let _met = crate::deep::met_scope();
        convert(value as *const TaggedVal, layout, 0);
    }
    matched
}
