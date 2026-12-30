//! Storing a narrowed number list packed (issue #1060).
//!
//! A value typed `Float64[]`, `Int32[]` … is read and written as a raw buffer, but a list built
//! behind `AnyVal` holds tagged 16-byte slots. A successful `is` repacks every number list inside the value in place, so all holders keep sharing one
//! list. A list is only ever repacked from tagged to packed, never back and never between widths,
//! so a loop or typed holder that sees a packed buffer keeps it.

use std::alloc::{alloc, Layout};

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
    /// Record what `arr` is owed. A list another thread can read is left as it is, and not even its
    /// count is touched.
    pub(crate) unsafe fn push(&mut self, arr: *mut LinArray, want: Want) {
        // Repacking changes no value, so a frozen list no other thread can reach is repacked too.
        let flags = (*arr)._pad3[2];
        let read_only_copy = flags & crate::array::FROZEN_LIST == 0 && flags & !crate::array::FIXED_LENGTH != 0;
        if !can_repack(arr) || read_only_copy {
            return;
        }
        // A list declared to hold more than this width stays as its owner reads it.
        let declared = crate::shape::list_shape(arr);
        if let Want::Pack(tag) = want {
            if !declared.is_null()
                && (*declared).accepts & lin_common::shape::TUPLE == 0
                && crate::shape::packed_tag(&*declared) != Some(tag)
            {
                return;
            }
        }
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
pub(crate) unsafe fn can_repack(arr: *const LinArray) -> bool {
    let rc = crate::string::rc_peek(&(*arr).refcount);
    !crate::string::rc_is_frozen(rc) && (*arr)._pad3[1] == 0
}

#[cfg(not(feature = "shared-rc"))]
pub(crate) unsafe fn can_repack(_arr: *const LinArray) -> bool {
    true
}

/// Pack a list of nothing but `Float64` before it is shared between threads, while its storage can
/// still change. No test can tell it from a list narrowed to `Float64[]`, and nothing can be stored
/// into it afterwards.
#[cfg(feature = "shared-rc")]
pub(crate) unsafe fn pack_floats_before_sharing(arr: *mut LinArray) {
    if (*arr).elem_tag != 0xFF || (*arr).len == 0 || is_kept(arr) {
        return;
    }
    let slots = std::slice::from_raw_parts((*arr).data, (*arr).len as usize);
    if slots.iter().all(|s| s.tag == TAG_FLOAT64) {
        repack(arr, TAG_FLOAT64);
    }
}

/// Replace the tagged slots of `arr` with a packed buffer of `tag`. Every element is a number that
/// converts to `tag`.
pub(crate) unsafe fn repack(arr: *mut LinArray, tag: u8) {
    let len = (*arr).len as usize;
    let cap = len.max(4);
    let (esize, ealign) = crate::array::flat_elem_size_align(tag);
    let data = alloc(Layout::from_size_align_unchecked(esize * cap, ealign));
    let old = (*arr).data;
    let slots = std::slice::from_raw_parts(old, len);
    // Integer payloads are sign- or zero-extended to 64 bits, so truncating one is exact.
    let int = |e: &LinArrayElem| match e.tag {
        TAG_FLOAT32 | TAG_FLOAT64 => crate::decode::num_as_i128(e.tag, e.payload) as u64,
        _ => e.payload,
    };
    let float = |e: &LinArrayElem| match e.tag {
        TAG_FLOAT64 => f64::from_bits(e.payload),
        TAG_FLOAT32 => tagged_as_f64(e.tag, e.payload),
        TAG_UINT64 => e.payload as f64,
        _ => e.payload as i64 as f64,
    };
    match tag {
        TAG_INT8 | TAG_UINT8 => fill(data, slots, |e| int(e) as u8),
        TAG_INT16 | TAG_UINT16 => fill(data as *mut u16, slots, |e| int(e) as u16),
        TAG_INT32 | TAG_UINT32 => fill(data as *mut u32, slots, |e| int(e) as u32),
        TAG_INT64 | TAG_UINT64 => fill(data as *mut u64, slots, int),
        TAG_FLOAT32 => fill(data as *mut f32, slots, |e| float(e) as f32),
        _ => fill(data as *mut f64, slots, float),
    }
    crate::array::free_data(arr);
    (*arr).front = 0;
    (*arr).data = data as *mut LinArrayElem;
    (*arr).cap = if (*arr)._pad3[2] == 0 { cap } else { len } as u64;
    (*arr).elem_tag = tag;
    (*arr).elem_drop = std::ptr::null();
}

#[inline]
unsafe fn fill<T>(data: *mut T, slots: &[LinArrayElem], value: impl Fn(&LinArrayElem) -> T) {
    for (i, slot) in slots.iter().enumerate() {
        data.add(i).write(value(slot));
    }
}

/// An empty list of one-byte flags holds nothing to tell it from any other empty list, so a test
/// against a list type treats it as one: it becomes a tagged list that still takes only flags, which
/// the test may pack as numbers. Typed code holds no stale tag or data pointer: this runs only inside
/// runtime calls, after which the header is read again, and never on a list another thread reads.
pub(crate) unsafe fn untype_empty_flags(arr: *mut LinArray) {
    if !can_repack(arr) || crate::string::rc_is_frozen(crate::string::rc_peek(&(*arr).refcount)) {
        return;
    }
    let cap = 4;
    let data = alloc(Layout::array::<crate::array::LinArrayElem>(cap).unwrap());
    crate::array::free_data(arr);
    (*arr).front = 0;
    (*arr).data = data as *mut crate::array::LinArrayElem;
    (*arr).cap = cap as u64;
    (*arr).elem_tag = 0xFF;
    (*arr).elem_drop = std::ptr::null();
}

/// Added to the kind given to [`lin_mark_thread_visible`] for a value that holds no list a test
/// could repack, only lists of flags: an empty one is made tagged, and nothing is marked.
#[cfg(feature = "shared-rc")]
const FLAGS_ONLY: u8 = 0x80;

/// Mark every list inside a module value that another thread reads: it may not be repacked once this
/// returns.
/// Called once the value is built, before any thread can reach it. The program may not mutate such
/// a value (ADR-042), so nothing is added to it later.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_mark_thread_visible(ptr: *mut u8, kind: u8) {
    #[cfg(feature = "shared-rc")]
    {
        use crate::transfer::{CAP_ARRAY, CAP_OBJECT, CAP_SEALED, CAP_SUMNODE, CAP_TAGGED};
        if ptr.is_null() {
            return;
        }
        let mark = kind & FLAGS_ONLY == 0;
        let tag = match kind & !FLAGS_ONLY {
            CAP_ARRAY => TAG_ARRAY,
            CAP_OBJECT => TAG_MAP,
            CAP_SEALED => TAG_RECORD,
            CAP_SUMNODE => TAG_SUMNODE,
            CAP_TAGGED => {
                let tv = &*(ptr as *const TaggedVal);
                return mark_visible(tv.tag, tv.payload, 0, mark);
            }
            _ => return,
        };
        mark_visible(tag, ptr as u64, 0, mark);
    }
    #[cfg(not(feature = "shared-rc"))]
    let _ = (ptr, kind);
}

