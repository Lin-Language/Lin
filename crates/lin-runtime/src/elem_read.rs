//! Element reads that return the value in registers instead of allocating a box for it.

use crate::array::{lin_array_get_tagged, LinArray, SEALED_ARRAY_TAG, SEALED_PTR_ARRAY_TAG};
use crate::tagged::{TaggedVal, TaggedWords, OWNED_WORD, TAG_ARRAY};

/// `lin_array_get_tagged` without the box: the element's tag and payload, returned in registers, with a
/// reference of its own. Release it with `lin_tagged_drop_value`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_get_value(arr: *const LinArray, idx: i64) -> crate::tagged::TaggedWords {
    element::<false>(arr, idx)
}

/// [`lin_array_get_value`] with no reference for the caller, which holds the list and writes nothing
/// while it reads the value. A value built by the read has one, marked [`crate::tagged::OWNED_WORD`];
/// release it with `lin_tagged_drop_borrowed`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_borrow_value(arr: *const LinArray, idx: i64) -> crate::tagged::TaggedWords {
    element::<true>(arr, idx)
}

#[inline(always)]
unsafe fn element<const BORROW: bool>(arr: *const LinArray, idx: i64) -> crate::tagged::TaggedWords {
    use crate::tagged::*;
    let set = |tag: u8, payload: u64| TaggedWords { tag: tag as u64, payload };
    if arr.is_null() {
        return set(TAG_NULL, 0);
    }
    let len = (*arr).len as i64;
    let at = if idx >= 0 && idx < len { idx as usize } else {
        out_of_bounds(idx, len);
    };
    let data = (*arr).data;
    match (*arr).elem_tag {
        TAG_INT32 => set(TAG_INT32, *(data as *const i32).add(at) as i64 as u64),
        TAG_INT64 => set(TAG_INT64, *(data as *const i64).add(at) as u64),
        TAG_UINT8 => set(TAG_INT32, *(data as *const u8).add(at) as u64),
        TAG_BOOL => set(TAG_BOOL, *(data as *const u8).add(at) as u64),
        TAG_INT8 => set(TAG_INT32, *(data as *const i8).add(at) as i64 as u64),
        TAG_UINT16 => set(TAG_INT32, *(data as *const u16).add(at) as u64),
        TAG_INT16 => set(TAG_INT32, *(data as *const i16).add(at) as i64 as u64),
        TAG_UINT32 => set(TAG_INT64, *(data as *const u32).add(at) as u64),
        TAG_FLOAT32 => set(TAG_FLOAT32, (*(data as *const f32).add(at)).to_bits() as u64),
        TAG_FLOAT64 => set(TAG_FLOAT64, (*(data as *const f64).add(at)).to_bits()),
        TAG_UINT64 => set(TAG_UINT64, *(data as *const u64).add(at)),
        SEALED_PTR_ARRAY_TAG => {
            let record = *(data as *const *mut u8).add(at);
            if record.is_null() {
                set(TAG_NULL, 0)
            } else {
                if !BORROW {
                    crate::memory::lin_rc_retain(record as *mut u32);
                }
                set(TAG_RECORD, record as u64)
            }
        }
        SEALED_ARRAY_TAG => built_element::<BORROW>(arr, idx),
        _ => {
            let elem = &*(data.add(at) as *const TaggedVal);
            if !BORROW {
                crate::tagged::retain_tagged_payload_pub(elem);
            }
            set(elem.tag, elem.payload)
        }
    }
}

/// An element of an inline record array, which the read has to build.
#[inline(never)]
unsafe fn built_element<const BORROW: bool>(arr: *const LinArray, idx: i64) -> TaggedWords {
    let boxed = lin_array_get_tagged(arr, idx);
    let mut words = TaggedWords { tag: (*boxed).tag as u64, payload: (*boxed).payload };
    crate::tagged::lin_tagged_free_box(boxed as *mut u8);
    if BORROW {
        words.tag |= OWNED_WORD;
    }
    words
}

#[cold]
#[inline(never)]
unsafe fn out_of_bounds(idx: i64, len: i64) -> ! {
    crate::fault::runtime_fault(&format!("Runtime error: array index {} out of bounds (len {})", idx, len))
}

/// `at(list, index)`: element `idx`, counting from the end when negative, or null outside the list.
/// The value has a reference of its own.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_at_value(arr: *const LinArray, idx: i64) -> TaggedWords {
    let len = if arr.is_null() { 0 } else { (*arr).len as i64 };
    let at = if idx < 0 { idx + len } else { idx };
    if at < 0 || at >= len {
        return TaggedWords { tag: crate::tagged::TAG_NULL as u64, payload: 0 };
    }
    lin_array_get_value(arr, at)
}

/// [`lin_array_at_value`] as [`lin_array_borrow_value`] reads.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_at_borrow(arr: *const LinArray, idx: i64) -> TaggedWords {
    let len = if arr.is_null() { 0 } else { (*arr).len as i64 };
    let at = if idx < 0 { idx + len } else { idx };
    if at < 0 || at >= len {
        return TaggedWords { tag: crate::tagged::TAG_NULL as u64, payload: 0 };
    }
    element::<true>(arr, at)
}

/// [`lin_array_at_value`] as a box.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_at(arr: *const LinArray, idx: i64) -> *mut u8 {
    let v = lin_array_at_value(arr, idx);
    crate::tagged::alloc_tagged(v.tag as u8, v.payload)
}

/// A box's tag and payload with a reference of their own, the box staying where it is. Null is Null.
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_share_words(p: *const u8) -> TaggedWords {
    let Some(v) = (p as *const TaggedVal).as_ref() else {
        return TaggedWords { tag: crate::tagged::TAG_NULL as u64, payload: 0 };
    };
    crate::tagged::retain_tagged_payload_pub(v);
    TaggedWords { tag: v.tag as u64, payload: v.payload }
}

/// An owned box's tag and payload, the reference going with them. Null is Null.
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_move_words(p: *mut u8) -> TaggedWords {
    let Some(v) = (p as *const TaggedVal).as_ref() else {
        return TaggedWords { tag: crate::tagged::TAG_NULL as u64, payload: 0 };
    };
    let words = TaggedWords { tag: v.tag as u64, payload: v.payload };
    crate::tagged::lin_tagged_free_box(p);
    words
}

/// `value[idx]` on a value whose shape is known only at run time, as [`lin_array_get_value`] reads.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_union_get_int_value(tv: *const u8, idx: i64) -> TaggedWords {
    union_get_int::<false>(tv, idx)
}

/// [`lin_union_get_int_value`] as [`lin_array_borrow_value`] reads.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_union_get_int_borrow(tv: *const u8, idx: i64) -> TaggedWords {
    union_get_int::<true>(tv, idx)
}

#[inline(always)]
unsafe fn union_get_int<const BORROW: bool>(tv: *const u8, idx: i64) -> TaggedWords {
    if let Some(v) = (tv as *const TaggedVal).as_ref() {
        if v.tag == TAG_ARRAY && idx >= 0 {
            return element::<BORROW>(v.payload as *const LinArray, idx);
        }
    }
    let mut words = lin_tagged_move_words(crate::tagged::lin_union_get_int(tv, idx));
    if BORROW {
        words.tag |= OWNED_WORD;
    }
    words
}
