//! Storing a narrowed number list packed (issue #1060).
//!
//! A value typed `Float64[]`, `Int32[]` … is read and written as a raw buffer, but a list built
//! behind `AnyVal` holds tagged 16-byte slots. A successful `is` (or the `AnyVal` coercion
//! boundary) repacks every number list inside the value in place, so all holders keep sharing one
//! list. A list is only ever repacked from tagged to packed, never back and never between widths,
//! so a loop or typed holder that sees a packed buffer keeps it.

use std::alloc::{alloc, dealloc, Layout};

use crate::array::{LinArray, LinArrayElem};
use crate::tagged::*;

/// What a successful test owes one list.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Want {
    /// Store it packed at this element tag.
    Pack(u8),
    /// It was narrowed to a list of non-numbers, whose holders read tagged slots.
    Keep,
}

#[derive(Default)]
pub(crate) struct Plan {
    entries: Vec<(*mut LinArray, Want)>,
}

impl Plan {
    pub(crate) unsafe fn push(&mut self, arr: *mut LinArray, want: Want) {
        crate::string::rc_inc!(arr as *mut u32);
        self.entries.push((arr, want));
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Forget the lists recorded after the first `len` (a union variant that did not match).
    pub(crate) unsafe fn truncate(&mut self, len: usize) {
        for (arr, _) in self.entries.drain(len..) {
            crate::array::lin_array_release(arr);
        }
    }

    /// Whether one list is wanted two ways at once, which no storage can serve.
    pub(crate) fn conflicts(&self) -> bool {
        let mut seen = std::collections::HashMap::new();
        self.entries.iter().any(|&(arr, want)| *seen.entry(arr).or_insert(want) != want)
    }

    pub(crate) unsafe fn commit(&mut self) {
        for &(arr, want) in &self.entries {
            match want {
                Want::Keep => mark_kept(arr),
                Want::Pack(tag) => {
                    if (*arr).elem_tag == 0xFF {
                        if !can_repack(arr) {
                            crate::fault::runtime_fault(
                                "Runtime error: cannot narrow a list shared between threads to a number list; decode it with fromJson instead",
                            );
                        }
                        repack(arr, tag);
                    }
                }
            }
        }
        self.truncate(0);
    }
}

impl Drop for Plan {
    fn drop(&mut self) {
        unsafe { self.truncate(0) }
    }
}

/// Whether a tagged list was already narrowed to a list of non-numbers.
pub(crate) unsafe fn is_kept(arr: *const LinArray) -> bool {
    (*arr)._pad3[0] != 0
}

unsafe fn mark_kept(arr: *mut LinArray) {
    // A frozen list takes no writes, and may be rodata.
    if !is_kept(arr) && !crate::string::rc_is_frozen(crate::string::rc_peek(&(*arr).refcount)) {
        (*arr)._pad3[0] = 1;
    }
}

/// Whether no other thread can be reading `arr`, so its storage may change. A list shared between
/// threads is either frozen or reachable from a module value a thread reads (`lin_mark_thread_visible`);
/// every other one, including a module value only this thread uses, is private.
#[cfg(feature = "shared-rc")]
unsafe fn can_repack(arr: *const LinArray) -> bool {
    let rc = crate::string::rc_peek(&(*arr).refcount);
    !crate::string::rc_is_frozen(rc) && (*arr)._pad3[1] == 0
}

#[cfg(not(feature = "shared-rc"))]
unsafe fn can_repack(_arr: *const LinArray) -> bool {
    true
}

/// Repack a tagged list at the `AnyVal` coercion boundary, if its storage may change and every
/// element converts to `tag`. Otherwise the caller copies it (or faults on the element).
pub(crate) unsafe fn repack_if_private(arr: *mut LinArray, tag: u8) -> bool {
    if is_kept(arr) || !can_repack(arr) {
        return false;
    }
    let float = matches!(tag, TAG_FLOAT32 | TAG_FLOAT64);
    for i in 0..(*arr).len as usize {
        let vtag = (*(*arr).data.add(i)).tag;
        let int = matches!(
            vtag,
            TAG_INT8 | TAG_INT16 | TAG_INT32 | TAG_INT64 | TAG_UINT8 | TAG_UINT16 | TAG_UINT32 | TAG_UINT64
        );
        if !(int || float && matches!(vtag, TAG_FLOAT32 | TAG_FLOAT64)) {
            return false;
        }
    }
    repack(arr, tag);
    true
}

/// Replace the tagged slots of `arr` with a packed buffer of `tag`. Every element is a number that
/// converts to `tag`.
pub(crate) unsafe fn repack(arr: *mut LinArray, tag: u8) {
    let len = (*arr).len as usize;
    let cap = len.max(4);
    let (esize, ealign) = crate::array::flat_elem_size_align(tag);
    let data = alloc(Layout::from_size_align_unchecked(esize * cap, ealign));
    let old = (*arr).data;
    for i in 0..len {
        let elem = &*old.add(i);
        let (vtag, payload) = (elem.tag, elem.payload);
        let int: i128 = crate::decode::num_as_i128(vtag, payload);
        let float = || match vtag {
            TAG_FLOAT32 | TAG_FLOAT64 => tagged_as_f64(vtag, payload),
            _ => int as f64,
        };
        match tag {
            TAG_INT8 | TAG_UINT8 => *data.add(i) = int as u8,
            TAG_INT16 | TAG_UINT16 => *(data as *mut u16).add(i) = int as u16,
            TAG_INT32 | TAG_UINT32 => *(data as *mut u32).add(i) = int as u32,
            TAG_INT64 | TAG_UINT64 => *(data as *mut u64).add(i) = int as u64,
            TAG_FLOAT32 => *(data as *mut f32).add(i) = float() as f32,
            _ => *(data as *mut f64).add(i) = float(),
        }
    }
    dealloc(
        old as *mut u8,
        Layout::from_size_align_unchecked(
            std::mem::size_of::<LinArrayElem>() * (*arr).cap as usize,
            std::mem::align_of::<LinArrayElem>(),
        ),
    );
    (*arr).data = data as *mut LinArrayElem;
    (*arr).cap = cap as u64;
    (*arr).elem_tag = tag;
    (*arr).elem_drop = std::ptr::null();
}

/// Mark every list inside a module value that another thread reads: it may never be repacked.
/// Called once the value is built, before any thread can reach it. The program may not mutate such
/// a value (ADR-042), so nothing is added to it later.
#[no_mangle]
pub unsafe extern "C" fn lin_mark_thread_visible(ptr: *mut u8, kind: u8) {
    #[cfg(feature = "shared-rc")]
    {
        use crate::transfer::{CAP_ARRAY, CAP_OBJECT, CAP_SEALED, CAP_SUMNODE, CAP_TAGGED};
        if ptr.is_null() {
            return;
        }
        let tag = match kind {
            CAP_ARRAY => TAG_ARRAY,
            CAP_OBJECT => TAG_MAP,
            CAP_SEALED => TAG_RECORD,
            CAP_SUMNODE => TAG_SUMNODE,
            CAP_TAGGED => {
                let tv = &*(ptr as *const TaggedVal);
                return mark_visible(tv.tag, tv.payload, 0);
            }
            _ => return,
        };
        mark_visible(tag, ptr as u64, 0);
    }
    #[cfg(not(feature = "shared-rc"))]
    let _ = (ptr, kind);
}

#[cfg(feature = "shared-rc")]
unsafe fn mark_visible(tag: u8, payload: u64, depth: u32) {
    // The depth bound ends a value that contains itself.
    if payload == 0 || depth > 256 {
        return;
    }
    match tag {
        TAG_ARRAY => {
            let arr = payload as *mut LinArray;
            // A frozen list is already never repacked, and may be rodata.
            if !crate::string::rc_is_frozen(crate::string::rc_peek(&(*arr).refcount)) {
                if (*arr)._pad3[1] != 0 {
                    return;
                }
                (*arr)._pad3[1] = 1;
            }
            if !matches!((*arr).elem_tag, 0xFF | 0xFE | 0xFD) {
                return;
            }
            for i in 0..(*arr).len as i64 {
                let elem = crate::array::lin_array_get_tagged(arr, i);
                if !elem.is_null() {
                    mark_visible((*elem).tag, (*elem).payload, depth + 1);
                    lin_tagged_release(elem as *mut u8);
                }
            }
        }
        TAG_MAP => {
            let _ = crate::map::map_try_for_each_value(payload as *const crate::map::LinMap, |v| {
                mark_visible(v.tag, v.payload, depth + 1);
                Ok::<(), ()>(())
            });
        }
        TAG_RECORD => {
            let rec = payload as *mut u8;
            let named = *((rec.add(16)) as *const *const u8);
            if !named.is_null() {
                crate::sealed::record_walk_fields(named, |_, offset, nkind, nested| {
                    let boxed = crate::sealed::box_field_value(rec, offset, nkind, nested) as *mut TaggedVal;
                    if !boxed.is_null() {
                        mark_visible((*boxed).tag, (*boxed).payload, depth + 1);
                        lin_tagged_release(boxed as *mut u8);
                    }
                });
            }
        }
        TAG_SUMNODE => {
            let tv = TaggedVal { tag, _pad: [0; 7], payload };
            let map = crate::map::dynamic_to_map(&tv);
            mark_visible(TAG_MAP, map as u64, depth + 1);
            crate::map::lin_map_release(map);
        }
        _ => {}
    }
}

/// End a compound pattern: apply or drop what its parts recorded.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_narrow_settle(matched: u8) {
    crate::decode::settle_deferred(matched & 1 != 0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::array::{lin_array_alloc, lin_array_push_tagged, lin_array_release};

    #[test]
    fn repack_keeps_the_array_and_its_elements() {
        unsafe {
            let arr = lin_array_alloc(4);
            for f in [1.5f64, 2.5] {
                let tv = TaggedVal { tag: TAG_FLOAT64, _pad: [0; 7], payload: f.to_bits() };
                lin_array_push_tagged(arr, &tv as *const TaggedVal as *const u8);
            }
            repack(arr, TAG_FLOAT64);
            assert_eq!((*arr).elem_tag, TAG_FLOAT64);
            assert_eq!(*((*arr).data as *const f64).add(1), 2.5);
            lin_array_release(arr);
        }
    }
}