#[cfg(feature = "shared-rc")]
unsafe fn mark_visible(tag: u8, payload: u64, depth: u32, mark: bool) {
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
                // Before any thread can read it, so that no two of them do this at once.
                if (*arr).len == 0 && (*arr).elem_tag == crate::tagged::TAG_BOOL {
                    untype_empty_flags(arr);
                }
                if mark {
                    (*arr)._pad3[1] = 1;
                    pack_floats_before_sharing(arr);
                }
            }
            if !matches!((*arr).elem_tag, 0xFF | 0xFE | 0xFD) {
                return;
            }
            for i in 0..(*arr).len as i64 {
                let elem = crate::array::lin_array_get_tagged(arr, i);
                if !elem.is_null() {
                    mark_visible((*elem).tag, (*elem).payload, depth + 1, mark);
                    lin_tagged_release(elem as *mut u8);
                }
            }
        }
        TAG_MAP => {
            let _ = crate::map::map_try_for_each_value(payload as *const crate::map::LinMap, |v| {
                mark_visible(v.tag, v.payload, depth + 1, mark);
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
                        mark_visible((*boxed).tag, (*boxed).payload, depth + 1, mark);
                        lin_tagged_release(boxed as *mut u8);
                    }
                });
            }
        }
        TAG_SUMNODE => {
            let tv = TaggedVal { tag, _pad: [0; 7], payload };
            let map = crate::map::dynamic_to_map(&tv);
            mark_visible(TAG_MAP, map as u64, depth + 1, mark);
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

    /// ThreadSanitizer checks that threads testing one shared list write nothing to it.
    #[cfg(feature = "shared-rc")]
    #[test]
    fn a_thread_shared_list_is_never_written_by_a_test() {
        unsafe {
            let arr = lin_array_alloc(4);
            let tv = TaggedVal { tag: TAG_INT32, _pad: [0; 7], payload: 1 };
            lin_array_push_tagged(arr, &tv as *const TaggedVal as *const u8);
            lin_mark_thread_visible(arr as *mut u8, crate::transfer::CAP_ARRAY);
            let shared = arr as usize;
            let readers: Vec<_> = (0..4)
                .map(|i| {
                    std::thread::spawn(move || {
                        let arr = shared as *mut LinArray;
                        for _ in 0..100 {
                            let mut plan = Plan::default();
                            plan.push(arr, if i % 2 == 0 { Want::Pack(TAG_INT64) } else { Want::Keep });
                            plan.commit();
                        }
                    })
                })
                .collect();
            for reader in readers {
                reader.join().unwrap();
            }
            assert_eq!(((*arr).elem_tag, is_kept(arr)), (0xFF, false));
            lin_array_release(arr);
        }
    }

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
