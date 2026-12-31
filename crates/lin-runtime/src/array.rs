use std::alloc::{alloc, alloc_zeroed, dealloc, realloc, Layout};

/// Heap-allocated growable array.
/// Layout: refcount (u32) | elem_tag (u8) | _pad3 ([u8;3]) | len (u64) | cap (u64) | data (*mut LinArrayElem)
///         | elem_stride (u32) | front (u32) | elem_desc (*const u8) | elem_named_desc (*const u8) | elem_drop (*const u8)
/// elem_tag == 0xFF → tagged elements (LinArrayElem 16-byte layout).
/// elem_tag == TAG_INT32/INT64/FLOAT32/FLOAT64 → flat scalar elements (raw T-sized layout).
/// elem_tag == 0xFE (SEALED_ARRAY_TAG) → inline contiguous HEADER-LESS sealed-record payloads of
///   `elem_stride` bytes each, with `elem_desc` the heap-only field descriptor (sealed-records Stage
///   3) and `elem_named_desc` the NAMED full-field descriptor (PERFORMANCE.md § Representation is determined by the type,
///   read only by the boxed materialize-on-read path).
///
/// `data` is the first element, which is past the start of the buffer once elements have been cut
/// from the front; `cap` counts from `data`, and `front` holds the number of bytes skipped.
///
/// The trailing fields are appended AFTER `data` (offset 32+) so they never disturb the fixed
/// offsets the codegen and flat/tagged runtime paths read (refcount@0, elem_tag@4, len@8, cap@16,
/// data@24). All allocations use `size_of::<LinArray>()`, so growing the struct is transparent to
/// the existing families.
#[repr(C)]
pub struct LinArray {
    pub refcount: u32,
    pub elem_tag: u8,
    /// `[0]` narrowed to a list of non-numbers, `[1]` reachable from another thread (see `narrow`),
    /// `[2]` a read-only copy (see `view`).
    pub(crate) _pad3: [u8; 3],
    pub len: u64,
    pub cap: u64,
    pub data: *mut LinArrayElem,
    /// Byte stride of one element (sealed-record arrays only).
    pub elem_stride: u32,
    /// The free bytes between the start of the buffer and `data`, left by elements cut from the
    /// front. `cap` counts from `data`.
    pub front: u32,
    /// Heap-only field descriptor for sealed-record elements (`lin_runtime::sealed` layout), or NULL
    /// when the record is scalar-only / the array is not a sealed-record array. Drives per-element
    /// heap-field RC (retain/release walks).
    pub elem_desc: *const u8,
    /// NAMED full-field descriptor (`lin_runtime::sealed` NamedDesc layout): EVERY field with its
    /// name + offset + kind, used ONLY by `lin_array_get_tagged`'s 0xFE materialize-on-read branch
    /// (PERFORMANCE.md § Representation is determined by the type mechanism (i)). NULL when the array is not a sealed-record array.
    pub elem_named_desc: *const u8,
    /// Generated element-drop loop `void(slots: *mut *mut u8, len: u64)` of a pointer-backed (0xFD)
    /// record array whose element type was static where it was allocated, or NULL (runtime-built
    /// arrays, every other element tag). It releases one reference to each of `len` records.
    pub elem_drop: *const u8,
}

/// `elem_tag` sentinel for an array of inline contiguous sealed-record payloads (Stage 3). Distinct
/// from `0xFF` (tagged) and the scalar `TAG_*` flat tags. Kept in lockstep with
/// `Codegen::SEALED_ARRAY_TAG`.
pub const SEALED_ARRAY_TAG: u8 = 0xFE;

/// `elem_tag` sentinel for an array of 8-byte POINTERS to sealed-record structs (Stage 1 pointer-
/// backed representation). Each slot is a `*mut u8` sealed struct pointer (with full 16-byte header
/// + field payload). The array SHARES elements: `push(arr, t)` retains `t`'s refcount, so `t["x"]=5`
/// is visible through `arr[i]["x"]`. The `elem_named_desc` on the array drives dynamic dispatch
/// (materialize-on-read, toString, eq). Kept in lockstep with `Codegen::SEALED_PTR_ARRAY_TAG`.
pub const SEALED_PTR_ARRAY_TAG: u8 = 0xFD;

#[repr(C)]
pub struct LinArrayElem {
    pub tag: u8,
    _pad: [u8; 7],
    /// For scalar types this is the value directly (int/float/bool/null).
    /// For pointer types (String, Array, Object, Closure) this is the pointer.
    pub payload: u64,
}

// A tagged array element IS a `TaggedVal`: `lin_array_get_tagged` reinterprets element memory
// as a TaggedVal and codegen `copy_nonoverlapping(.., 16)` between the two. They must stay
// byte-identical, so pin the layout at compile time.
const _: () = {
    assert!(core::mem::size_of::<LinArrayElem>() == core::mem::size_of::<crate::tagged::TaggedVal>());
    assert!(core::mem::offset_of!(LinArrayElem, tag) == 0);
    assert!(core::mem::offset_of!(LinArrayElem, payload) == 8);
    // Generated code reads these header fields itself.
    assert!(core::mem::offset_of!(LinArray, elem_tag) == 4);
    assert!(core::mem::offset_of!(LinArray, _pad3) == 5);
    assert!(core::mem::offset_of!(LinArray, len) == 8);
    assert!(core::mem::offset_of!(LinArray, data) == 24);
    assert!(core::mem::offset_of!(LinArray, elem_named_desc) == 48);
    assert!(core::mem::size_of::<LinArrayElem>() == 16);
};

unsafe fn array_elem_layout(cap: u64) -> Layout {
    Layout::from_size_align_unchecked(
        std::mem::size_of::<LinArrayElem>() * cap as usize,
        std::mem::align_of::<LinArrayElem>(),
    )
}

/// (size, align) of one element for a given `elem_tag`. Flat scalar arrays store raw
/// values of the element's natural width; `0xFF` (tagged) stores 16-byte LinArrayElem.
/// The data buffer MUST be freed with the same layout it was allocated with, so this
/// must match each flat family's `$alloc`/`$free` (e.g. lin_flat_array_alloc_u8 uses
/// size_of::<u8>()). Using the tagged 16-byte layout to free a flat array corrupts the heap.
pub(crate) fn flat_elem_size_align(elem_tag: u8) -> (usize, usize) {
    use crate::tagged::*;
    match elem_tag {
        TAG_INT32 | TAG_UINT32 | TAG_FLOAT32 => (4, 4),
        TAG_INT64 | TAG_UINT64 | TAG_FLOAT64 => (8, 8),
        TAG_UINT8 | TAG_INT8 | TAG_BOOL => (1, 1),
        TAG_UINT16 | TAG_INT16 => (2, 2),
        // 0xFF and anything else: tagged 16-byte elements.
        _ => (
            std::mem::size_of::<LinArrayElem>(),
            std::mem::align_of::<LinArrayElem>(),
        ),
    }
}

unsafe fn array_layout() -> Layout {
    Layout::from_size_align_unchecked(
        std::mem::size_of::<LinArray>(),
        std::mem::align_of::<LinArray>(),
    )
}

/// Faults when `len`, a length a program asked to allocate, is negative.
#[inline]
unsafe fn check_length(len: u64) {
    if (len as i64) < 0 {
        negative_length(len as i64);
    }
}

#[cold]
#[inline(never)]
fn negative_length(len: i64) -> ! {
    crate::fault::runtime_fault(&format!("Runtime error: array length {len} is negative"))
}

/// A new list header: no stride and no free bytes in front of `data`.
#[inline(always)]
unsafe fn alloc_header() -> *mut LinArray {
    let arr = crate::alloc_object(array_layout()) as *mut LinArray;
    if arr.is_null() {
        std::alloc::handle_alloc_error(array_layout());
    }
    (*arr).elem_stride = 0;
    (*arr).front = 0;
    // A list of one-byte flags keeps its shape here, and becomes a tagged list that reads it.
    (*arr).elem_named_desc = std::ptr::null();
    arr
}

/// Free the element buffer of `arr`. `front` still describes the old buffer afterwards.
#[inline(always)]
pub(crate) unsafe fn free_data(arr: *mut LinArray) {
    let (size, align) = element_size_align(arr);
    let skipped = (*arr).front as usize;
    let layout = Layout::from_size_align_unchecked(size * (*arr).cap as usize + skipped, align);
    dealloc(((*arr).data as *mut u8).sub(skipped), layout);
}

/// Move the elements of `arr` back to the start of its buffer, so that `data` is the allocation again
/// and `cap` is all of it. Every reallocation needs this first.
unsafe fn rebase(arr: *mut LinArray) {
    rebase_by(arr, (*arr).front as usize);
}

/// [`rebase`] for a list with `skipped` free bytes in front, however many `front` records.
unsafe fn rebase_by(arr: *mut LinArray, skipped: usize) {
    if skipped == 0 {
        return;
    }
    let (size, _) = element_size_align(arr);
    let data = (*arr).data as *mut u8;
    let base = data.sub(skipped);
    std::ptr::copy(data, base, (*arr).len as usize * size);
    (*arr).data = base as *mut LinArrayElem;
    (*arr).cap += (skipped / size) as u64;
    (*arr).front = 0;
}

/// For a full list about to take another element: reclaim any free slots in front. True when there
/// were at least as many of them as elements, which is room enough without growing; fewer would have
/// a list that drops and pushes in turn moving everything again and again.
#[inline(always)]
unsafe fn reclaim_front(arr: *mut LinArray) -> bool {
    (*arr).front != 0 && reclaim_skipped(arr)
}

#[cold]
#[inline(never)]
unsafe fn reclaim_skipped(arr: *mut LinArray) -> bool {
    let skipped = (*arr).front as usize;
    rebase(arr);
    skipped >= (*arr).len as usize * element_size_align(arr).0
}

#[no_mangle]
pub unsafe extern "C" fn lin_array_alloc(initial_cap: u64) -> *mut LinArray {
    let cap = initial_cap.max(4);
    let ptr = alloc_header();
    (*ptr).refcount = 1;
    (*ptr).elem_tag = 0xFF;
    (*ptr)._pad3 = [0; 3];
    (*ptr).len = 0;
    (*ptr).cap = cap;
    (*ptr).elem_drop = std::ptr::null();
    // A tagged list keeps its element shape here (`shape`).
    (*ptr).elem_named_desc = std::ptr::null();
    let elem_layout = array_elem_layout(cap);
    (*ptr).data = crate::alloc_object(elem_layout) as *mut LinArrayElem;
    ptr
}

/// A list of the `len` strings `next` gives, each with a ref for the list.
///
/// # Safety
/// `next` returns live strings and does not unwind.
#[inline(always)]
pub(crate) unsafe fn string_list(len: usize, mut next: impl FnMut() -> *mut crate::string::LinString) -> *mut LinArray {
    let arr = lin_array_alloc(len as u64);
    for i in 0..len {
        let payload = next() as u64;
        (*arr).data.add(i).write(LinArrayElem { tag: crate::tagged::TAG_STR, _pad: [0; 7], payload });
    }
    (*arr).len = len as u64;
    arr
}

/// A writable list of the contents of `src`, a constant literal held as static data: its lists are
/// copied, and its strings, which are immortal, shared.
#[no_mangle]
pub unsafe extern "C" fn lin_array_copy_static(src: *const LinArray) -> *mut LinArray {
    let (tag, len) = ((*src).elem_tag, (*src).len);
    let cap = len.max(4);
    if tag == 0xFF {
        let arr = lin_array_alloc(cap);
        std::ptr::copy_nonoverlapping((*src).data, (*arr).data, len as usize);
        for i in 0..len as usize {
            let slot = (*arr).data.add(i);
            if (*slot).tag == crate::tagged::TAG_ARRAY {
                (*slot).payload = lin_array_copy_static((*slot).payload as *const LinArray) as u64;
            }
        }
        (*arr).len = len;
        return arr;
    }
    let (size, align) = flat_elem_size_align(tag);
    let arr = alloc_header();
    (*arr).refcount = 1;
    (*arr).elem_tag = tag;
    (*arr)._pad3 = [0; 3];
    (*arr).len = len;
    (*arr).cap = cap;
    (*arr).data = alloc(Layout::from_size_align_unchecked(size * cap as usize, align)) as *mut LinArrayElem;
    std::ptr::copy_nonoverlapping((*src).data as *const u8, (*arr).data as *mut u8, size * len as usize);
    arr
}

/// `lin_array_alloc` for an array whose static element type is a sum: `elem_drop` is the generated
/// `void(slots: *mut LinArrayElem, len: u64)` loop that releases `len` slots (a sum node inline, any
/// other tag through `lin_array_release_elem`).
#[no_mangle]
pub unsafe extern "C" fn lin_array_alloc_d(initial_cap: u64, elem_drop: *const u8) -> *mut LinArray {
    let arr = lin_array_alloc(initial_cap);
    (*arr).elem_drop = elem_drop;
    arr
}

/// Deep-copy a FLAT scalar array (elem_tag != 0xFF): allocate a fresh header + raw element
/// buffer of the same width and copy the bytes verbatim. Flat arrays hold no pointers, so a
/// byte copy is a complete deep copy. Used by the thread-transfer path (transfer.rs).
pub unsafe fn lin_array_clone_flat(src: *const LinArray) -> *mut LinArray {
    let len = (*src).len;
    let cap = (*src).cap.max(4);
    let elem_tag = (*src).elem_tag;
    let (esize, ealign) = flat_elem_size_align(elem_tag);
    let ptr = alloc_header();
    (*ptr).refcount = 1;
    (*ptr).elem_tag = elem_tag;
    (*ptr)._pad3 = [0; 3];
    (*ptr).len = len;
    (*ptr).cap = cap;
    let data_layout = Layout::from_size_align_unchecked(esize * cap as usize, ealign);
    (*ptr).data = alloc(data_layout) as *mut LinArrayElem;
    if len > 0 {
        std::ptr::copy_nonoverlapping(
            (*src).data as *const u8,
            (*ptr).data as *mut u8,
            esize * len as usize,
        );
    }
    ptr
}

/// Build a FLAT scalar array of element-tag `elem_tag` from `len` raw i64 keys, narrowing each
/// key to the element's width. Used by `lin_keys_flat` (ADR-026, revised): an Int-keyed map's
/// keys are stored as i64, but a statically `K[]`-typed (e.g. `UInt8[]`) consumer reads a FLAT
/// width-K array. `elem_tag` MUST be one of the integer flat tags (TAG_INT8/UINT8/…/INT64/UINT64);
/// `flat_elem_size_align` selects the element byte width and the data buffer is freed by
/// `lin_array_free` with the same width (it dispatches on `elem_tag`). The truncating store is a
/// plain integer cast — the static key type guarantees every key fits the width.
pub unsafe fn lin_flat_array_from_i64_keys(
    keys: *const i64,
    len: u64,
    elem_tag: u8,
) -> *mut LinArray {
    flat_array_of_keys(len, elem_tag, |i| *keys.add(i))
}

/// [`lin_flat_array_from_i64_keys`] with the `i`th key given by `key`.
#[inline(always)]
pub(crate) unsafe fn flat_array_of_keys(len: u64, elem_tag: u8, key: impl Fn(usize) -> i64) -> *mut LinArray {
    let cap = len.max(1);
    let (esize, ealign) = flat_elem_size_align(elem_tag);
    let ptr = alloc_header();
    (*ptr).refcount = 1;
    (*ptr).elem_tag = elem_tag;
    (*ptr)._pad3 = [0; 3];
    (*ptr).len = len;
    (*ptr).cap = cap;
    (*ptr).elem_stride = 0;
    (*ptr).elem_desc = std::ptr::null();
    (*ptr).elem_named_desc = std::ptr::null();
    let data_layout = Layout::from_size_align_unchecked(esize * cap as usize, ealign);
    let data = alloc(data_layout) as *mut u8;
    (*ptr).data = data as *mut LinArrayElem;
    for i in 0..len as usize {
        let k = key(i);
        // Narrow the i64 key to the element width and store it raw at the correct stride.
        match esize {
            1 => *(data.add(i)) = k as u8,
            2 => *(data.add(i * 2) as *mut u16) = k as u16,
            4 => *(data.add(i * 4) as *mut u32) = k as u32,
            _ => *(data.add(i * 8) as *mut u64) = k as u64,
        }
    }
    ptr
}

/// Free a new list whose data could not be allocated, so is null.
pub(crate) unsafe fn free_without_data(arr: *mut LinArray) {
    dealloc(arr as *mut u8, array_layout());
}

#[no_mangle]
pub unsafe extern "C" fn lin_array_free(arr: *mut LinArray) {
    free_data(arr);
    dealloc(arr as *mut u8, array_layout());
}

/// Convert `src` IN PLACE to the representation of `fresh` (a +1 rebuild of `src`'s elements, e.g.
/// a tagged 0xFF `Tree[]` field rebuilt into a 0xFD pointer-backed buffer) and return `src` with a
/// +1 for the caller. The header pointer is kept, so every alias of `src` (the record field it was
/// read from, other bindings) sees the converted buffer and a later `push`/`set` through any of them
/// writes the one shared array. `fresh` takes `src`'s old contents and is released, which drops the
/// old elements. A frozen `src` is never mutated: `fresh` is returned as the copy.
#[no_mangle]
pub unsafe extern "C" fn lin_array_adopt_contents(src: *mut LinArray, fresh: *mut LinArray) -> *mut LinArray {
    if src.is_null() || fresh.is_null() || src == fresh || crate::string::rc_is_frozen(crate::string::rc_peek(&(*src).refcount)) {
        return fresh;
    }
    core::mem::swap(&mut (*src).elem_tag, &mut (*fresh).elem_tag);
    core::mem::swap(&mut (*src).len, &mut (*fresh).len);
    core::mem::swap(&mut (*src).cap, &mut (*fresh).cap);
    core::mem::swap(&mut (*src).data, &mut (*fresh).data);
    core::mem::swap(&mut (*src).front, &mut (*fresh).front);
    core::mem::swap(&mut (*src).elem_stride, &mut (*fresh).elem_stride);
    core::mem::swap(&mut (*src).elem_desc, &mut (*fresh).elem_desc);
    core::mem::swap(&mut (*src).elem_named_desc, &mut (*fresh).elem_named_desc);
    core::mem::swap(&mut (*src).elem_drop, &mut (*fresh).elem_drop);
    lin_array_release(fresh);
    #[cfg(feature = "shared-rc")]
    if crate::frozen::is_shared_rc(crate::string::rc_peek(&(*src).refcount)) {
        crate::frozen::promote_array_elements(src);
    }
    crate::string::rc_inc!(src as *mut u32);
    src
}

/// Decrement refcount; when it reaches zero, release all heap-typed elements then free.
#[no_mangle]
pub unsafe extern "C" fn lin_array_release(arr: *mut LinArray) {
    if arr.is_null() {
        return;
    }
    // Frozen (immortal) arrays carry a saturated refcount and must never be freed or
    // decremented — they are deep-frozen, shared read-only across threads, and program-lifetime
    // (Frozen<T>, ADR-044). The read-only guard makes retain/release no-ops, so concurrent reads
    // of a frozen graph from N threads never write the refcount → race-free with non-atomic RC.
    debug_assert!((*arr).refcount > 0, "lin_array_release: refcount underflow (double free)");
    crate::string::rc_dec_then!(arr as *mut u32, {
        lin_array_drop(arr);
    });
}

/// Release what the `count` elements of `arr` from `from` own, leaving their slots dead.
#[inline(always)]
unsafe fn release_elements(arr: *mut LinArray, from: usize, count: usize) {
    // Flat scalar arrays hold no pointers.
    if (*arr).elem_tag == 0xFF {
        let slots = (*arr).data.add(from);
        if !(*arr).elem_drop.is_null() {
            let drop_elems: unsafe extern "C-unwind" fn(*const LinArrayElem, u64) = std::mem::transmute((*arr).elem_drop);
            drop_elems(slots, count as u64);
        } else {
            // The leading scalars, all of a list of them, are passed over eight tags at a time: those
            // below `TAG_STR` (`Null`, flags, numbers) own nothing. The first is tested alone, so that a
            // list of anything else reads one tag here.
            let mut from = 0;
            while from + 8 <= count
                && (*slots.add(from)).tag < crate::tagged::TAG_STR
                && (1..8).fold(0, |most, k| (*slots.add(from + k)).tag.max(most)) < crate::tagged::TAG_STR
            {
                from += 8;
            }
            // A list of strings, the common one, is released without the call and dispatch for each.
            for i in from..count {
                let slot = slots.add(i);
                if (*slot).tag == crate::tagged::TAG_STR {
                    crate::string::release_string((*slot).payload as *mut crate::string::LinString);
                } else if !crate::tagged::is_scalar_tag((*slot).tag) {
                    release_tagged_elem(slot);
                }
            }
        }
    } else if (*arr).elem_tag == SEALED_ARRAY_TAG {
        // Inline records: release each one's heap fields. A scalar-only record has a NULL `elem_desc`.
        let first = ((*arr).data as *mut u8).add(from * (*arr).elem_stride as usize);
        crate::sealed::release_sealed_array_elems(first, count as u64, (*arr).elem_stride as u64, (*arr).elem_desc);
    } else if (*arr).elem_tag == SEALED_PTR_ARRAY_TAG {
        // Each slot is a retained record pointer.
        let slots = ((*arr).data as *const *mut u8).add(from);
        if !(*arr).elem_drop.is_null() {
            let drop_elems: unsafe extern "C-unwind" fn(*const *mut u8, u64) = std::mem::transmute((*arr).elem_drop);
            drop_elems(slots, count as u64);
        } else {
            for i in 0..count {
                let sptr = *slots.add(i);
                if !sptr.is_null() {
                    crate::sealed::lin_sealed_release_self(sptr);
                }
            }
        }
    }
}

/// The bytes and alignment of one element slot of `arr`.
unsafe fn element_size_align(arr: *const LinArray) -> (usize, usize) {
    match (*arr).elem_tag {
        SEALED_ARRAY_TAG => ((*arr).elem_stride.max(1) as usize, 8),
        SEALED_PTR_ARRAY_TAG => (8, 8),
        tag => flat_elem_size_align(tag),
    }
}

/// Set the capacity of `arr`, which has no free slots in front, to `cap` slots. Where there is no
/// memory for that, `arr` is left as it is.
unsafe fn set_capacity(arr: *mut LinArray, cap: usize) {
    debug_assert_eq!((*arr).front, 0);
    let (size, align) = element_size_align(arr);
    let layout = Layout::from_size_align_unchecked(size * (*arr).cap as usize, align);
    let Some(bytes) = size.checked_mul(cap).filter(|&bytes| bytes <= isize::MAX as usize) else {
        return;
    };
    let data = crate::out_of_memory::recoverable(|| realloc((*arr).data as *mut u8, layout, bytes));
    if data.is_null() {
        return;
    }
    (*arr).data = data as *mut LinArrayElem;
    (*arr).cap = cap as u64;
}

/// Give the new, empty result of a `filter` room for all `len` elements of a large source, so that
/// it never grows.
#[no_mangle]
pub unsafe extern "C" fn lin_array_reserve_filtered(arr: *mut LinArray, len: u64) {
    if len > (*arr).cap {
        set_capacity(arr, len as usize);
    }
}

/// Give back what `lin_array_reserve_filtered` reserved when less than half of it was used.
#[no_mangle]
pub unsafe extern "C" fn lin_array_trim_filtered(arr: *mut LinArray) {
    let len = (*arr).len;
    if len < (*arr).cap / 2 {
        set_capacity(arr, (len as usize).max(4));
    }
}

/// Cut a list nothing else holds down to `start..end` (clamped by the caller). Elements cut from the
/// front are skipped, not moved over: the rest move back only once at least as many slots are free as
/// elements remain, so a drain moves each element once at most. A buffer left more than three quarters
/// empty is shrunk to twice what it holds, so a push after a cut does not have to grow it at once and
/// a short list does not keep a long one's memory.
unsafe fn cut_unshared(arr: *mut LinArray, start: usize, end: usize) {
    let (len, count) = ((*arr).len as usize, end - start);
    release_elements(arr, 0, start);
    release_elements(arr, end, len - end);
    let (size, align) = element_size_align(arr);
    (*arr).len = count as u64;
    let total = (*arr).cap as usize + (*arr).front as usize / size;
    let shrink = total > 16 && count < total / 4;
    skip_front(arr, start, size, shrink);
    if shrink {
        let new_cap = (count * 2).max(4);
        let layout = Layout::from_size_align_unchecked(size * total, align);
        let shrunk = realloc((*arr).data as *mut u8, layout, size * new_cap);
        if shrunk.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        (*arr).data = shrunk as *mut LinArrayElem;
        (*arr).cap = new_cap as u64;
    }
}

/// Start `arr` `start` slots further on, past elements already released; `len` already counts only
/// those that remain. They move back over the free bytes in front when `shrink` asks for it, or once
/// as many slots are free as elements remain.
#[inline(always)]
unsafe fn skip_front(arr: *mut LinArray, start: usize, size: usize, shrink: bool) {
    let mut skipped_bytes = (*arr).front as usize;
    if start != 0 {
        (*arr).data = ((*arr).data as *mut u8).add(start * size) as *mut LinArrayElem;
        (*arr).cap -= start as u64;
        skipped_bytes += start * size;
    }
    let (skipped, count) = (skipped_bytes / size, (*arr).len as usize);
    let too_far = u32::try_from(skipped_bytes).is_err();
    if too_far || (skipped != 0 && (shrink || count == 0 || (skipped >= count && skipped >= 16))) {
        rebase_by(arr, skipped_bytes);
    } else {
        (*arr).front = skipped_bytes as u32;
    }
}

/// Position `idx` of a list of `len` elements, counted from the end when negative.
#[inline]
fn from_end(idx: i64, len: i64) -> i64 {
    if idx < 0 { idx.saturating_add(len) } else { idx }
}

/// Remove the element at `idx` of `arr` (from the end when negative), releasing the list's reference
/// to it and moving the later elements down one. Nothing happens when `idx` is out of range. The
/// capacity is kept.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_list_remove_at(arr: *mut LinArray, idx: i64) {
    if let Some(at) = removable(arr, idx) {
        release_elements(arr, at, 1);
        close_gap(arr, at);
    }
}

/// `at(arr, idx)` then [`lin_list_remove_at`]. A tagged slot's reference moves to the returned box.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_list_take(arr: *mut LinArray, idx: i64) -> *mut u8 {
    if !arr.is_null() && (*arr).elem_tag == 0xFF {
        let Some(at) = removable(arr, idx) else {
            return crate::tagged::alloc_tagged(crate::tagged::TAG_NULL, 0);
        };
        let slot = &*((*arr).data.add(at) as *const crate::tagged::TaggedVal);
        let item = crate::tagged::alloc_tagged(slot.tag, slot.payload);
        close_gap(arr, at);
        return item;
    }
    let item = crate::elem_read::lin_array_at(arr, idx);
    lin_list_remove_at(arr, idx);
    item
}

/// The position `idx` removes from `arr`, or `None` outside the list; faults on a list that cannot
/// be shortened.
unsafe fn removable(arr: *mut LinArray, idx: i64) -> Option<usize> {
    if arr.is_null() {
        return None;
    }
    if (*arr)._pad3[2] == FIXED_LENGTH {
        crate::fault::runtime_fault("Runtime error: cannot shorten a tuple: its length is fixed. Store it under a list type (`val list: T[] = t`) to get a list of its own")
    }
    if (*arr)._pad3[2] != 0 {
        crate::view::fault_read_only(arr);
    }
    let len = (*arr).len as i64;
    let at = from_end(idx, len);
    (at >= 0 && at < len).then_some(at as usize)
}

/// Close the slot at `at`, whose element the caller has dealt with.
unsafe fn close_gap(arr: *mut LinArray, at: usize) {
    let rest = (*arr).len as usize - 1;
    (*arr).len = rest as u64;
    if at == rest {
        return;
    }
    let (size, _) = element_size_align(arr);
    if at == 0 {
        skip_front(arr, 1, size, false);
    } else {
        let slot = ((*arr).data as *mut u8).add(at * size);
        std::ptr::copy(slot.add(size), slot, (rest - at) * size);
    }
}

/// The position an element inserted before `idx` of `arr` takes, from `0` to its length; faults
/// outside that, as an indexed write does.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_list_insert_index(arr: *mut LinArray, idx: i64) -> i64 {
    let len = (*arr).len as i64;
    let at = from_end(idx, len);
    if at < 0 || at > len {
        lin_flat_array_oob(arr, idx);
    }
    at
}

/// Append `src[start..end]` to `dst` in one go, growing it once, with the capacity pushes would leave.
/// False where nothing was done: the caller then pushes one element at a time, which raises any fault
/// and converts any element. That is so unless both lists store the same kind of element, `dst` is an
/// ordinary writable list and the range lies within `src`.
#[no_mangle]
pub unsafe extern "C" fn lin_list_append_range(dst: *mut LinArray, src: *const LinArray, start: i64, end: i64) -> bool {
    if dst.is_null() || src.is_null() || start < 0 || end <= start || end as u64 > (*src).len {
        return false;
    }
    let tag = (*dst).elem_tag;
    if tag != (*src).elem_tag
        || (*dst)._pad3 != [0; 3]
        || (*dst).refcount >= crate::string::IMMORTAL_RC
        || (*src)._pad3[2] & LIST_VIEW != 0
    {
        return false;
    }
    let (start, count) = (start as usize, (end - start) as usize);
    match tag {
        0xFF => {
            // Only strings are read from a tagged slot and pushed back as they are. A map or a record
            // of other fields may be converted by the read, and an empty slot is filled by it.
            let slots = std::slice::from_raw_parts((*src).data.add(start) as *const crate::tagged::TaggedVal, count);
            if needs_conforming(dst)
                || (*dst).elem_drop != (*src).elem_drop
                || slots.iter().any(|slot| slot.tag != crate::tagged::TAG_STR || slot.payload == 0)
                || !reserve_more(dst, count)
            {
                return false;
            }
            append_tagged_slots(dst, (*src).data.add(start), count);
        }
        SEALED_PTR_ARRAY_TAG => {
            if !crate::sealed::named_desc_same((*dst).elem_named_desc, (*src).elem_named_desc)
                || (*dst).elem_drop != (*src).elem_drop
            {
                return false;
            }
            // An empty slot is filled by the read which finds it, so it takes the loop.
            let records = std::slice::from_raw_parts(((*src).data as *const *mut u8).add(start), count);
            if records.iter().any(|record| record.is_null()) || !reserve_more(dst, count) {
                return false;
            }
            let from = ((*src).data as *const *mut u8).add(start);
            let to = ((*dst).data as *mut *mut u8).add((*dst).len as usize);
            crate::memory::retain_run(from, to, count);
            (*dst).len += count as u64;
        }
        SEALED_ARRAY_TAG => return false,
        _ => {
            if !reserve_more(dst, count) {
                return false;
            }
            let size = flat_elem_size_align(tag).0;
            std::ptr::copy_nonoverlapping(
                ((*src).data as *const u8).add(start * size),
                ((*dst).data as *mut u8).add((*dst).len as usize * size),
                count * size,
            );
            (*dst).len += count as u64;
        }
    }
    true
}

/// Fill the new record list `dst` with the records of `a` then `b`, taking a reference to each and
/// copying none. False where nothing was done: unless both lists are empty or hold pointers to records
/// of exactly the type of `dst`, the caller concatenates and converts them.
#[no_mangle]
pub unsafe extern "C" fn lin_record_list_concat(dst: *mut LinArray, a: *const LinArray, b: *const LinArray) -> bool {
    if dst.is_null() || (*dst).elem_tag != SEALED_PTR_ARRAY_TAG || (*dst).len != 0 || a.is_null() || b.is_null() {
        return false;
    }
    let of_one_type = |src: *const LinArray| {
        if (*src).len == 0 {
            return true;
        }
        if (*src).elem_tag != SEALED_PTR_ARRAY_TAG {
            return false;
        }
        let records = std::slice::from_raw_parts((*src).data as *const *const u8, (*src).len as usize);
        records.iter().all(|&record| {
            !record.is_null() && crate::sealed::named_desc_same(*(record.add(16) as *const *const u8), (*dst).elem_named_desc)
        })
    };
    let total = ((*a).len + (*b).len) as usize;
    if !of_one_type(a) || !of_one_type(b) {
        return false;
    }
    if total > (*dst).cap as usize {
        set_capacity(dst, total);
        if total > (*dst).cap as usize {
            return false;
        }
    }
    for src in [a, b] {
        let len = (*src).len as usize;
        if len > 0 {
            let to = ((*dst).data as *mut *mut u8).add((*dst).len as usize);
            crate::memory::retain_run((*src).data as *const *mut u8, to, len);
            (*dst).len += len as u64;
        }
    }
    true
}

/// Make room for `count` more elements, doubling as pushes do. False where there is no memory for it.
unsafe fn reserve_more(arr: *mut LinArray, count: usize) -> bool {
    let needed = (*arr).len as usize + count;
    if needed <= (*arr).cap as usize {
        return true;
    }
    rebase(arr);
    let mut cap = ((*arr).cap as usize).max(4);
    while cap < needed {
        cap *= 2;
    }
    if cap > (*arr).cap as usize {
        let tag = (*arr).elem_tag;
        if tag == 0xFF {
            let layout = array_elem_layout((*arr).cap);
            (*arr).data = realloc((*arr).data as *mut u8, layout, array_elem_layout(cap as u64).size()) as *mut LinArrayElem;
            (*arr).cap = cap as u64;
        } else {
            set_capacity(arr, cap);
        }
    }
    needed <= (*arr).cap as usize
}

/// `a[i]` and `a[j]` exchange their slots, whatever the list holds: no reference count changes. The
/// compiled code has checked both indices.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_list_swap(arr: *mut LinArray, i: i64, j: i64) {
    if arr.is_null() {
        return;
    }
    refuse_write(arr);
    let len = (*arr).len;
    if i as u64 >= len {
        lin_flat_array_oob(arr, i);
    }
    if j as u64 >= len {
        lin_flat_array_oob(arr, j);
    }
    if i == j {
        return;
    }
    let (size, _) = element_size_align(arr);
    let data = (*arr).data as *mut u8;
    let (a, b) = (data.add(i as usize * size), data.add(j as usize * size));
    match size {
        1 => std::ptr::swap(a, b),
        2 => std::ptr::swap(a as *mut u16, b as *mut u16),
        4 => std::ptr::swap(a as *mut u32, b as *mut u32),
        8 => std::ptr::swap(a as *mut u64, b as *mut u64),
        16 => std::ptr::swap(a as *mut [u64; 2], b as *mut [u64; 2]),
        _ => std::ptr::swap_nonoverlapping(a, b, size),
    }
}

/// Move the last element of `arr`, just pushed, to position `at`, moving those from there up one.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_list_move_last(arr: *mut LinArray, at: i64) {
    if arr.is_null() || at < 0 || at + 1 >= (*arr).len as i64 {
        return;
    }
    let (at, len) = (at as usize, (*arr).len as usize);
    let (size, _) = element_size_align(arr);
    let data = (*arr).data as *mut u8;
    if at == 0 && (*arr).front as usize >= size {
        let start = data.sub(size);
        std::ptr::copy_nonoverlapping(data.add((len - 1) * size), start, size);
        (*arr).data = start as *mut LinArrayElem;
        (*arr).front -= size as u32;
        (*arr).cap += 1;
    } else {
        match size {
            1 => insert_last::<u8>(data, at, len),
            2 => insert_last::<u16>(data, at, len),
            4 => insert_last::<u32>(data, at, len),
            8 => insert_last::<u64>(data, at, len),
            16 => insert_last::<[u64; 2]>(data, at, len),
            _ => std::slice::from_raw_parts_mut(data.add(at * size), (len - at) * size).rotate_right(size),
        }
    }
}

/// Move the last `count` elements of `arr` to its front, keeping their order.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_list_rotate_front(arr: *mut LinArray, count: i64) {
    for _ in 0..count {
        lin_list_move_last(arr, 0);
    }
}

/// Move slot `len - 1` of the slots at `data` to `at`, shifting those from there up one.
#[inline(always)]
unsafe fn insert_last<T>(data: *mut u8, at: usize, len: usize) {
    let slots = data as *mut T;
    let item = slots.add(len - 1).read();
    std::ptr::copy(slots.add(at), slots.add(at + 1), len - 1 - at);
    slots.add(at).write(item);
}

/// `take`, `drop` or `slice` (`kind`, as [`range_bounds`] numbers them) of `arr`: `arr` itself, cut
/// down and with one more reference, when the only references to it are the `expected` ones the
/// caller is about to give up (and `slot`, when given, still holds it); otherwise the copy
/// [`lin_list_copy`] makes.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_list_range(
    arr: *mut LinArray,
    kind: u8,
    n: i64,
    m: i64,
    want_tag: u8,
    expected: u32,
    slot: *const *mut LinArray,
) -> *mut LinArray {
    // A pop: a list the caller holds alone loses its last element, and nothing moves or reallocates.
    if !arr.is_null() {
        let len = (*arr).len as i64;
        let end = match kind {
            1 => n,
            3 if n == 0 => if m < 0 { len.saturating_add(m) } else { m },
            _ => -1,
        };
        if end >= 0
            && end == len - 1
            && unshared(arr, expected, slot)
            && (want_tag == 0xFF || (*arr).elem_tag == want_tag)
            && ((*arr).cap <= 16 || end as u64 >= (*arr).cap / 4)
        {
            let tag = (*arr).elem_tag;
            let tagged = tag == 0xFF && (*arr).elem_drop.is_null();
            if tagged || !matches!(tag, 0xFF | SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG) {
                (*arr).len = end as u64;
                if tagged {
                    lin_array_release_elem((*arr).data.add(end as usize));
                }
                return taken(arr, expected);
            }
        }
    }
    list_range_general(arr, kind, n, m, want_tag, expected, slot)
}

/// [`lin_list_range`] for every other cut.
#[inline(never)]
unsafe fn list_range_general(
    arr: *mut LinArray,
    kind: u8,
    n: i64,
    m: i64,
    want_tag: u8,
    expected: u32,
    slot: *const *mut LinArray,
) -> *mut LinArray {
    let len = if arr.is_null() { 0 } else { (*arr).len as i64 };
    let (start, end) = range_bounds(kind, len, n, m);
    let start = start.max(0).min(len);
    let end = end.max(start).min(len);
    if unshared(arr, expected, slot) && (want_tag == 0xFF || (*arr).elem_tag == want_tag) {
        cut_unshared(arr, start as usize, end as usize);
        return taken(arr, expected);
    }
    lin_list_copy(arr, start, end, want_tag)
}

/// Release the heap payload one tagged slot owns (scalars and other non-heap tags own nothing).
#[inline]
unsafe fn release_tagged_elem(elem: *const LinArrayElem) {
    let payload = (*elem).payload;
    match (*elem).tag {
        crate::tagged::TAG_STR => {
            crate::string::lin_string_release(payload as *mut crate::string::LinString);
        }
        crate::tagged::TAG_ARRAY => {
            lin_array_release(payload as *mut LinArray);
        }
        crate::tagged::TAG_MAP => {
            crate::map::lin_map_release(payload as *mut crate::map::LinMap);
        }
        crate::tagged::TAG_RECORD => {
            crate::sealed::lin_sealed_release_self(payload as *mut u8);
        }
        crate::tagged::TAG_SUMNODE => {
            crate::sumnode::lin_sumnode_release_self(payload as *mut u8);
        }
        crate::tagged::TAG_FUNCTION => {
            crate::memory::lin_closure_release(payload as *mut u8);
        }
        crate::tagged::TAG_PROMISE => {
            crate::async_rt::lin_promise_release(payload as *const u8);
        }
        crate::tagged::TAG_SHARED => {
            crate::shared::lin_shared_release_box(payload as *const u8);
        }
        crate::tagged::TAG_STREAM => {
            crate::stream::lin_stream_release_box(payload as *const u8);
        }
        crate::tagged::TAG_HANDLE => crate::async_rt::handle_release(payload as *const u8),
        crate::tagged::TAG_BIGNUM => crate::bignum::lin_bignum_release_box(payload as *const u8),
        crate::tagged::TAG_DECIMAL => crate::decimal::lin_decimal_release_box(payload as *const u8),
        crate::tagged::TAG_TAR_ENTRY => crate::stream::lin_tar_entry_release_box(payload as *const u8),
        _ => {} // scalars and other non-heap tags: no payload to release
    }
}

/// Out-of-line `release_tagged_elem` for generated element-drop loops.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_release_elem(elem: *const LinArrayElem) {
    release_tagged_elem(elem);
}

/// The refcount-hit-zero half of `lin_array_release`, kept out of line so the common
/// "decrement, still shared" path above is a prologue-free leaf (the combined function pushed and
/// popped all six callee-saved registers on every call, ~36 instructions for a one-instruction job).
#[inline(never)]
unsafe fn lin_array_drop(arr: *mut LinArray) {
    // A list of packed numbers holds nothing to release in turn.
    if matches!((*arr).elem_tag, 0xFF | SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG) {
        crate::deep::release(crate::deep::Release::Array(arr));
    } else {
        drop_array(arr);
    }
}

/// Whether `arr` is a list of records that have no heap field.
#[inline(always)]
pub(crate) unsafe fn elements_are_flat_records(arr: *const LinArray) -> bool {
    matches!((*arr).elem_tag, SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG) && (*arr).elem_desc.is_null() && (*arr)._pad3[2] & LIST_VIEW == 0
}

#[inline(always)]
pub(crate) unsafe fn drop_array(arr: *mut LinArray) {
    if (*arr)._pad3[2] & LIST_VIEW != 0 {
        lin_array_release((*(arr as *mut ListView)).source);
        return;
    }
    release_elements(arr, 0, (*arr).len as usize);
    lin_array_free(arr);
}

// -------------------------------------------------------------------------
// Sealed-record arrays (sealed-records Stage 3): contiguous, unboxed elements.
// -------------------------------------------------------------------------
//
// A `MyType[]` where `MyType` is a sealed record is laid out as a LinArray with
// `elem_tag == SEALED_ARRAY_TAG (0xFE)` whose `data` buffer holds inline HEADER-LESS sealed-record
// payloads of `elem_stride` bytes each, 8-byte aligned. There is NO per-element refcount/size/desc
// header — the ARRAY owns its elements; the stride + descriptor live in the array header
// (`elem_stride`/`elem_desc`). Field offsets WITHIN an element are the standalone sealed offsets
// MINUS `SEALED_HEADER` (codegen handles that shift). Heap FIELDS inside each element (Stage 3b)
// are still individually refcounted; on array drop `release_sealed_array_elems` releases them per
// the descriptor (a scalar-only record has a NULL descriptor → drop is a single free).

unsafe fn sealed_array_data_layout(stride: u64, cap: u64) -> Layout {
    Layout::from_size_align_unchecked((stride.max(1) * cap) as usize, 8)
}

/// Allocate an empty (len 0) sealed-record array with the given per-element `stride` and field
/// `desc` (NULL for a scalar-only record). `initial_cap` is the element capacity.
#[no_mangle]
pub unsafe extern "C" fn lin_sealed_array_alloc(initial_cap: u64, stride: u64, desc: *const u8, named_desc: *const u8) -> *mut LinArray {
    let cap = initial_cap.max(4);
    let ptr = alloc_header();
    (*ptr).refcount = 1;
    (*ptr).elem_tag = SEALED_ARRAY_TAG;
    (*ptr)._pad3 = [0; 3];
    (*ptr).len = 0;
    (*ptr).cap = cap;
    (*ptr).data = alloc(sealed_array_data_layout(stride, cap)) as *mut LinArrayElem;
    (*ptr).elem_stride = stride as u32;
    (*ptr).elem_desc = desc;
    (*ptr).elem_named_desc = named_desc;
    ptr
}

/// The fault of an index `idx` outside a list of length `len`, read at `loc`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_index_fault(idx: i64, len: i64, loc: *const crate::string::LinString) {
    crate::fault::runtime_fault_at(loc, &format!("Runtime error: array index {} out of bounds (len {})", idx, len));
}

/// Return a pointer to element `i`'s inline payload (`data + i*stride`). A negative
/// index is out of bounds (spec §7.1); OOB is a runtime fault. This is an INTERIOR borrowed pointer into
/// the array buffer — the codegen field-read path GEPs into it directly.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sealed_array_elem_ptr(arr: *const LinArray, idx: i64) -> *mut u8 {
    let len = (*arr).len as i64;
    if idx < 0 || idx >= len {
        crate::fault::runtime_fault(&format!("Runtime error: array index {} out of bounds (len {})", idx, len));
    }
    ((*arr).data as *mut u8).add((idx as u64 * (*arr).elem_stride as u64) as usize)
}

/// Reserve room for one more element and return a pointer to the (uninitialised) new slot, bumping
/// `len`. Codegen then byte-copies the element payload into it. Grows by doubling, mirroring the
/// flat families.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sealed_array_push_slot(arr: *mut LinArray) -> *mut u8 {
    let len = (*arr).len;
    let cap = (*arr).cap;
    let stride = (*arr).elem_stride as u64;
    if len == cap && !reclaim_front(arr) {
        let cap = (*arr).cap;
        refuse_copy(arr);
        let new_cap = cap * 2;
        let old_layout = sealed_array_data_layout(stride, cap);
        (*arr).data = realloc((*arr).data as *mut u8, old_layout, (stride.max(1) * new_cap) as usize) as *mut LinArrayElem;
        (*arr).cap = new_cap;
    }
    (*arr).len = len + 1;
    ((*arr).data as *mut u8).add((len * stride) as usize)
}

/// Push an element by COPYING `stride` bytes from `src` (a borrowed sealed-record struct's field
/// payload, i.e. `src + SEALED_HEADER`) into a fresh slot. For a record with heap fields the caller
/// must have already arranged the per-field ownership transfer/retain into `src`'s payload; this is
/// a verbatim byte copy of the payload (the heap pointers move into the array slot).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sealed_array_push(arr: *mut LinArray, src: *const u8) {
    let slot = lin_sealed_array_push_slot(arr);
    std::ptr::copy_nonoverlapping(src, slot, (*arr).elem_stride as usize);
    #[cfg(feature = "shared-rc")]
    seal_packed_slot_if_immortal(arr, slot);
}

/// Push an element by copying `stride` bytes from a STANDALONE sealed struct `obj` (skipping its
/// 16-byte header). Used by the `MyType[]` literal/push paths where the element value is produced as
/// a normal sealed struct pointer.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sealed_array_push_struct(arr: *mut LinArray, obj: *const u8) {
    if obj.is_null() { return; }
    let slot = lin_sealed_array_push_slot(arr);
    std::ptr::copy_nonoverlapping(obj.add(crate::sealed::SEALED_HEADER), slot, (*arr).elem_stride as usize);
    #[cfg(feature = "shared-rc")]
    seal_packed_slot_if_immortal(arr, slot);
}

/// Push an element by copying its payload AND retaining each heap field per the descriptor, leaving
/// `obj` (a borrowed standalone sealed struct) unchanged. This is the BORROWED-source push used by
/// `[a, b]` literals / `push(arr, x)` where `x` stays owned by its caller. For a scalar-only record
/// (NULL descriptor) it is identical to `lin_sealed_array_push_struct`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sealed_array_push_struct_retaining(arr: *mut LinArray, obj: *const u8) {
    if obj.is_null() { return; }
    let stride = (*arr).elem_stride as u64;
    let desc = (*arr).elem_desc;
    let slot = lin_sealed_array_push_slot(arr);
    std::ptr::copy_nonoverlapping(obj.add(crate::sealed::SEALED_HEADER), slot, stride as usize);
    // Immortal early-out: if the source struct is frozen (IMMORTAL_RC), frozen() guarantees all
    // descendants are also immortal, so every per-field retain would be a no-op. Skip the walk.
    if crate::string::rc_not_frozen(crate::string::rc_peek(obj as *const u32)) {
        crate::sealed::retain_sealed_payload_fields(slot, desc);
    }
    #[cfg(feature = "shared-rc")]
    seal_packed_slot_if_immortal(arr, slot);
}

/// `arr[idx] = record`: overwrite element `idx`'s payload with `stride` bytes from standalone sealed
/// struct `obj` (skipping its header). For a record with heap fields the OLD element's heap fields
/// are released first and the NEW ones retained (Stage 3b); a scalar-only record (NULL desc) is a
/// straight overwrite. A negative index is out of bounds (a fault); an index past the end is a
/// silent no-op. `obj` stays owned by its caller (borrowed source: retains the copied heap fields).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sealed_array_set(arr: *mut LinArray, idx: i64, obj: *const u8) {
    if arr.is_null() || obj.is_null() { return; }
    refuse_write(arr);
    let len = (*arr).len as i64;
    let actual = write_index(arr, idx);
    if actual >= len { lin_flat_array_oob(arr, idx) }
    let stride = (*arr).elem_stride as u64;
    let desc = (*arr).elem_desc;
    let slot = ((*arr).data as *mut u8).add((actual as u64 * stride) as usize);
    // Release the OLD element's heap fields before overwriting (no-op for a scalar-only record).
    crate::sealed::release_payload_fields_pub(slot, desc);
    std::ptr::copy_nonoverlapping(obj.add(crate::sealed::SEALED_HEADER), slot, stride as usize);
    // Immortal early-out: if the source struct is frozen, all its heap-field payloads are also
    // immortal (frozen() is deep), so every per-field retain would be a no-op. Skip the walk.
    if crate::string::rc_not_frozen(crate::string::rc_peek(obj as *const u32)) {
        crate::sealed::retain_sealed_payload_fields(slot, desc);
    }
    #[cfg(feature = "shared-rc")]
    seal_packed_slot_if_immortal(arr, slot);
}

// -------------------------------------------------------------------------
// Pointer-backed sealed-record arrays (Stage 1 representation): 8-byte struct pointers.
// -------------------------------------------------------------------------
//
// A `SEALED_PTR_ARRAY_TAG (0xFD)` array's `data` buffer holds 8-byte pointers to fully-headed
// sealed-record structs (`lin_sealed_alloc`'d, 16-byte header + fields). The array RETAINS each
// struct on push (rc+1), so push(arr, t); t["x"] = 5 IS visible through arr[i]["x"]. The named
// descriptor (`elem_named_desc`) stays on the array for dynamic dispatch (materialize, toString, eq).
// Field access in codegen: load the struct pointer from `data + idx*8`, then GEP `ptr + field_off`
// using the full struct-relative field offset (including SEALED_HEADER) — no subtraction needed.

/// Make the new list `arr` a read-only copy. It is left full, so that no push reaches it without
/// passing the growth path, which refuses; the allocator frees it by address alone.
pub(crate) unsafe fn seal_copy(arr: *mut LinArray) {
    rebase(arr);
    (*arr)._pad3[2] = 1;
    (*arr).cap = (*arr).len;
}

/// The `_pad3[2]` bit set, with the read-only bit, on every list `frozen()` has sealed.
pub(crate) const FROZEN_LIST: u8 = 8;

/// Make `arr` refuse every write: the read-only bit the writers test, and no spare capacity, so that
/// a push takes the growth path, which refuses. Elements another thread may be reading (`visible`)
/// stay where they are; `front` only matters to a reallocation, which such a list never has.
pub(crate) unsafe fn freeze_header(arr: *mut LinArray, visible: bool) {
    if visible {
        (*arr).front = 0;
    } else {
        rebase(arr);
    }
    (*arr)._pad3[2] |= 1 | FROZEN_LIST;
    (*arr).cap = (*arr).len;
}

/// Mark the record boxed in `value`, just copied out of the inline list `arr`, frozen if `arr` is.
unsafe fn mark_element_of_frozen(arr: *const LinArray, value: *mut crate::tagged::TaggedVal) {
    if (*arr)._pad3[2] & FROZEN_LIST != 0 {
        *((*value).payload as *mut u32).add(1) |= crate::sealed::READ_ONLY_BIT | crate::sealed::FROZEN_BIT;
    }
}

/// Fault a write by index or a removal on a read-only list.
#[inline(always)]
unsafe fn refuse_write(arr: *const LinArray) {
    if (*arr)._pad3[2] & !FIXED_LENGTH != 0 {
        crate::view::fault_read_only(arr);
    }
}

/// The `_pad3[2]` bit of a tuple's list: its elements may be written, its length may not change.
pub(crate) const FIXED_LENGTH: u8 = 4;

/// Give the new list `arr` the fixed length of a tuple. Like a read-only copy it is left full.
pub(crate) unsafe fn fix_length(arr: *mut LinArray) {
    rebase(arr);
    (*arr)._pad3[2] |= FIXED_LENGTH;
    (*arr).cap = (*arr).len;
}

/// [`fix_length`] for the list a call makes of a tuple.
#[no_mangle]
pub unsafe extern "C" fn lin_array_fix_length(arr: *mut LinArray) {
    if !arr.is_null() {
        fix_length(arr);
    }
}

/// Refuse to grow a read-only copy or a tuple.
#[inline]
unsafe fn refuse_copy(arr: *const LinArray) {
    if (*arr)._pad3[2] != 0 {
        fault_growth(arr);
    }
}

#[cold]
unsafe fn fault_growth(arr: *const LinArray) -> ! {
    if (*arr)._pad3[2] == FIXED_LENGTH {
        crate::fault::runtime_fault("Runtime error: cannot grow a tuple: its length is fixed. Store it under a list type (`val list: T[] = t`) to get a list of its own")
    }
    crate::view::fault_read_only(arr)
}

/// Make the pointer array `arr` a read-only copy: it faults on a push, as on any other write.
pub(crate) unsafe fn seal_read_only_copy(arr: *mut LinArray) {
    rebase(arr);
    let len = (*arr).len;
    (*arr).data = realloc((*arr).data as *mut u8, ptr_array_data_layout((*arr).cap), ptr_array_data_layout(len).size()) as *mut LinArrayElem;
    (*arr).cap = len;
    (*arr)._pad3[2] = 1;
}

unsafe fn ptr_array_data_layout(cap: u64) -> Layout {
    Layout::from_size_align_unchecked((8 * cap.max(1)) as usize, 8)
}

/// Allocate an empty pointer-backed sealed-record array. Each slot is 8 bytes (a struct pointer).
/// `initial_cap` is the element capacity; `named_desc` drives dynamic materialize/toString/eq.
/// `elem_desc` is derived from `named_desc` (heap-only
/// field descriptor for the set/push-from-boxed path; NULL for scalar-only types).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sealed_ptr_array_alloc(initial_cap: u64, named_desc: *const u8) -> *mut LinArray {
    lin_sealed_ptr_array_alloc_with(initial_cap, named_desc, crate::sealed::build_heap_desc_from_named_desc(named_desc))
}

/// `lin_sealed_ptr_array_alloc` with a statically emitted heap descriptor (NULL for a scalar-only
/// record), so no per-call derivation from `named_desc` is needed.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sealed_ptr_array_alloc_d(initial_cap: u64, named_desc: *const u8, heap_desc: *const u8, elem_drop: *const u8) -> *mut LinArray {
    let arr = lin_sealed_ptr_array_alloc_with(initial_cap, named_desc, heap_desc);
    (*arr).elem_drop = elem_drop;
    arr
}

/// Cold fault for an element that cannot be converted into a record array while a sealed record
/// array is rebuilt from a tagged `AnyVal[]` (e.g. the result of `arrayAllocate`). Releases the
/// element box and the partly built output first so an unwinding async boundary leaks nothing.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sealed_array_elem_fault(out: *mut LinArray, elem: *mut u8) {
    let name = if elem.is_null() {
        "Null"
    } else {
        let tag = (*(elem as *const crate::tagged::TaggedVal)).tag;
        let n = flat_set_value_name(tag);
        crate::tagged::lin_tagged_release(elem);
        n
    };
    lin_array_release(out);
    crate::fault::runtime_fault(&format!("Runtime error: cannot convert a {} element to a record array", name));
}

/// `lin_sealed_ptr_array_alloc` with the heap descriptor supplied by a caller that already has it
/// (a runtime-built `R[]` FFI result, PERFORMANCE.md § Runtime-built records), skipping the memoised derivation.
pub unsafe fn lin_sealed_ptr_array_alloc_with(initial_cap: u64, named_desc: *const u8, heap_desc: *const u8) -> *mut LinArray {
    check_length(initial_cap);
    if initial_cap > (isize::MAX as u64) / 8 {
        crate::fault::runtime_fault(&format!("Runtime error: record array capacity {} is too large", initial_cap));
    }
    let cap = initial_cap.max(4);
    let ptr = alloc_header();
    (*ptr).refcount = 1;
    (*ptr).elem_tag = SEALED_PTR_ARRAY_TAG;
    (*ptr)._pad3 = [0; 3];
    (*ptr).len = 0;
    (*ptr).cap = cap;
    let data_layout = ptr_array_data_layout(cap);
    let data = alloc(data_layout) as *mut LinArrayElem;
    if data.is_null() {
        std::alloc::handle_alloc_error(data_layout);
    }
    (*ptr).data = data;
    (*ptr).elem_desc = heap_desc;
    (*ptr).elem_named_desc = named_desc;
    (*ptr).elem_drop = std::ptr::null();
    ptr
}

/// Push a sealed struct pointer into a pointer-backed array, RETAINING the struct (+1 rc).
/// The caller keeps its own reference; the array gets an independent +1. Grows by doubling.
#[no_mangle]
#[inline(always)]
pub unsafe extern "C-unwind" fn lin_sealed_ptr_array_push(arr: *mut LinArray, sptr: *mut u8) {
    if sptr.is_null() { return; }
    #[cfg(feature = "shared-rc")]
    seal_shell_if_immortal(arr, sptr);
    let len = (*arr).len;
    let cap = (*arr).cap;
    if len == cap && !reclaim_front(arr) {
        let cap = (*arr).cap;
        // A read-only copy is made full, so that no push reaches it without passing here.
        if (*arr)._pad3[2] != 0 {
            fault_growth(arr);
        }
        let new_cap = cap * 2;
        let old_layout = ptr_array_data_layout(cap);
        (*arr).data = realloc((*arr).data as *mut u8, old_layout, (8 * new_cap) as usize) as *mut LinArrayElem;
        (*arr).cap = new_cap;
    }
    // Retain the struct (+1): the array is now an independent owner.
    crate::memory::lin_rc_retain(sptr as *mut u32);
    // Store the pointer in the slot.
    let slot = ((*arr).data as *mut *mut u8).add(len as usize);
    *slot = sptr;
    (*arr).len = len + 1;
}

/// [`lin_sealed_ptr_array_push`] for a struct pointer the caller hands over: the array takes the
/// caller's reference instead of retaining its own, so no retain and no release by the caller.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sealed_ptr_array_push_owned(arr: *mut LinArray, sptr: *mut u8) {
    if sptr.is_null() { return; }
    #[cfg(feature = "shared-rc")]
    seal_shell_if_immortal(arr, sptr);
    let len = (*arr).len;
    let cap = (*arr).cap;
    if len == cap && !reclaim_front(arr) {
        let cap = (*arr).cap;
        // A read-only copy is made full, so that no push reaches it without passing here.
        if (*arr)._pad3[2] != 0 {
            // The array owns the struct from the call, so a refused push drops it.
            crate::sealed::lin_sealed_release_self(sptr);
            fault_growth(arr);
        }
        let new_cap = cap * 2;
        let old_layout = ptr_array_data_layout(cap);
        (*arr).data = realloc((*arr).data as *mut u8, old_layout, (8 * new_cap) as usize) as *mut LinArrayElem;
        (*arr).cap = new_cap;
    }
    let slot = ((*arr).data as *mut *mut u8).add(len as usize);
    *slot = sptr;
    (*arr).len = len + 1;
}

/// A fresh empty 0xFD array of the given descriptors with room for `count` pointers. The
/// `lin_sealed_ptr_array_alloc_with` sanity cap applies to its initial capacity only, so a larger
/// real count grows the spine afterwards.
unsafe fn sealed_ptr_array_with_room(count: u64, named_desc: *const u8, heap_desc: *const u8) -> *mut LinArray {
    let out = lin_sealed_ptr_array_alloc_with(count.min(1_000_000), named_desc, heap_desc);
    if count > (*out).cap {
        (*out).data = realloc((*out).data as *mut u8, ptr_array_data_layout((*out).cap), (8 * count) as usize) as *mut LinArrayElem;
        (*out).cap = count;
    }
    out
}

/// Copy elements `[start, end)` of a pointer-backed (0xFD) record array into a fresh 0xFD array of
/// the same element descriptor: one spine allocation, a pointer `memcpy`, and one retain per record.
/// Records are reference types, so the copy shares the records.
unsafe fn sealed_ptr_array_copy_range(src: *const LinArray, start: u64, end: u64) -> *mut LinArray {
    let count = end - start;
    let out = sealed_ptr_array_with_room(count, (*src).elem_named_desc, (*src).elem_desc);
    (*out).elem_drop = (*src).elem_drop;
    let from = ((*src).data as *const *mut u8).add(start as usize);
    let to = (*out).data as *mut *mut u8;
    std::ptr::copy_nonoverlapping(from, to, count as usize);
    for i in 0..count as usize {
        crate::memory::lin_rc_retain(*to.add(i) as *mut u32);
    }
    (*out).len = count;
    out
}

/// Copy elements `[start, end)` of a packed (0xFE) record array into a fresh mutable 0xFD array,
/// materialising one standalone record per element.
unsafe fn sealed_packed_array_copy_range(src: *const LinArray, start: u64, end: u64) -> *mut LinArray {
    let out = sealed_ptr_array_with_room(end - start, (*src).elem_named_desc, crate::sealed::build_heap_desc_from_named_desc((*src).elem_named_desc));
    for i in start..end {
        let boxed = lin_array_get_tagged(src, i as i64);
        let rec = (*(boxed as *const crate::tagged::TaggedVal)).payload as *mut u8;
        lin_sealed_ptr_array_push(out, rec);
        crate::tagged::lin_tagged_release(boxed as *mut u8);
    }
    out
}

/// Re-view a tagged (0xFF) array whose elements are all `TAG_RECORD` boxes of the record type
/// `named_desc` as a pointer-backed (0xFD) array: one spine allocation, the record pointers copied
/// and retained, no per-element box or projection. Returns NULL when any element is not such a
/// record (a map, a null, another layout) so the caller falls back to the element-wise rebuild.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sealed_ptr_array_from_tagged_records(src: *const LinArray, named_desc: *const u8, heap_desc: *const u8) -> *mut LinArray {
    use crate::tagged::{TaggedVal, TAG_RECORD};
    if src.is_null() || (*src).elem_tag != 0xFF {
        return std::ptr::null_mut();
    }
    let len = (*src).len as usize;
    for i in 0..len {
        let tv = (*src).data.add(i) as *const TaggedVal;
        if (*tv).tag != TAG_RECORD {
            return std::ptr::null_mut();
        }
        let rec = (*tv).payload as *const u8;
        if rec.is_null() || !crate::sealed::named_desc_same(*(rec.add(16) as *const *const u8), named_desc) {
            return std::ptr::null_mut();
        }
    }
    let out = sealed_ptr_array_with_room(len as u64, named_desc, crate::sealed::build_heap_desc_from_named_desc(named_desc));
    let to = (*out).data as *mut *mut u8;
    for i in 0..len {
        let rec = (*((*src).data.add(i) as *const TaggedVal)).payload as *mut u8;
        crate::memory::lin_rc_retain(rec as *mut u32);
        *to.add(i) = rec;
    }
    (*out).len = len as u64;
    out
}

/// Get the sealed struct pointer at index `idx` (bounds-checked, positive-only).
/// Returns the RAW pointer BORROWED from the array slot — the caller must retain it if it outlives
/// any potential array mutation. Used by codegen static field-read paths (which GEP into the struct
/// inline, not outliving the array).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sealed_ptr_array_get_ptr(arr: *const LinArray, idx: i64) -> *mut u8 {
    let len = (*arr).len as i64;
    if idx < 0 || idx >= len {
        crate::fault::runtime_fault(&format!("Runtime error: array index {} out of bounds (len {})", idx, len));
    }
    let slot = ((*arr).data as *const *mut u8).add(idx as usize);
    *slot
}

/// The slot holding element `idx` of a pointer-backed record list that may be written, or null for
/// any other list or an index outside it.
#[no_mangle]
pub unsafe extern "C" fn lin_record_list_slot(arr: *const LinArray, idx: i64) -> *const *mut u8 {
    let writable = !arr.is_null() && (*arr).elem_tag == SEALED_PTR_ARRAY_TAG && (*arr)._pad3[2] & !FIXED_LENGTH == 0;
    if !writable || idx < 0 || idx >= (*arr).len as i64 {
        return std::ptr::null();
    }
    ((*arr).data as *const *mut u8).add(idx as usize)
}

/// Set element at index in a pointer-backed sealed-record array (0xFD). Releases the OLD struct
/// pointer and stores the new one (retaining it, since the array takes shared ownership). The
/// `new_sptr` must be a valid sealed-struct pointer; ownership is transferred to the slot (array
/// takes its own +1 via retain, so the caller's ref is NOT consumed — use with RETAINING semantics).
/// An out-of-bounds index is a runtime fault, as in `lin_sealed_ptr_array_get` (spec §6.1): silently
/// dropping the write turned a bad index (e.g. a result buffer allocated with capacity but `len` 0)
/// into a wrong answer. No-op if the array is null.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sealed_ptr_array_set(arr: *mut LinArray, idx: i64, new_sptr: *mut u8) {
    if arr.is_null() || new_sptr.is_null() { return; }
    refuse_write(arr);
    let len = (*arr).len as i64;
    let actual = write_index(arr, idx);
    if actual >= len { lin_flat_array_oob(arr, idx) }
    #[cfg(feature = "shared-rc")]
    seal_shell_if_immortal(arr, new_sptr);
    let slot = ((*arr).data as *mut *mut u8).add(actual as usize);
    let old_sptr = *slot;
    // Retain the new struct FIRST (in case old == new), then release the old one.
    // Sealed structs have a u32 refcount at offset 0 — the same as any RC object, so lin_rc_retain works.
    crate::memory::lin_rc_retain(new_sptr as *mut u32);
    if !old_sptr.is_null() {
        crate::sealed::lin_sealed_release_self(old_sptr);
    }
    *slot = new_sptr;
}

/// Convert a pointer-backed sealed-record array (0xFD) into a TAGGED `LinArray` (TAG_RECORD[]):
/// each struct pointer is boxed lazily as TAG_RECORD (retain + box) — no materialization.
/// Returns a fresh +1-owned tagged array. The source array is BORROWED (not consumed).
#[no_mangle]
pub unsafe extern "C" fn lin_sealed_ptr_array_to_tagged(arr: *const LinArray) -> *mut LinArray {
    crate::repr_verify::repr_note("lin_sealed_ptr_array_to_tagged");
    use crate::tagged::*;
    if arr.is_null() { return lin_array_alloc(4); }
    let len = (*arr).len;
    let out = lin_array_alloc(len.max(4));
    for i in 0..len {
        let sptr = *(((*arr).data as *const *mut u8).add(i as usize));
        let slot = (*out).data.add(i as usize);
        if sptr.is_null() {
            (*slot).tag = TAG_NULL;
            (*slot)._pad = [0; 7];
            (*slot).payload = 0;
        } else {
            // Retain (+1) so the slot owns an independent reference.
            crate::memory::lin_rc_retain(sptr as *mut u32);
            (*slot).tag = TAG_RECORD;
            (*slot)._pad = [0; 7];
            (*slot).payload = sptr as u64;
        }
        debug_assert!(
            (*slot).tag == TAG_RECORD || (*slot).tag == TAG_NULL,
            "record element must be TAG_RECORD, never TAG_MAP (PERFORMANCE.md § Records are never string-keyed maps)"
        );
    }
    (*out).len = len;
    out
}

/// Materialize a sealed-record array into a TAGGED `LinArray` (AnyVal `Object[]`): each inline element
/// becomes a boxed `LinMap` via the per-type codegen materializer. The `mat` thunk returns a fresh
/// +1 `*mut LinMap`, tagged TAG_MAP.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sealed_array_to_tagged(
    arr: *const LinArray,
    mat: extern "C-unwind" fn(*const u8) -> *mut u8,
) -> *mut LinArray {
    crate::repr_verify::repr_note("lin_sealed_array_to_tagged");
    use crate::tagged::*;
    if arr.is_null() { return lin_array_alloc(4); }
    let len = (*arr).len;
    let out = lin_array_alloc(len.max(4));
    let stride = (*arr).elem_stride as u64;
    for i in 0..len {
        let elem_ptr = ((*arr).data as *const u8).add((i * stride) as usize);
        let map = mat(elem_ptr); // fresh +1 LinMap*
        let slot = (*out).data.add(i as usize);
        (*slot).tag = TAG_MAP;
        (*slot)._pad = [0; 7];
        (*slot).payload = map as u64;
    }
    (*out).len = len;
    out
}

/// Convert a sealed-record array (0xFE inline OR 0xFD pointer-backed) into a TAGGED `LinArray`
/// (TAG_RECORD[]). Dispatches on `elem_tag` at runtime — safe to call on either representation.
/// Used by codegen's `sealed_array_to_tagged` for container-sourced arrays whose repr is unknown.
///
/// INVARIANT (PERFORMANCE.md § Records are never string-keyed maps): every element of the output array carries TAG_RECORD, never TAG_MAP.
#[no_mangle]
pub unsafe extern "C" fn lin_sealed_any_to_tagged(arr: *const LinArray) -> *mut LinArray {
    crate::repr_verify::repr_note("lin_sealed_any_to_tagged");
    if arr.is_null() { return lin_array_alloc(4); }
    match (*arr).elem_tag {
        SEALED_ARRAY_TAG => {
            // 0xFE inline: allocate a fresh standalone sealed struct per element (header + copied
            // payload + retained heap fields) and box as TAG_RECORD. Mirror lin_array_get_tagged's
            // SEALED_ARRAY_TAG arm (sealed_elem_payload_to_record_box) applied to each element.
            let len = (*arr).len;
            let out = lin_array_alloc(len.max(4));
            let named_desc = (*arr).elem_named_desc;
            let stride = (*arr).elem_stride as u64;
            for i in 0..len {
                let payload = ((*arr).data as *const u8).add((i * stride) as usize);
                let tv = crate::sealed::sealed_elem_payload_to_record_box(payload, named_desc, stride as u32);
                mark_element_of_frozen(arr, tv);
                let slot = (*out).data.add(i as usize);
                debug_assert!(
                    (*tv).tag == crate::tagged::TAG_RECORD || (*tv).tag == crate::tagged::TAG_NULL,
                    "record element must be TAG_RECORD, never TAG_MAP (PERFORMANCE.md § Records are never string-keyed maps)"
                );
                std::ptr::copy_nonoverlapping(tv as *const u8, slot as *mut u8, std::mem::size_of::<crate::tagged::TaggedVal>());
                // Free the box shell — the 16 bytes were copied into the slot; the inner ref
                // (the sealed-struct +1) now lives in the slot. lin_tagged_free_box is cached-box-safe.
                crate::tagged::lin_tagged_free_box(tv as *mut u8);
            }
            (*out).len = len;
            out
        }
        0xFF => {
            // Already a tagged array (e.g. the result of a filter/map/slice on a sealed array that
            // returned a 0xFF array). Retain and return it as-is — the caller expects a +1 owned
            // tagged LinArray* and the slots are already valid TaggedVal elements.
            crate::string::rc_inc!(arr as *mut u32);
            arr as *mut LinArray
        }
        _ => {
            // 0xFD pointer-backed (or unknown): delegate to existing function.
            lin_sealed_ptr_array_to_tagged(arr)
        }
    }
}

/// Take a +1 owned tagged array and return one the caller may rewrite element-wise: the array
/// itself when this is the only reference, otherwise a shallow copy (each element retained) with
/// the input reference released. An array shared with other holders, or immortal, is never mutated.
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_array_unshare(arr: *mut LinArray) -> *mut LinArray {
    if arr.is_null() || (*arr).elem_tag != 0xFF {
        return arr;
    }
    if (*arr).refcount == 1 {
        return arr;
    }
    let len = (*arr).len;
    let out = lin_array_alloc(len.max(4));
    for i in 0..len as usize {
        let src = (*arr).data.add(i);
        crate::tagged::retain_tagged_payload(&*(src as *const crate::tagged::TaggedVal));
        std::ptr::copy_nonoverlapping(src as *const u8, (*out).data.add(i) as *mut u8, std::mem::size_of::<crate::tagged::TaggedVal>());
    }
    (*out).len = len;
    lin_array_release(arr);
    out
}

/// Replace every packed-record element of an unshared tagged array with an open map of its fields.
/// Slots that hold the same record (`[o, o]`) share one map, so a write through any of them is
/// seen through all (records are reference types).
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_array_records_to_maps(arr: *mut LinArray) {
    use crate::tagged::{TaggedVal, TAG_MAP, TAG_RECORD};
    if arr.is_null() || (*arr).elem_tag != 0xFF {
        return;
    }
    let mut seen: std::collections::HashMap<u64, *mut crate::map::LinMap> = std::collections::HashMap::new();
    for i in 0..(*arr).len as usize {
        let slot = (*arr).data.add(i) as *mut TaggedVal;
        if (*slot).tag != TAG_RECORD {
            continue;
        }
        let rec = (*slot).payload;
        let map = match seen.get(&rec) {
            Some(&m) => m,
            None => {
                let m = crate::map::dynamic_to_map(slot);
                seen.insert(rec, m);
                m
            }
        };
        crate::map::lin_map_retain(map);
        crate::sealed::lin_sealed_release_self(rec as *mut u8);
        (*slot).tag = TAG_MAP;
        (*slot).payload = map as u64;
    }
    for (_, m) in seen {
        crate::map::lin_map_release(m);
    }
}

/// A store into an immortal array (a module global's container) immortalises the stored value.
#[cfg(feature = "shared-rc")]
#[inline]
unsafe fn store_tagged_into_immortal(arr: *const LinArray, tagged: *const crate::tagged::TaggedVal) {
    if !arr.is_null() && (*arr).refcount >= crate::string::IMMORTAL_RC && !tagged.is_null() && !packs_records(arr) {
        crate::frozen::immortalize_stored((*tagged).tag, (*tagged).payload);
    }
}

#[cfg(feature = "shared-rc")]
#[inline]
fn is_heap_tag(tag: u8) -> bool {
    use crate::tagged::*;
    matches!(tag, TAG_STR | TAG_ARRAY | TAG_MAP | TAG_RECORD | TAG_SUMNODE | TAG_FUNCTION)
}

/// A record array that copies its elements into packed slots or fresh shells: the stored record is
/// sealed after packing, never itself.
#[cfg(feature = "shared-rc")]
#[inline]
unsafe fn packs_records(arr: *const LinArray) -> bool {
    (*arr).elem_tag == SEALED_ARRAY_TAG || (*arr).elem_tag == SEALED_PTR_ARRAY_TAG
}

/// A record shell stored into an immortal pointer-backed array is sealed with it.
#[cfg(feature = "shared-rc")]
#[inline]
unsafe fn seal_shell_if_immortal(arr: *const LinArray, sptr: *mut u8) {
    if (*arr).refcount >= crate::string::IMMORTAL_RC {
        crate::frozen::immortalize_stored(crate::tagged::TAG_RECORD, sptr as u64);
    }
}

/// A packed record written into an immortal 0xFE array has its heap fields sealed.
#[cfg(feature = "shared-rc")]
#[inline]
unsafe fn seal_packed_slot_if_immortal(arr: *const LinArray, slot: *mut u8) {
    if (*arr).refcount >= crate::string::IMMORTAL_RC {
        crate::frozen::immortalize_stored_payload(slot, (*arr).elem_desc);
    }
}

struct ReleasePayloadOnUnwind(crate::tagged::TaggedVal);

impl Drop for ReleasePayloadOnUnwind {
    fn drop(&mut self) {
        unsafe { crate::tagged::release_tagged_payload_pub(&self.0) }
    }
}

/// Whether `arr` is a module global's container, whose stored values are immortalised.
#[inline]
unsafe fn is_immortal(_arr: *const LinArray) -> bool {
    #[cfg(feature = "shared-rc")]
    return (*_arr).refcount >= crate::string::IMMORTAL_RC;
    #[cfg(not(feature = "shared-rc"))]
    false
}

/// Whether a store into `arr` has a shape or a record layout to check the value against.
#[inline]
unsafe fn needs_conforming(arr: *const LinArray) -> bool {
    match (*arr).elem_tag {
        0xFF => !crate::shape::list_shape(arr).is_null(),
        tag => matches!(tag, SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG),
    }
}

/// Check a value handed over to `arr`; a fault releases it. A converted value replaces it, and the
/// original is then released.
unsafe fn conform_moved(arr: *const LinArray, value: crate::tagged::TaggedVal) -> Option<crate::tagged::TaggedVal> {
    let guard = ReleasePayloadOnUnwind(value);
    let converted = crate::shape::conform_element(arr, None, &value);
    if converted.is_none() {
        std::mem::forget(guard);
    }
    converted.map(crate::shape::Owned::take)
}

/// Push an element. `elem_ptr` points to the value; `tag` is the type tag.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_push(arr: *mut LinArray, elem_ptr: *const u8, tag: u8) {
    // A writable list of tagged slots with no element shape and room to spare only stores the slot.
    if !arr.is_null()
        && (*arr).elem_tag == 0xFF
        && (*arr)._pad3 == [0; 3]
        && (*arr).len < (*arr).cap
        && crate::shape::list_shape(arr).is_null()
        && !(cfg!(feature = "shared-rc") && crate::string::rc_peek(arr as *const u32) >= crate::string::IMMORTAL_RC)
    {
        let slot = (*arr).data.add((*arr).len as usize);
        slot.write(LinArrayElem { tag, _pad: [0; 7], payload: *(elem_ptr as *const u64) });
        (*arr).len += 1;
        return;
    }
    array_push_checked(arr, elem_ptr, tag)
}

/// [`lin_array_push`] for every other list: read-only, records, numbers, shaped, shared or full.
#[inline(never)]
unsafe fn array_push_checked(arr: *mut LinArray, elem_ptr: *const u8, tag: u8) {
    if !arr.is_null() && (*arr)._pad3[2] != 0 {
        // The element was handed over.
        let tv = crate::tagged::TaggedVal { tag, _pad: [0; 7], payload: *(elem_ptr as *const u64) };
        crate::tagged::release_tagged_payload_pub(&tv);
        fault_growth(arr);
    }
    // A record list copies the element's fields: push as the retaining path does, then drop the
    // reference handed over.
    if matches!((*arr).elem_tag, SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG) {
        let value = crate::tagged::TaggedVal { tag, _pad: [0; 7], payload: *(elem_ptr as *const u64) };
        let _moved = ReleasePayloadOnUnwind(value);
        lin_push_dyn(arr, &value);
        return;
    }
    let mut tag = tag;
    let mut elem_ptr = elem_ptr;
    let converted_payload;
    if needs_conforming(arr) {
        let tv = crate::tagged::TaggedVal { tag, _pad: [0; 7], payload: *(elem_ptr as *const u64) };
        if let Some(converted) = conform_moved(arr, tv) {
            tag = converted.tag;
            converted_payload = converted.payload;
            elem_ptr = &converted_payload as *const u64 as *const u8;
        }
    }
    #[cfg(feature = "shared-rc")]
    if (*arr).refcount >= crate::string::IMMORTAL_RC && is_heap_tag(tag) {
        crate::frozen::immortalize_stored(tag, *(elem_ptr as *const u64));
    }
    // A FLAT scalar destination (`elem_tag` a scalar `TAG_*`): its slots are raw 1-8 byte values,
    // not 16-byte tagged elements, so the tagged write below would overflow the buffer. It is
    // reached when an `AnyVal` array is handed to a typed push (`push(anyval, record)`, ADR-009).
    // Convert like the dynamic push does, then drop the moved-in reference (a flat slot keeps
    // only a scalar).
    if flat_elem_size_align((*arr).elem_tag).0 != std::mem::size_of::<LinArrayElem>() {
        let tv = crate::tagged::TaggedVal { tag, _pad: [0; 7], payload: *(elem_ptr as *const u64) };
        lin_push_dyn(arr, &tv);
        crate::tagged::release_tagged_payload_pub(&tv);
        return;
    }
    let len = (*arr).len;
    let cap = (*arr).cap;
    if len == cap && !reclaim_front(arr) {
        let cap = (*arr).cap;
        let new_cap = cap * 2;
        let old_layout = array_elem_layout(cap);
        let new_layout = array_elem_layout(new_cap);
        (*arr).data = realloc((*arr).data as *mut u8, old_layout, new_layout.size()) as *mut LinArrayElem;
        (*arr).cap = new_cap;
    }
    let slot = (*arr).data.add(len as usize);
    (*slot).tag = tag;
    // Copy 8 bytes from elem_ptr into payload (assumes elem fits in 8 bytes).
    std::ptr::copy_nonoverlapping(elem_ptr, &mut (*slot).payload as *mut u64 as *mut u8, 8);
    (*arr).len = len + 1;
}

/// The list a spread literal is about to copy first, handed over for reuse instead: `src` itself,
/// with one more reference, when the only references to it are the `expected` ones the caller is
/// about to give up (and `slot`, when given, still holds it). Null when it must be copied: anything
/// else holds it, it is shared, frozen, literal or read-only, or it does not have the layout the
/// literal would give it (`elem_tag`, and the record descriptor `named_desc`, null otherwise).
#[no_mangle]
pub unsafe extern "C" fn lin_array_take(
    src: *mut LinArray,
    expected: u32,
    elem_tag: u8,
    named_desc: *const u8,
    slot: *const *mut LinArray,
) -> *mut LinArray {
    if !unshared(src, expected, slot) || (*src).elem_tag != elem_tag {
        return std::ptr::null_mut();
    }
    // Only a tagged list (its stamped element type, which a literal would not have) and a record list
    // (its layout) give this field a meaning; a number list leaves it unset.
    let same_layout = match elem_tag {
        0xFF => (*src).elem_named_desc == named_desc,
        SEALED_PTR_ARRAY_TAG => {
            (*src).elem_named_desc == named_desc
                || crate::sealed::lin_named_desc_same((*src).elem_named_desc, named_desc) != 0
        }
        _ => true,
    };
    if !same_layout {
        return std::ptr::null_mut();
    }
    taken(src, expected)
}

/// `append(list, item)` as a new list: [`lin_array_append_dyn`] on the bare list.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_append_new(src: *const LinArray, item: *const u8) -> *mut LinArray {
    let out = alloc_like(src, 1);
    copy_all_retaining(out, src);
    lin_push_dyn(out, item as *const crate::tagged::TaggedVal);
    out
}

/// [`lin_array_take`] for `append`, which keeps whatever representation the list has: `item` is
/// pushed onto `src`, which gains a reference. Null when `src` must be copied.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_append_take(
    src: *mut LinArray,
    item: *const u8,
    expected: u32,
    slot: *const *mut LinArray,
) -> *mut LinArray {
    // A list stamped with an element type checks what is stored in it; its copy does not.
    if !unshared(src, expected, slot) || !crate::shape::list_shape(src).is_null() {
        return std::ptr::null_mut();
    }
    lin_push_dyn(src, item as *const crate::tagged::TaggedVal);
    taken(src, expected)
}

/// [`lin_array_take`] for `concat`: `b` is appended to `a` and the boxed result returned, when the
/// representation is the one [`lin_array_concat_dyn`] would give. Null when `a` must be copied.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_concat_take(
    a: *mut LinArray,
    b: *const LinArray,
    expected: u32,
    slot: *const *mut LinArray,
) -> *mut u8 {
    if !unshared(a, expected, slot) || b.is_null() || a as *const LinArray == b || !crate::shape::list_shape(a).is_null() {
        return std::ptr::null_mut();
    }
    match (*a).elem_tag {
        0xFF => append_tagged(a, b),
        tag if tag == (*b).elem_tag && tag != SEALED_ARRAY_TAG && tag != SEALED_PTR_ARRAY_TAG => copy_all_retaining(a, b),
        _ => return std::ptr::null_mut(),
    }
    crate::tagged::alloc_tagged(crate::tagged::TAG_ARRAY, taken(a, expected) as u64)
}

/// Whether the only references to `src` are the `expected` ones about to be given up, and it may be
/// written to.
unsafe fn unshared(src: *const LinArray, expected: u32, slot: *const *mut LinArray) -> bool {
    expected != 0
        && !src.is_null()
        && crate::string::rc_peek(src as *const u32) == expected
        && (slot.is_null() || *slot as *const LinArray == src)
        && (*src)._pad3 == [0; 3]
}

/// Hand `src` to the caller with one reference more than the `expected` it is about to drop.
unsafe fn taken(src: *mut LinArray, expected: u32) -> *mut LinArray {
    (*src).refcount = expected + 1;
    #[cfg(feature = "leak-count")]
    crate::leak_count::note_in_place();
    src
}

/// Push an element that is already a TaggedVal* (copies tag+payload inline).
/// Ownership transfer: caller must NOT release the box after this call.
/// The array takes ownership of the inner heap value (no retain performed).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_push_tagged(arr: *mut LinArray, tagged: *const u8) {
    if !arr.is_null() && (*arr)._pad3[2] != 0 {
        if !tagged.is_null() {
            crate::tagged::release_tagged_payload_pub(&*(tagged as *const crate::tagged::TaggedVal));
        }
        fault_growth(arr);
    }
    // A record list copies the element's fields: push as the retaining path does, then drop the
    // reference handed over.
    if matches!((*arr).elem_tag, SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG) {
        if tagged.is_null() {
            crate::fault::runtime_fault("Runtime error: cannot push null into a record array");
        }
        let value = *(tagged as *const crate::tagged::TaggedVal);
        let _moved = ReleasePayloadOnUnwind(value);
        lin_push_dyn(arr, &value);
        return;
    }
    let mut tagged = tagged;
    let converted_value;
    if !tagged.is_null() && needs_conforming(arr) {
        if let Some(converted) = conform_moved(arr, *(tagged as *const crate::tagged::TaggedVal)) {
            converted_value = converted;
            tagged = &converted_value as *const crate::tagged::TaggedVal as *const u8;
        }
    }
    #[cfg(feature = "shared-rc")]
    store_tagged_into_immortal(arr, tagged as *const crate::tagged::TaggedVal);
    let len = (*arr).len;
    let cap = (*arr).cap;
    if len == cap && !reclaim_front(arr) {
        let cap = (*arr).cap;
        let new_cap = cap * 2;
        let old_layout = array_elem_layout(cap);
        let new_layout = array_elem_layout(new_cap);
        (*arr).data = realloc((*arr).data as *mut u8, old_layout, new_layout.size()) as *mut LinArrayElem;
        (*arr).cap = new_cap;
    }
    let slot = (*arr).data.add(len as usize);
    if tagged.is_null() {
        // A null TaggedVal* IS the AnyVal null value — store a TAG_NULL entry rather than
        // dereferencing the null pointer.
        (*slot).tag = crate::tagged::TAG_NULL;
        (*slot).payload = 0;
    } else {
        // Copy 16 bytes (full TaggedVal = LinArrayElem) from tagged into slot.
        std::ptr::copy_nonoverlapping(tagged, slot as *mut u8, 16);
    }
    (*arr).len = len + 1;
}

/// Push a `*SumNode` into an array, moving the caller's reference into the slot (no box, no retain).
/// A tagged (0xFF) array that is neither null nor immortal stores `{TAG_SUMNODE, node}` directly,
/// growing when full; every other destination goes through the retaining `lin_push_dyn` and the
/// caller's reference is released afterwards.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_push_sumnode_owned(arr: *mut LinArray, node: *mut u8) {
    if !arr.is_null() && (*arr)._pad3[2] != 0 {
        crate::sumnode::lin_sumnode_release_self(node);
        fault_growth(arr);
    }
    if arr.is_null() || (*arr).elem_tag != 0xFF || (*arr).refcount >= crate::string::IMMORTAL_RC {
        let tv = crate::tagged::TaggedVal { tag: crate::tagged::TAG_SUMNODE, _pad: [0; 7], payload: node as u64 };
        lin_push_dyn(arr, &tv);
        crate::sumnode::lin_sumnode_release_self(node);
        return;
    }
    let len = (*arr).len;
    let cap = (*arr).cap;
    if len == cap && !reclaim_front(arr) {
        let cap = (*arr).cap;
        let new_cap = cap * 2;
        let old_layout = array_elem_layout(cap);
        let new_layout = array_elem_layout(new_cap);
        (*arr).data = realloc((*arr).data as *mut u8, old_layout, new_layout.size()) as *mut LinArrayElem;
        (*arr).cap = new_cap;
    }
    let slot = (*arr).data.add(len as usize);
    std::ptr::write(slot as *mut u64, crate::tagged::TAG_SUMNODE as u64);
    (*slot).payload = node as u64;
    (*arr).len = len + 1;
}

/// Dynamic push: push a TaggedVal* element into an array of any format (flat or tagged).
/// Handles flat arrays (elem_tag != 0xFF) by converting the TaggedVal to the flat element type.
/// For tagged arrays (elem_tag == 0xFF), copies the TaggedVal inline and retains inner refcount.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_push_dyn(arr: *mut LinArray, tagged: *const crate::tagged::TaggedVal) {
    use crate::tagged::*;
    if arr.is_null() { return; }
    refuse_copy(arr);
    let mut tagged = tagged;
    let converted;
    if needs_conforming(arr) {
        converted = crate::shape::conform_element(arr, None, tagged);
        if let Some(value) = &converted {
            tagged = &value.0;
        }
    } else if (*arr).elem_tag != 0xFF {
        converted = check_flat_value((*arr).elem_tag, tagged);
        if let Some(value) = &converted {
            tagged = &value.0;
        }
    }
    let elem_tag = (*arr).elem_tag;
    #[cfg(feature = "shared-rc")]
    store_tagged_into_immortal(arr, tagged);
    // SEALED (0xFE) destination: pack the boxed record element into a fresh packed slot. This
    // previously fell into the flat-coercion `else` below and hit its `_ => {}` arm — the push
    // was SILENTLY DROPPED (the "throwaway copy / lost mutation" symptom). `lin_push_dyn` has
    // RETAINING semantics (the caller keeps its box), so the packed slot takes its own +1 on each
    // heap field and the object is left untouched.
    if elem_tag == SEALED_ARRAY_TAG {
        if tagged.is_null() {
            crate::fault::runtime_fault(
                "Runtime error: cannot push a non-record value into a sealed record array",
            );
        }
        let named = (*arr).elem_named_desc;
        let slot = lin_sealed_array_push_slot(arr);
        // Phase 2: also accept TAG_MAP (open objects now backed by LinMap).
        if (*tagged).tag == crate::tagged::TAG_MAP {
            let map = (*tagged).payload as *const crate::map::LinMap;
            crate::sealed::pack_named_payload_from_map(slot, map, named);
            #[cfg(feature = "shared-rc")]
            seal_packed_slot_if_immortal(arr, slot);
            // lin_push_dyn has RETAINING semantics: caller keeps the box; map is NOT consumed.
        } else if (*tagged).tag == crate::tagged::TAG_RECORD {
            let sealed = (*tagged).payload as *mut u8;
            if sealed.is_null() { crate::fault::runtime_fault("Runtime error: cannot push null record into sealed array"); }
            // Build the projection LinMap via descriptor-walk (no materialize helper).
            let named_desc_ptr = *((sealed.add(16)) as *const *const u8);
            let field_count = if named_desc_ptr.is_null() { 0u32 } else {
                u32::from_le_bytes([*named_desc_ptr, *named_desc_ptr.add(1), *named_desc_ptr.add(2), *named_desc_ptr.add(3)])
            };
            let lmap = crate::map::lin_map_alloc_mixed(field_count, crate::map::KEY_KIND_STRING);
            crate::sealed::record_walk_fields(named_desc_ptr, |name_bytes, offset, nkind, nested| {
                let key = crate::sealed::field_name_key(name_bytes);
                let boxed = crate::sealed::box_field_value(sealed, offset, nkind, nested);
                if boxed.is_null() {
                    let tv = crate::tagged::TaggedVal { tag: crate::tagged::TAG_NULL, _pad: [0; 7], payload: 0 };
                    crate::map::map_store(lmap, key, &tv);
                } else {
                    crate::map::map_store(lmap, key, boxed as *const crate::tagged::TaggedVal);
                    crate::tagged::lin_tagged_release(boxed);
                }
            });
            crate::sealed::pack_named_payload_from_map(slot, lmap, named);
            #[cfg(feature = "shared-rc")]
            seal_packed_slot_if_immortal(arr, slot);
            crate::map::lin_map_release(lmap);
        } else {
            crate::fault::runtime_fault(
                "Runtime error: cannot push a non-record value into a sealed record array",
            );
        }
        return;
    }
    if elem_tag == SEALED_PTR_ARRAY_TAG {
        // Pointer-backed sealed-record array: allocate a fresh sealed struct from the boxed value,
        // then push the pointer. `lin_sealed_ptr_array_push` retains (+1), and the alloc starts at
        // rc=1; we pass ownership to the array by calling push WITHOUT the extra retain then releasing
        // our alloc ref — or equivalently: alloc (rc=1), push (retains→rc=2), release alloc ref (rc=1).
        // `lin_push_dyn` has RETAINING semantics: the caller keeps its box; source is NOT consumed.
        if tagged.is_null() {
            crate::fault::runtime_fault(
                "Runtime error: cannot push a non-record value into a sealed-ptr record array",
            );
        }
        let named = (*arr).elem_named_desc;
        let heap_desc = (*arr).elem_desc;
        // Phase 2: also accept TAG_MAP (open objects now backed by LinMap).
        if (*tagged).tag == crate::tagged::TAG_MAP {
            let map = (*tagged).payload as *const crate::map::LinMap;
            let sptr = crate::sealed::alloc_sealed_struct_from_map(map, named, heap_desc);
            #[cfg(feature = "shared-rc")]
            seal_shell_if_immortal(arr, sptr);
            lin_sealed_ptr_array_push(arr, sptr); // retains: sptr rc goes 1→2
            crate::sealed::lin_sealed_release_self(sptr); // release our alloc ref: rc goes 2→1
            // map is not released — caller keeps its box (retaining semantics).
        } else if (*tagged).tag == crate::tagged::TAG_RECORD
            && (*tagged).payload != 0
            && crate::sealed::named_desc_same(*(((*tagged).payload as *const u8).add(16) as *const *const u8), named)
        {
            // Same layout: the boxed record IS an element of this array. Share it (reference
            // semantics, #291) instead of copying it through a map; the push retains it.
            lin_sealed_ptr_array_push(arr, (*tagged).payload as *mut u8);
        } else if (*tagged).tag == crate::tagged::TAG_RECORD {
            let sealed = (*tagged).payload as *mut u8;
            if sealed.is_null() { crate::fault::runtime_fault("Runtime error: cannot push null record into sealed-ptr array"); }
            // Build the projection LinMap via descriptor-walk (no materialize helper).
            let named_desc_ptr = *((sealed.add(16)) as *const *const u8);
            let field_count = if named_desc_ptr.is_null() { 0u32 } else {
                u32::from_le_bytes([*named_desc_ptr, *named_desc_ptr.add(1), *named_desc_ptr.add(2), *named_desc_ptr.add(3)])
            };
            let lmap = crate::map::lin_map_alloc_mixed(field_count, crate::map::KEY_KIND_STRING);
            crate::sealed::record_walk_fields(named_desc_ptr, |name_bytes, offset, nkind, nested| {
                let key = crate::sealed::field_name_key(name_bytes);
                let boxed = crate::sealed::box_field_value(sealed, offset, nkind, nested);
                if boxed.is_null() {
                    let tv = crate::tagged::TaggedVal { tag: crate::tagged::TAG_NULL, _pad: [0; 7], payload: 0 };
                    crate::map::map_store(lmap, key, &tv);
                } else {
                    crate::map::map_store(lmap, key, boxed as *const crate::tagged::TaggedVal);
                    crate::tagged::lin_tagged_release(boxed);
                }
            });
            let sptr = crate::sealed::alloc_sealed_struct_from_map(lmap, named, heap_desc);
            #[cfg(feature = "shared-rc")]
            seal_shell_if_immortal(arr, sptr);
            lin_sealed_ptr_array_push(arr, sptr); // retains: sptr rc goes 1→2
            crate::sealed::lin_sealed_release_self(sptr); // release our alloc ref: rc goes 2→1
            crate::map::lin_map_release(lmap);
        } else {
            crate::fault::runtime_fault(
                "Runtime error: cannot push a non-record value into a sealed-ptr record array",
            );
        }
        return;
    }
    if elem_tag == 0xFF {
        // Tagged array: copy TaggedVal into slot and retain the inner heap value.
        lin_array_push_tagged(arr, tagged as *const u8);
        // Retain the inner payload so the array slot owns a reference.
        if !tagged.is_null() {
            crate::tagged::retain_tagged_payload_pub(&*tagged);
        }
    } else {
        // Flat array: extract the scalar value and push it.
        let tag = if tagged.is_null() { TAG_NULL } else { (*tagged).tag };
        let payload = if tagged.is_null() { 0u64 } else { (*tagged).payload };
        match elem_tag {
            TAG_BOOL => lin_flat_array_push_bool(arr, payload as u8),
            TAG_INT32 => {
                let v = match tag {
                    TAG_INT32 => payload as i32,
                    TAG_INT64 => payload as i32,
                    TAG_FLOAT64 => f64::from_bits(payload) as i32,
                    TAG_FLOAT32 => f32::from_bits(payload as u32) as i32,
                    _ => 0,
                };
                lin_flat_array_push_i32(arr, v);
            }
            TAG_INT64 => {
                let v = match tag {
                    TAG_INT32 => payload as i32 as i64,
                    TAG_INT64 => payload as i64,
                    TAG_FLOAT64 => f64::from_bits(payload) as i64,
                    TAG_FLOAT32 => f32::from_bits(payload as u32) as i64,
                    _ => 0,
                };
                lin_flat_array_push_i64(arr, v);
            }
            TAG_FLOAT32 => {
                let v = match tag {
                    TAG_FLOAT32 => f32::from_bits(payload as u32),
                    TAG_FLOAT64 => f64::from_bits(payload) as f32,
                    TAG_INT32 => payload as i32 as f32,
                    _ => 0.0,
                };
                lin_flat_array_push_f32(arr, v);
            }
            TAG_FLOAT64 => {
                let v = match tag {
                    TAG_FLOAT64 => f64::from_bits(payload),
                    TAG_FLOAT32 => f32::from_bits(payload as u32) as f64,
                    TAG_INT32 => payload as i32 as f64,
                    _ => 0.0,
                };
                lin_flat_array_push_f64(arr, v);
            }
            TAG_UINT8 | TAG_INT8 => {
                let v = match tag {
                    TAG_INT32 => payload as i32,
                    TAG_INT64 => payload as i32,
                    TAG_FLOAT64 => f64::from_bits(payload) as i32,
                    TAG_FLOAT32 => f32::from_bits(payload as u32) as i32,
                    _ => 0,
                };
                if elem_tag == TAG_UINT8 { lin_flat_array_push_u8(arr, v as u8); }
                else { lin_flat_array_push_i8(arr, v as i8); }
            }
            TAG_UINT16 | TAG_INT16 => {
                let v = match tag {
                    TAG_INT32 => payload as i32,
                    TAG_INT64 => payload as i32,
                    TAG_FLOAT64 => f64::from_bits(payload) as i32,
                    TAG_FLOAT32 => f32::from_bits(payload as u32) as i32,
                    _ => 0,
                };
                if elem_tag == TAG_UINT16 { lin_flat_array_push_u16(arr, v as u16); }
                else { lin_flat_array_push_i16(arr, v as i16); }
            }
            TAG_UINT32 => {
                // A boxed UInt32 scalar is TAG_INT64-positive; read it back unsigned.
                let v = match tag {
                    TAG_INT32 => payload as i32 as u32,
                    TAG_INT64 => payload as u32,
                    TAG_UINT64 => payload as u32,
                    TAG_FLOAT64 => f64::from_bits(payload) as u32,
                    TAG_FLOAT32 => f32::from_bits(payload as u32) as u32,
                    _ => 0,
                };
                lin_flat_array_push_u32(arr, v);
            }
            TAG_UINT64 => {
                let v = match tag {
                    TAG_INT32 => payload as i32 as i64 as u64,
                    TAG_INT64 => payload,
                    TAG_UINT64 => payload,
                    TAG_FLOAT64 => f64::from_bits(payload) as u64,
                    TAG_FLOAT32 => f32::from_bits(payload as u32) as u64,
                    _ => 0,
                };
                lin_flat_array_push_u64(arr, v);
            }
            _ => {}
        }
    }
}

/// Convert a flat i32 array to a tagged LinArray (each element tagged as TAG_INT32).
/// Used when passing a flat array into an AnyVal-typed context.
#[no_mangle]
pub unsafe extern "C" fn lin_flat_to_tagged_i32(flat: *const LinArray) -> *mut LinArray {
    let len = (*flat).len;
    let tagged = lin_array_alloc(len.max(4));
    let src = (*flat).data as *const i32;
    for i in 0..len as usize {
        let v = *src.add(i);
        let slot = (*tagged).data.add(i);
        (*slot).tag = crate::tagged::TAG_INT32;
        (*slot).payload = v as i64 as u64;
    }
    (*tagged).len = len;
    tagged
}

/// Convert a flat i64 array to a tagged LinArray (each element tagged as TAG_INT64).
#[no_mangle]
pub unsafe extern "C" fn lin_flat_to_tagged_i64(flat: *const LinArray) -> *mut LinArray {
    let len = (*flat).len;
    let tagged = lin_array_alloc(len.max(4));
    let src = (*flat).data as *const i64;
    for i in 0..len as usize {
        let v = *src.add(i);
        let slot = (*tagged).data.add(i);
        (*slot).tag = crate::tagged::TAG_INT64;
        (*slot).payload = v as u64;
    }
    (*tagged).len = len;
    tagged
}

/// Convert a flat f32 array to a tagged LinArray (each element tagged as TAG_FLOAT32).
#[no_mangle]
pub unsafe extern "C" fn lin_flat_to_tagged_f32(flat: *const LinArray) -> *mut LinArray {
    let len = (*flat).len;
    let tagged = lin_array_alloc(len.max(4));
    let src = (*flat).data as *const f32;
    for i in 0..len as usize {
        let v = *src.add(i);
        let slot = (*tagged).data.add(i);
        (*slot).tag = crate::tagged::TAG_FLOAT32;
        (*slot).payload = v.to_bits() as u64;
    }
    (*tagged).len = len;
    tagged
}

/// Convert a flat f64 array to a tagged LinArray (each element tagged as TAG_FLOAT64).
#[no_mangle]
pub unsafe extern "C" fn lin_flat_to_tagged_f64(flat: *const LinArray) -> *mut LinArray {
    let len = (*flat).len;
    let tagged = lin_array_alloc(len.max(4));
    let src = (*flat).data as *const f64;
    for i in 0..len as usize {
        let v = *src.add(i);
        let slot = (*tagged).data.add(i);
        (*slot).tag = crate::tagged::TAG_FLOAT64;
        (*slot).payload = v.to_bits();
    }
    (*tagged).len = len;
    tagged
}

/// Get a pointer to the element payload at index. A negative index is out of bounds (spec §7.1).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_get(arr: *const LinArray, idx: i64) -> *mut LinArrayElem {
    let len = (*arr).len as i64;
    if idx < 0 || idx >= len {
        crate::fault::runtime_fault(&format!("Runtime error: array index {} out of bounds (len {})", idx, len));
    }
    (*arr).data.add(idx as usize)
}

fn flat_set_value_name(tag: u8) -> &'static str {
    use crate::tagged::*;
    match tag {
        TAG_NULL => "Null",
        TAG_BOOL => "Boolean",
        TAG_INT8 => "Int8",
        TAG_INT16 => "Int16",
        TAG_INT32 => "Int32",
        TAG_INT64 => "Int64",
        TAG_UINT8 => "UInt8",
        TAG_UINT16 => "UInt16",
        TAG_UINT32 => "UInt32",
        TAG_UINT64 => "UInt64",
        TAG_FLOAT32 => "Float32",
        TAG_FLOAT64 => "Float64",
        TAG_STR => "String",
        TAG_ARRAY => "Array",
        TAG_MAP | TAG_RECORD | TAG_SUMNODE => "Object",
        _ => "value",
    }
}

/// (#146) A value a FLAT scalar buffer cannot hold, stored through a DYNAMIC container
/// (`var j: AnyVal = [1, 2]; j[0] = "s"`), is a runtime fault: a String / record / array / map /
/// null, or a number the element type would change.
///
/// Arrays are shared by pointer and a statically typed `Int32[]` alias reads/writes the buffer inline
/// as raw scalars, so a packed array's representation must never change (widening in
/// place corrupted the alias, even when the array looked unshared).
///
/// Returns the value to store where the array's stores do not read it as it is. A float an integer
/// array takes has to be whole and in range.
unsafe fn check_flat_value(elem_tag: u8, tagged: *const crate::tagged::TaggedVal) -> Option<crate::shape::Owned> {
    use crate::tagged::*;
    let vtag = if tagged.is_null() { TAG_NULL } else { (*tagged).tag };
    let range: (i128, i128) = match elem_tag {
        TAG_BOOL if vtag == TAG_BOOL => return None,
        TAG_BOOL => crate::shape::Misfit::Value(None).fault("list"),
        TAG_FLOAT32 | TAG_FLOAT64 if matches!(vtag, TAG_FLOAT32 | TAG_FLOAT64 | TAG_INT32) => return None,
        TAG_FLOAT32 | TAG_FLOAT64 if is_number_tag(vtag) => {
            let number = crate::decode::exact_int(vtag, (*tagged).payload).unwrap_or(0) as f64;
            return Some(crate::shape::Owned::new(TAG_FLOAT64, number.to_bits()));
        }
        TAG_INT8 => (i8::MIN as i128, i8::MAX as i128),
        TAG_INT16 => (i16::MIN as i128, i16::MAX as i128),
        TAG_INT32 => (i32::MIN as i128, i32::MAX as i128),
        TAG_INT64 => (i64::MIN as i128, i64::MAX as i128),
        TAG_UINT8 => (0, u8::MAX as i128),
        TAG_UINT16 => (0, u16::MAX as i128),
        TAG_UINT32 => (0, u32::MAX as i128),
        TAG_UINT64 => (0, u64::MAX as i128),
        TAG_FLOAT32 | TAG_FLOAT64 => (0, -1),
        _ => return None,
    };
    if matches!(vtag, TAG_FLOAT32 | TAG_FLOAT64) && range.0 <= range.1 {
        let number = crate::shape::conform_number(elem_tag, &*tagged).unwrap_or_else(|e| e.fault("list"));
        return number.map(|n| crate::shape::Owned::new(TAG_INT64, n.0.payload));
    }
    if is_number_tag(vtag) && range.0 <= range.1 {
        let payload = (*tagged).payload;
        match crate::decode::exact_int(vtag, payload) {
            Some(v) if v >= range.0 && v <= range.1 => {
                return (!matches!(vtag, TAG_INT32 | TAG_INT64)).then(|| crate::shape::Owned::new(TAG_INT64, v as u64));
            }
            Some(_) => crate::fault::runtime_fault(&format!(
                "Runtime error: cannot store {} into a flat {} array",
                crate::decode::number_text(vtag, payload), flat_set_value_name(elem_tag)
            )),
            _ => {}
        }
    }
    crate::fault::runtime_fault(&format!(
        "Runtime error: cannot store a {} into a flat {} array",
        flat_set_value_name(vtag), flat_set_value_name(elem_tag)
    ));
}

/// Fault before a `set` changes anything: an index out of bounds, or a value the array cannot hold.
/// Returns the converted value where the array needs another representation.
unsafe fn check_set(arr: *mut LinArray, idx: i64, tagged: *const crate::tagged::TaggedVal) -> Option<crate::shape::Owned> {
    if arr.is_null() { return None; }
    let len = (*arr).len as i64;
    let actual = write_index(arr, idx);
    if actual >= len { lin_flat_array_oob(arr, idx) }
    if needs_conforming(arr) {
        return crate::shape::conform_element(arr, Some(actual), tagged);
    }
    check_flat_store(arr, tagged)
}

/// Fault when a flat array cannot take `tagged`, returning the integer to store for a whole float.
unsafe fn check_flat_store(arr: *const LinArray, tagged: *const crate::tagged::TaggedVal) -> Option<crate::shape::Owned> {
    let et = (*arr).elem_tag;
    if matches!(et, 0xFF | SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG) {
        return None;
    }
    check_flat_value(et, tagged)
}

/// `check_flat_set_compatible` for a value known by its tag alone.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_check_store(arr: *mut LinArray, idx: i64, tag: u8) {
    if arr.is_null() { return; }
    refuse_write(arr);
    let actual = write_index(arr, idx);
    if actual >= (*arr).len as i64 { lin_flat_array_oob(arr, idx) }
    let value = crate::tagged::TaggedVal { tag, _pad: [0; 7], payload: 0 };
    // The caller stores the value as it is, so no float goes into an integer array here.
    let float_into_integers = matches!(tag, crate::tagged::TAG_FLOAT32 | crate::tagged::TAG_FLOAT64)
        && !matches!((*arr).elem_tag, crate::tagged::TAG_FLOAT32 | crate::tagged::TAG_FLOAT64 | 0xFF | SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG);
    if float_into_integers {
        crate::fault::runtime_fault(&format!(
            "Runtime error: cannot store a {} into a flat {} array",
            flat_set_value_name(tag), flat_set_value_name((*arr).elem_tag)
        ));
    }
    check_flat_store(arr, &value);
}

/// Like `lin_array_set`, but CONSUMES the caller's owned box `tagged` (a fresh +1 `TaggedVal*`).
/// Where the store takes the box's inner reference (`array_store`), only the shell is freed; every
/// other destination copies a scalar or no-ops, so the box is FULLY released afterwards.
/// The runtime decides, so the caller never has to guess from the static type whether the set moved.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_set_owned(arr: *mut LinArray, idx: i64, tagged: *mut u8) {
    // The caller handed over `tagged`; a fault from the check unwinds before anything consumes it.
    struct ReleaseOnUnwind(*mut u8);
    impl Drop for ReleaseOnUnwind {
        fn drop(&mut self) {
            unsafe { crate::tagged::lin_tagged_release(self.0) }
        }
    }
    let guard = ReleaseOnUnwind(tagged);
    if !arr.is_null() {
        refuse_write(arr);
    }
    let converted = check_set(arr, idx, tagged as *const crate::tagged::TaggedVal);
    std::mem::forget(guard);
    let tagged = match converted {
        // The box may be a cached static, so it is replaced rather than rewritten.
        Some(value) => {
            crate::tagged::lin_tagged_release(tagged);
            let value = value.take();
            crate::tagged::alloc_tagged(value.tag, value.payload)
        }
        None => tagged,
    };
    if array_store(arr, idx, tagged as *const crate::tagged::TaggedVal) {
        crate::tagged::lin_tagged_free_box(tagged);
    } else {
        crate::tagged::lin_tagged_release(tagged);
    }
}

/// `lin_array_set_owned` for a `*SumNode` the caller hands over (its +1): the node itself moves into a
/// tagged (0xFF) in-range slot with no heap box; every other destination copies or borrows and the
/// reference is released afterwards.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_set_sumnode_owned(arr: *mut LinArray, idx: i64, node: *mut u8) {
    // A writable, unshaped tagged list replacing one node with another has nothing to check.
    if !arr.is_null()
        && (*arr)._pad3[2] & !FIXED_LENGTH == 0
        && (*arr).elem_tag == 0xFF
        && (idx as u64) < (*arr).len
        && !needs_conforming(arr)
        && !is_immortal(arr)
    {
        let slot = (*arr).data.add(idx as usize);
        if (*slot).tag == crate::tagged::TAG_SUMNODE {
            let old = (*slot).payload as *mut u8;
            (*slot).payload = node as u64;
            crate::sumnode::lin_sumnode_release_self(old);
            return;
        }
    }
    struct ReleaseOnUnwind(*mut u8);
    impl Drop for ReleaseOnUnwind {
        fn drop(&mut self) {
            unsafe { crate::sumnode::lin_sumnode_release_self(self.0) }
        }
    }
    let tv = crate::tagged::TaggedVal { tag: crate::tagged::TAG_SUMNODE, _pad: [0; 7], payload: node as u64 };
    let guard = ReleaseOnUnwind(node);
    if !arr.is_null() {
        refuse_write(arr);
    }
    let converted = check_set(arr, idx, &tv);
    debug_assert!(converted.is_none(), "a sum node is never converted");
    let moved = array_store(arr, idx, &tv);
    std::mem::forget(guard);
    if !moved {
        crate::sumnode::lin_sumnode_release_self(node);
    }
}

/// Set the element at index (in-place mutation). Handles both flat and tagged arrays. An
/// out-of-bounds index (negative or past the end) is a runtime fault (spec §6.1).
///
/// The caller hands over the value's reference and keeps the box itself: a tagged slot takes the
/// reference with the bytes, and a record array converts the value and releases it.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_set(arr: *mut LinArray, idx: i64, tagged: *const crate::tagged::TaggedVal) {
    if !arr.is_null() {
        refuse_write(arr);
    }
    // The value's reference was handed over; a fault from the check releases it.
    let guard = (!tagged.is_null()).then(|| ReleasePayloadOnUnwind(*tagged));
    let converted = check_set(arr, idx, tagged);
    std::mem::forget(guard);
    match converted {
        Some(value) => {
            if let Some(original) = tagged.as_ref() {
                crate::tagged::release_tagged_payload_pub(original);
            }
            array_store(arr, idx, &value.take());
        }
        None => {
            array_store(arr, idx, tagged);
        }
    }
}

/// `arr[idx] = flag` for a `Boolean[]` held as a tagged list, where generated code does not store
/// the slot itself. Generated code tells LLVM that this writes no list header, so that a loop over
/// flags keeps the tag, data, length and capacity it has read: a store by index into a tagged list
/// writes the slot, the list's shape and what the old value counted, and nothing else.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flag_slot_set(arr: *mut LinArray, idx: i64, flag: u8) {
    let header = |a: *const LinArray| ((*a).elem_tag, (*a).data, (*a).len, (*a).cap);
    let held = header(arr);
    let value = crate::tagged::TaggedVal { tag: crate::tagged::TAG_BOOL, _pad: [0; 7], payload: u64::from(flag != 0) };
    lin_array_set(arr, idx, &value);
    assert!(header(arr) == held, "a store by index changed a list header");
}

/// `lin_array_set`, returning whether the value's reference was taken (moved in or released).
unsafe fn array_store(arr: *mut LinArray, idx: i64, tagged: *const crate::tagged::TaggedVal) -> bool {
    use crate::tagged::*;
    if arr.is_null() { return false; }
    let len = (*arr).len as i64;
    let actual = write_index(arr, idx);
    if actual >= len { lin_flat_array_oob(arr, idx) }
    #[cfg(feature = "shared-rc")]
    store_tagged_into_immortal(arr, tagged);
    let elem_tag = (*arr).elem_tag;
    if elem_tag == 0xFF {
        let slot = (*arr).data.add(actual as usize);
        // Release the OLD element's heap payload before overwriting it — the slot owns one reference
        // to its element (the array's drop walk in `lin_array_release` releases each element), so an
        // in-place overwrite must drop the displaced element's reference or it leaks. Mirrors
        // `lin_object_set` (release-old-value) and `lin_sealed_array_set` (release-old-fields). The
        // IR `IndexSet`/`ArraySetDyn` lowering supplies the NEW element's owning reference (transfer)
        // but never reads the old value, so this release cannot double-free. Scalars (and interned
        // string literals with a saturated refcount) are no-ops. Without this the boxed `Trip[]`
        // `set(arr, i, {…})` leaked the displaced element (ASan-confirmed once the materialization
        // crash was fixed).
        let old = &*slot;
        match old.tag {
            TAG_STR => crate::string::lin_string_release(old.payload as *mut crate::string::LinString),
            TAG_ARRAY => lin_array_release(old.payload as *mut LinArray),
            TAG_MAP => crate::map::lin_map_release(old.payload as *mut crate::map::LinMap),
            TAG_FUNCTION => crate::memory::lin_closure_release(old.payload as *mut u8),
            crate::tagged::TAG_PROMISE => crate::async_rt::lin_promise_release(old.payload as *const u8),
            TAG_SHARED => crate::shared::lin_shared_release_box(old.payload as *const u8),
            TAG_STREAM => crate::stream::lin_stream_release_box(old.payload as *const u8),
            crate::tagged::TAG_HANDLE => crate::async_rt::handle_release(old.payload as *const u8),
            crate::tagged::TAG_BIGNUM => crate::bignum::lin_bignum_release_box(old.payload as *const u8),
            crate::tagged::TAG_DECIMAL => crate::decimal::lin_decimal_release_box(old.payload as *const u8),
            crate::tagged::TAG_TAR_ENTRY => crate::stream::lin_tar_entry_release_box(old.payload as *const u8),
            TAG_RECORD => crate::sealed::lin_sealed_release_self(old.payload as *mut u8),
            TAG_SUMNODE => crate::sumnode::lin_sumnode_release_self(old.payload as *mut u8),
            _ => {}
        }
        // A null `TaggedVal*` is the boxed `Null` (`lin_box_null`): store a TAG_NULL slot (all-zero
        // 16 bytes), never copy from the null pointer.
        if tagged.is_null() {
            std::ptr::write_bytes(slot as *mut u8, 0, std::mem::size_of::<TaggedVal>());
        } else {
            std::ptr::copy_nonoverlapping(tagged as *const u8, slot as *mut u8, std::mem::size_of::<TaggedVal>());
        }
    } else if elem_tag == SEALED_ARRAY_TAG {
        // SEALED (0xFE) destination: `arr[i] = record` through the tagged set path (the static
        // type lost the `sealed` bit — see `lin_array_push`). Previously fell into the flat
        // `_ => {}` arm below → the write was silently lost. Mirror `lin_sealed_array_set`:
        // release the OLD element's heap fields, pack the new record's fields (retaining), then
        // consume the transferred element reference (the 0xFF branch above is a move — the
        // lowering supplies an owning reference and never releases it).
        if tagged.is_null() {
            return false;
        }
        // Dispatch on tag: TAG_MAP (direct) or TAG_RECORD (materialize to map first).
        let stride = (*arr).elem_stride as u64;
        let slot = ((*arr).data as *mut u8).add((actual as u64 * stride) as usize);
        crate::sealed::release_payload_fields_pub(slot, (*arr).elem_desc);
        if (*tagged).tag == crate::tagged::TAG_MAP {
            let map = (*tagged).payload as *const crate::map::LinMap;
            crate::sealed::pack_named_payload_from_map(slot, map, (*arr).elem_named_desc);
            #[cfg(feature = "shared-rc")]
            seal_packed_slot_if_immortal(arr, slot);
            crate::map::lin_map_release(map as *mut crate::map::LinMap);
            return true;
        } else if (*tagged).tag == crate::tagged::TAG_RECORD {
            let sealed = (*tagged).payload as *mut u8;
            if !sealed.is_null() {
                // Build the projection LinMap via descriptor-walk (no materialize helper).
                let named_desc_ptr = *((sealed.add(16)) as *const *const u8);
                let field_count = if named_desc_ptr.is_null() { 0u32 } else {
                    u32::from_le_bytes([*named_desc_ptr, *named_desc_ptr.add(1), *named_desc_ptr.add(2), *named_desc_ptr.add(3)])
                };
                let lmap = crate::map::lin_map_alloc_mixed(field_count, crate::map::KEY_KIND_STRING);
                crate::sealed::record_walk_fields(named_desc_ptr, |name_bytes, offset, nkind, nested| {
                    let key = crate::sealed::field_name_key(name_bytes);
                    let boxed = crate::sealed::box_field_value(sealed, offset, nkind, nested);
                    if boxed.is_null() {
                        let tv = crate::tagged::TaggedVal { tag: crate::tagged::TAG_NULL, _pad: [0; 7], payload: 0 };
                        crate::map::map_store(lmap, key, &tv);
                    } else {
                        crate::map::map_store(lmap, key, boxed as *const crate::tagged::TaggedVal);
                        crate::tagged::lin_tagged_release(boxed);
                    }
                });
                crate::sealed::pack_named_payload_from_map(slot, lmap, (*arr).elem_named_desc);
                #[cfg(feature = "shared-rc")]
                seal_packed_slot_if_immortal(arr, slot);
                crate::map::lin_map_release(lmap);
            }
            if !sealed.is_null() {
                crate::sealed::lin_sealed_release_self(sealed);
            }
            return true;
        } else {
            return false; // non-record value — silent no-op (spec §6.1)
        }
    } else if elem_tag == SEALED_PTR_ARRAY_TAG {
        // Pointer-backed (0xFD): `tagged` is a TAG_RECORD (since Stage 3) or TAG_MAP.
        // Project it into a fresh sealed struct and store that.
        if tagged.is_null() {
            return false;
        }
        let named = (*arr).elem_named_desc;
        let heap_desc = (*arr).elem_desc;
        let new_sptr = if (*tagged).tag == crate::tagged::TAG_MAP {
            let map = (*tagged).payload as *const crate::map::LinMap;
            if map.is_null() { return false; }
            let built = crate::sealed::alloc_sealed_struct_from_map(map, named, heap_desc);
            #[cfg(feature = "shared-rc")]
            seal_shell_if_immortal(arr, built);
            built
        } else if (*tagged).tag == crate::tagged::TAG_RECORD
            && (*tagged).payload != 0
            && crate::sealed::named_desc_same(*(((*tagged).payload as *const u8).add(16) as *const *const u8), named)
        {
            // Same layout: store the record itself (retained), not a copy (#291).
            let sealed = (*tagged).payload as *mut u8;
            crate::memory::lin_rc_retain(sealed as *mut u32);
            sealed
        } else if (*tagged).tag == crate::tagged::TAG_RECORD {
            let sealed = (*tagged).payload as *mut u8;
            if sealed.is_null() { return false; }
            // Build the projection LinMap via descriptor-walk (no materialize helper).
            let named_desc_ptr = *((sealed.add(16)) as *const *const u8);
            let field_count = if named_desc_ptr.is_null() { 0u32 } else {
                u32::from_le_bytes([*named_desc_ptr, *named_desc_ptr.add(1), *named_desc_ptr.add(2), *named_desc_ptr.add(3)])
            };
            let lmap = crate::map::lin_map_alloc_mixed(field_count, crate::map::KEY_KIND_STRING);
            crate::sealed::record_walk_fields(named_desc_ptr, |name_bytes, offset, nkind, nested| {
                let key = crate::sealed::field_name_key(name_bytes);
                let boxed = crate::sealed::box_field_value(sealed, offset, nkind, nested);
                if boxed.is_null() {
                    let tv = crate::tagged::TaggedVal { tag: crate::tagged::TAG_NULL, _pad: [0; 7], payload: 0 };
                    crate::map::map_store(lmap, key, &tv);
                } else {
                    crate::map::map_store(lmap, key, boxed as *const crate::tagged::TaggedVal);
                    crate::tagged::lin_tagged_release(boxed);
                }
            });
            let sptr = crate::sealed::alloc_sealed_struct_from_map(lmap, named, heap_desc);
            #[cfg(feature = "shared-rc")]
            seal_shell_if_immortal(arr, sptr);
            crate::map::lin_map_release(lmap);
            sptr
        } else {
            return false;
        };
        let slot = ((*arr).data as *mut *mut u8).add(actual as usize);
        let old = *slot;
        if !old.is_null() {
            crate::sealed::lin_sealed_release_self(old);
        }
        *slot = new_sptr; // transfer alloc rc=1 to slot
        if (*tagged).tag == crate::tagged::TAG_MAP {
            crate::map::lin_map_release((*tagged).payload as *mut crate::map::LinMap);
        } else {
            crate::sealed::lin_sealed_release_self((*tagged).payload as *mut u8);
        }
        return true;
    } else {
        let tag = if tagged.is_null() { TAG_NULL } else { (*tagged).tag };
        let payload = if tagged.is_null() { 0u64 } else { (*tagged).payload };
        match elem_tag {
            TAG_INT32 => {
                let v = match tag { TAG_INT32 => payload as i32, TAG_INT64 => payload as i32, TAG_FLOAT64 => f64::from_bits(payload) as i32, TAG_FLOAT32 => f32::from_bits(payload as u32) as i32, _ => 0 };
                *((*arr).data as *mut i32).add(actual as usize) = v;
            }
            TAG_INT64 => {
                let v = match tag { TAG_INT32 => payload as i32 as i64, TAG_INT64 => payload as i64, TAG_FLOAT64 => f64::from_bits(payload) as i64, TAG_FLOAT32 => f32::from_bits(payload as u32) as i64, _ => 0 };
                *((*arr).data as *mut i64).add(actual as usize) = v;
            }
            TAG_FLOAT32 => {
                let v = match tag { TAG_FLOAT32 => f32::from_bits(payload as u32), TAG_FLOAT64 => f64::from_bits(payload) as f32, TAG_INT32 => payload as i32 as f32, _ => 0.0 };
                *((*arr).data as *mut f32).add(actual as usize) = v;
            }
            TAG_FLOAT64 => {
                let v = match tag { TAG_FLOAT64 => f64::from_bits(payload), TAG_FLOAT32 => f32::from_bits(payload as u32) as f64, TAG_INT32 => payload as i32 as f64, _ => 0.0 };
                *((*arr).data as *mut f64).add(actual as usize) = v;
            }
            TAG_UINT8 | TAG_INT8 => {
                let v = match tag { TAG_INT32 => payload as i32, TAG_INT64 => payload as i32, TAG_FLOAT64 => f64::from_bits(payload) as i32, TAG_FLOAT32 => f32::from_bits(payload as u32) as i32, _ => 0 };
                *((*arr).data as *mut u8).add(actual as usize) = v as u8;
            }
            TAG_UINT16 | TAG_INT16 => {
                let v = match tag { TAG_INT32 => payload as i32, TAG_INT64 => payload as i32, TAG_FLOAT64 => f64::from_bits(payload) as i32, TAG_FLOAT32 => f32::from_bits(payload as u32) as i32, _ => 0 };
                *((*arr).data as *mut u16).add(actual as usize) = v as u16;
            }
            TAG_UINT32 => {
                *((*arr).data as *mut u32).add(actual as usize) = payload as u32;
            }
            TAG_UINT64 => {
                *((*arr).data as *mut u64).add(actual as usize) = payload;
            }
            TAG_BOOL => {
                *((*arr).data as *mut u8).add(actual as usize) = payload as u8;
            }
            _ => {}
        }
        return false;
    }
    true
}

#[no_mangle]
pub unsafe extern "C" fn lin_array_length(arr: *const LinArray) -> i64 {
    (*arr).len as i64
}

/// Iterable length for the `for`/`while`/`map`/`filter`/`reduce` combinator loop bound when the
/// iterable is a UNION/AnyVal-typed value (a boxed `TaggedVal*`). Returns the backing array's length
/// only when the box actually holds an Array (TAG_ARRAY); for any other runtime kind (Object,
/// String, Null, scalar, …) it returns 0, so the combinator iterates ZERO times rather than
/// misreading the non-array payload as a `LinArray` (a `LinObject`/`LinString` read through the
/// flat/tagged array element path is undefined behaviour — the docs-builder crash, PERFORMANCE.md § Combinator inlining and fusion).
///
/// This keeps `for`/`filter` over a statically-`AnyVal` value SOUND when its runtime value isn't an
/// array (e.g. an `ls()` error object that slipped past a misspelled `isFailure` guard): a no-op
/// loop and an empty result, matching Lin's "bracket access is safe by default" stance — never UB.
/// User-facing `length()` is unaffected (it still routes through `lin_length_dyn`, which reports
/// object key counts / string lengths); only the combinator's internal loop bound uses this.
#[no_mangle]
pub unsafe extern "C" fn lin_iterable_length(p: *const u8) -> i64 {
    use crate::tagged::{TaggedVal, TAG_ARRAY};
    if p.is_null() {
        return 0;
    }
    let tv = p as *const TaggedVal;
    if (*tv).tag != TAG_ARRAY {
        return 0;
    }
    let arr = (*tv).payload as *const LinArray;
    if arr.is_null() {
        return 0;
    }
    (*arr).len as i64
}

/// Get element at index as a heap-allocated TaggedVal*, handling both flat and tagged arrays.
/// The caller is responsible for eventual deallocation. Returns null on OOB.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_get_tagged(arr: *const LinArray, idx: i64) -> *mut crate::tagged::TaggedVal {
    use crate::tagged::*;
    if arr.is_null() { return std::ptr::null_mut(); }
    let len = (*arr).len as i64;
    if idx < 0 || idx >= len {
        crate::fault::runtime_fault(&format!("Runtime error: array index {} out of bounds (len {})", idx, len));
    }
    let tag = (*arr).elem_tag;
    // Flat INTEGER arms: route through the small-int box cache (`lin_box_int32`/`_int64`), which
    // returns an immutable cached static for values in `[-128, 1024)` — no malloc per read. These
    // boxes carry no heap payload, so the get_tagged "caller owns a +1" contract is satisfied by a
    // cached-box-safe free (`lin_tagged_release`/`lin_tagged_free_box`), which no-ops on a static.
    // EVERY raw-`dealloc` caller of this fn was migrated to that before this change (crypto/fs/
    // string byte-truncation loops, lin_array_slice_tagged, the object.rs tests). The widening
    // arms preserve the EXACT prior boxing: small unsigned/signed sub-32-bit → TAG_INT32 via
    // box_int32; UInt32 → positive TAG_INT64 via box_int64. Float/UInt64 still allocate (no int
    // cache fits their tag), as does the tagged/default copy below.
    match tag {
        TAG_INT32 => {
            let v = *((*arr).data as *const i32).add(idx as usize);
            return crate::tagged::lin_box_int32(v) as *mut TaggedVal;
        }
        TAG_INT64 => {
            let v = *((*arr).data as *const i64).add(idx as usize);
            return crate::tagged::lin_box_int64(v) as *mut TaggedVal;
        }
        TAG_UINT8 => {
            let v = *((*arr).data as *const u8).add(idx as usize);
            return crate::tagged::lin_box_int32(v as i32) as *mut TaggedVal;
        }
        TAG_INT8 => {
            let v = *((*arr).data as *const i8).add(idx as usize);
            return crate::tagged::lin_box_int32(v as i32) as *mut TaggedVal;
        }
        TAG_UINT16 => {
            let v = *((*arr).data as *const u16).add(idx as usize);
            return crate::tagged::lin_box_int32(v as i32) as *mut TaggedVal;
        }
        TAG_INT16 => {
            let v = *((*arr).data as *const i16).add(idx as usize);
            return crate::tagged::lin_box_int32(v as i32) as *mut TaggedVal;
        }
        TAG_UINT32 => {
            // Zero-extend the u32 into a positive i64 box (matches the scalar boxing of
            // UInt32, which uses TAG_INT64-positive). A raw u32 may exceed i32 range, so
            // TAG_INT32 would render it signed — TAG_INT64 keeps it positive and exact.
            let v = *((*arr).data as *const u32).add(idx as usize);
            return crate::tagged::lin_box_int64(v as i64) as *mut TaggedVal;
        }
        SEALED_ARRAY_TAG => {
            // Stage 4c: a 0xFE element is a packed HEADER-LESS sealed-record payload of
            // `elem_stride` bytes. Allocate a fresh standalone sealed struct, copy the payload in,
            // retain heap fields, and return as TAG_RECORD — no intermediate LinMap.
            let payload = ((*arr).data as *const u8).add((idx as u64 * (*arr).elem_stride as u64) as usize);
            let out_tv = crate::sealed::sealed_elem_payload_to_record_box(
                payload,
                (*arr).elem_named_desc,
                (*arr).elem_stride as u32,
            );
            mark_element_of_frozen(arr, out_tv);
            debug_assert!(
                (*out_tv).tag == TAG_RECORD || (*out_tv).tag == TAG_NULL,
                "record element must be TAG_RECORD, never TAG_MAP (PERFORMANCE.md § Records are never string-keyed maps)"
            );
            return out_tv;
        }
        SEALED_PTR_ARRAY_TAG => {
            // Pointer-backed sealed-record array (0xFD): each slot is a `*mut u8` struct pointer.
            // Return the struct lazily as TAG_RECORD (retain + box) — no materialization.
            // lin_tagged_release on TAG_RECORD calls lin_sealed_release_self to balance.
            let sptr = *(((*arr).data as *const *mut u8).add(idx as usize));
            if sptr.is_null() {
                return crate::tagged::lin_box_null() as *mut TaggedVal;
            }
            // lin_box_record retains (+1 for the caller's owned box).
            let out_tv = crate::tagged::lin_box_record(sptr) as *mut TaggedVal;
            debug_assert!(
                (*out_tv).tag == TAG_RECORD || (*out_tv).tag == TAG_NULL,
                "record element must be TAG_RECORD, never TAG_MAP (PERFORMANCE.md § Records are never string-keyed maps)"
            );
            return out_tv;
        }
        TAG_BOOL => {
            let v = *((*arr).data as *const u8).add(idx as usize);
            return crate::tagged::lin_box_bool(u8::from(v != 0)) as *mut TaggedVal;
        }
        _ => {}
    }
    // Remaining arms allocate a fresh box (floats / UInt64 / tagged copy).
    let tv_layout = Layout::from_size_align_unchecked(
        std::mem::size_of::<TaggedVal>(),
        std::mem::align_of::<TaggedVal>(),
    );
    let tv = alloc(tv_layout) as *mut TaggedVal;
    match tag {
        TAG_FLOAT32 => {
            let v = *((*arr).data as *const f32).add(idx as usize);
            (*tv).tag = TAG_FLOAT32;
            (*tv)._pad = [0; 7];
            (*tv).payload = v.to_bits() as u64;
        }
        TAG_FLOAT64 => {
            let v = *((*arr).data as *const f64).add(idx as usize);
            (*tv).tag = TAG_FLOAT64;
            (*tv)._pad = [0; 7];
            (*tv).payload = v.to_bits();
        }
        TAG_UINT64 => {
            let v = *((*arr).data as *const u64).add(idx as usize);
            (*tv).tag = TAG_UINT64;
            (*tv)._pad = [0; 7];
            (*tv).payload = v;
        }
        _ => {
            // Tagged array: elem is already a LinArrayElem (16 bytes) = TaggedVal layout.
            let elem = (*arr).data.add(idx as usize);
            std::ptr::copy_nonoverlapping(elem as *const u8, tv as *mut u8, std::mem::size_of::<TaggedVal>());
            // Retain the inner payload so the caller owns a reference.
            crate::tagged::retain_tagged_payload_pub(&*tv);
        }
    }
    tv
}

/// A fresh list holding `arr[start..end]` (bounds clamped to the list) in the representation of `arr`,
/// converted to a flat buffer of `want_tag` elements when the source is stored differently (0xFF keeps
/// it as it is). Elements are retained, so the result and the source are independent.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_list_copy(arr: *const LinArray, start: i64, end: i64, want_tag: u8) -> *mut LinArray {
    if arr.is_null() {
        return if want_tag == 0xFF { lin_array_alloc(4) } else { alloc_flat(want_tag, 0) };
    }
    let len = (*arr).len as i64;
    let start = start.max(0).min(len);
    let end = end.max(start).min(len);
    let count = (end - start) as u64;
    let tag = (*arr).elem_tag;
    let out = match tag {
        0xFF => {
            let out = lin_array_alloc(count);
            append_tagged_slots(out, (*arr).data.add(start as usize), count as usize);
            (*out).elem_drop = (*arr).elem_drop;
            crate::shape::copy_list_shape(out, arr);
            out
        }
        SEALED_PTR_ARRAY_TAG => sealed_ptr_array_copy_range(arr, start as u64, end as u64),
        SEALED_ARRAY_TAG => sealed_packed_array_copy_range(arr, start as u64, end as u64),
        _ => {
            let out = alloc_flat(tag, count);
            let size = flat_elem_size_align(tag).0;
            std::ptr::copy_nonoverlapping(
                ((*arr).data as *const u8).add(start as usize * size),
                (*out).data as *mut u8,
                count as usize * size,
            );
            (*out).len = count;
            out
        }
    };
    if want_tag == 0xFF || (*out).elem_tag == want_tag {
        return out;
    }
    let flat = lin_array_as_flat(out, want_tag);
    lin_array_release(out);
    flat
}

/// The lists `arr[i..i + width]` for each `i` that has `width` elements (`width` at least 1), each
/// copied as [`lin_list_copy`] copies it.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_list_windows(arr: *const LinArray, width: i64, want_tag: u8) -> *mut LinArray {
    let len = if arr.is_null() { 0 } else { (*arr).len as i64 };
    let width = width.max(1);
    let count = (len - width + 1).max(0) as usize;
    let out = lin_array_alloc(count as u64);
    for i in 0..count {
        let window = lin_list_copy(arr, i as i64, i as i64 + width, want_tag);
        let slot = (*out).data.add(i) as *mut crate::tagged::TaggedVal;
        std::ptr::write(slot, crate::tagged::TaggedVal { tag: crate::tagged::TAG_ARRAY, _pad: [0; 7], payload: window as u64 });
        (*out).len = i as u64 + 1;
    }
    out
}

/// An empty flat list of `tag` elements with room for `cap` of them.
#[inline]
unsafe fn alloc_flat(tag: u8, cap: u64) -> *mut LinArray {
    let cap = cap.max(4);
    let (size, align) = flat_elem_size_align(tag);
    let out = alloc_header();
    (*out).refcount = 1;
    (*out).elem_tag = tag;
    (*out)._pad3 = [0; 3];
    (*out).len = 0;
    (*out).cap = cap;
    (*out).data = alloc(Layout::from_size_align_unchecked(size * cap as usize, align)) as *mut LinArrayElem;
    out
}

/// Append `count` tagged slots to a fresh tagged list with room for them, retaining each payload.
unsafe fn append_tagged_slots(out: *mut LinArray, src: *const LinArrayElem, count: usize) {
    let len = (*out).len as usize;
    debug_assert!(len + count <= (*out).cap as usize);
    let to = (*out).data.add(len);
    for i in 0..count {
        let slot = &*(src.add(i) as *const crate::tagged::TaggedVal);
        // Strings, the usual payload of such a list, are retained without a call.
        if slot.tag == crate::tagged::TAG_STR {
            crate::string::lin_string_inc_ref(slot.payload as *mut crate::string::LinString);
        } else {
            crate::tagged::retain_tagged_payload_pub(slot);
        }
        std::ptr::copy_nonoverlapping(src.add(i), to.add(i), 1);
    }
    (*out).len = (len + count) as u64;
}

/// A fresh list holding the elements of `arr` last to first, as [`lin_list_copy`] copies them.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_list_reversed(arr: *const LinArray, want_tag: u8) -> *mut LinArray {
    let out = lin_list_copy(arr, 0, i64::MAX, want_tag);
    reverse_unshared(out);
    out
}

/// Reverse a list nothing else holds: its slots are moved about without touching any count.
unsafe fn reverse_unshared(out: *mut LinArray) {
    let len = (*out).len as usize;
    let data = (*out).data as *mut u8;
    match (*out).elem_tag {
        0xFF => std::slice::from_raw_parts_mut(data as *mut [u64; 2], len).reverse(),
        SEALED_PTR_ARRAY_TAG => std::slice::from_raw_parts_mut(data as *mut *mut u8, len).reverse(),
        tag => match flat_elem_size_align(tag).0 {
            8 => std::slice::from_raw_parts_mut(data as *mut u64, len).reverse(),
            4 => std::slice::from_raw_parts_mut(data as *mut u32, len).reverse(),
            2 => std::slice::from_raw_parts_mut(data as *mut u16, len).reverse(),
            _ => std::slice::from_raw_parts_mut(data, len).reverse(),
        },
    }
}

/// The `_pad3[2]` bit of a list view, which is read-only and dropped by releasing the list it views.
pub(crate) const LIST_VIEW: u8 = 2;

/// A list header the caller provides, followed by the list whose elements it reads.
#[repr(C)]
pub struct ListView {
    list: LinArray,
    source: *mut LinArray,
}

/// The range `take`, `drop` or `slice` selects, without copying it: `out` becomes a list whose
/// elements are those of `arr`, holding one reference to `arr` and none to any element. The compiler
/// asks for one only where no list is written while it lives and it is not kept.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_list_view(out: *mut ListView, arr: *mut LinArray, kind: u8, n: i64, m: i64) -> *mut LinArray {
    if arr.is_null() {
        return lin_list_copy(arr, 0, 0, 0xFF);
    }
    let len = (*arr).len as i64;
    let (start, end) = range_bounds(kind, len, n, m);
    let start = start.max(0).min(len);
    let end = end.max(start).min(len);
    let width = match (*arr).elem_tag {
        0xFF => std::mem::size_of::<LinArrayElem>(),
        SEALED_PTR_ARRAY_TAG => std::mem::size_of::<*mut u8>(),
        SEALED_ARRAY_TAG => (*arr).elem_stride as usize,
        tag => flat_elem_size_align(tag).0,
    };
    crate::string::rc_inc!(arr as *mut u32);
    let view = &mut (*out).list;
    std::ptr::copy_nonoverlapping(arr, view, 1);
    view.refcount = 1;
    view._pad3[2] = LIST_VIEW | ((*arr)._pad3[2] & FROZEN_LIST);
    view.len = (end - start) as u64;
    view.cap = (end - start) as u64;
    view.data = ((*arr).data as *mut u8).add(start as usize * width) as *mut LinArrayElem;
    view.front = 0;
    (*out).source = arr;
    view
}

/// The bounds `take(arr, n)` (kind 1), `drop(arr, n)` (2), `slice(arr, n, m)` (3) or `arr` itself (0)
/// selects, before clamping to the list.
fn range_bounds(kind: u8, len: i64, n: i64, m: i64) -> (i64, i64) {
    match kind {
        1 => (0, n),
        2 => (n, len),
        3 => (if n < 0 { len.saturating_add(n) } else { n }, if m < 0 { len.saturating_add(m) } else { m }),
        _ => (0, len),
    }
}

/// A fresh list of a range of `a` followed by a range of `b` (none when `b_kind` is 4), reversed when
/// asked: the one-allocation form of `concat(a.drop(n), b.take(m)).reverse()` and its parts.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_list_joined(
    a: *const LinArray, a_kind: u8, a_n: i64, a_m: i64,
    b: *const LinArray, b_kind: u8, b_n: i64, b_m: i64,
    reversed: u8, want_tag: u8,
) -> *mut LinArray {
    let clamped = |arr: *const LinArray, kind: u8, n: i64, m: i64| {
        let len = if arr.is_null() || kind == 4 { 0 } else { (*arr).len as i64 };
        let (start, end) = range_bounds(kind, len, n, m);
        let start = start.max(0).min(len);
        (start as usize, end.max(start).min(len) as usize)
    };
    let parts = [(a, clamped(a, a_kind, a_n, a_m)), (b, clamped(b, b_kind, b_n, b_m))];
    let flat = |arr: *const LinArray| arr.is_null() || (*arr).elem_tag == want_tag;
    let out = if want_tag != 0xFF && flat(a) && (b_kind == 4 || flat(b)) {
        let total: usize = parts.iter().map(|(_, (start, end))| end - start).sum();
        let out = alloc_flat(want_tag, total as u64);
        let size = flat_elem_size_align(want_tag).0;
        let mut at = 0;
        for (arr, (start, end)) in parts {
            if end > start {
                std::ptr::copy_nonoverlapping(
                    ((*arr).data as *const u8).add(start * size),
                    ((*out).data as *mut u8).add(at * size),
                    (end - start) * size,
                );
                at += end - start;
            }
        }
        (*out).len = total as u64;
        out
    } else {
        let copy = |(arr, (start, end)): (*const LinArray, (usize, usize))| {
            lin_list_copy(arr, start as i64, end as i64, want_tag)
        };
        let out = copy(parts[0]);
        if b_kind == 4 {
            out
        } else {
            let rest = copy(parts[1]);
            let out = if want_tag == 0xFF && (*out).elem_tag == 0xFF {
                append_tagged(out, rest);
                out
            } else if want_tag == 0xFF {
                let both = lin_array_alloc(((*out).len + (*rest).len).max(4));
                append_tagged(both, out);
                append_tagged(both, rest);
                lin_array_release(out);
                both
            } else {
                // Both copies are flat now.
                let joined = lin_list_joined(out, 0, 0, 0, rest, 0, 0, 0, 0, want_tag);
                lin_array_release(out);
                joined
            };
            lin_array_release(rest);
            out
        }
    };
    if reversed != 0 {
        reverse_unshared(out);
    }
    out
}

/// Build a tagged LinArray containing elements from arr[start..end] (for rest patterns).
/// Handles both flat and tagged source arrays.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_slice_tagged(arr: *const LinArray, start: i64, end: i64) -> *mut LinArray {
    let len = (*arr).len as i64;
    let start = start.max(0).min(len);
    let end = end.max(start).min(len);
    let count = (end - start) as u64;
    let out = lin_array_alloc(count.max(4));
    for i in 0..count as i64 {
        let tv = lin_array_get_tagged(arr, start + i);
        // Push into tagged output array
        let out_len = (*out).len;
        let out_cap = (*out).cap;
        if out_len == out_cap {
            let new_cap = out_cap * 2;
            let old_layout = array_elem_layout(out_cap);
            let new_layout = array_elem_layout(new_cap);
            (*out).data = std::alloc::realloc((*out).data as *mut u8, old_layout, new_layout.size()) as *mut LinArrayElem;
            (*out).cap = new_cap;
        }
        let slot = (*out).data.add(out_len as usize);
        std::ptr::copy_nonoverlapping(tv as *const u8, slot as *mut u8, std::mem::size_of::<crate::tagged::TaggedVal>());
        (*out).len = out_len + 1;
        // Free only the box SHELL — the 16 bytes (incl. any retained inner payload) were copied
        // wholesale into the output slot, so the inner ref transfers there; the shell is ours to
        // reclaim. lin_tagged_free_box is cached-box-safe (the flat-int arms may return an
        // immutable cached static, which must never be freed) and frees only the shell.
        crate::tagged::lin_tagged_free_box(tv as *mut u8);
    }
    crate::shape::copy_list_shape(out, arr);
    out
}

/// A new list of `arr`'s elements, each retagged by `lin_tagged_retag`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_retag(arr: *const LinArray, retags: u64) -> *mut LinArray {
    let len = if arr.is_null() { 0 } else { (*arr).len };
    let out = lin_array_alloc(len.max(1));
    for i in 0..len as i64 {
        let held = lin_array_get_tagged(arr, i);
        let wanted = crate::tagged::lin_tagged_retag(held as *const u8, retags);
        lin_push_dyn(out, wanted as *const crate::tagged::TaggedVal);
        crate::tagged::lin_tagged_release(wanted);
        crate::tagged::lin_tagged_release(held as *mut u8);
    }
    out
}

/// Read element `i` of any numeric-bearing array (flat scalar or tagged) as `(int, float, is_float)`.
unsafe fn array_elem_num(arr: *const LinArray, i: usize) -> (i128, f64, bool) {
    use crate::tagged::*;
    let d = (*arr).data as *const u8;
    match (*arr).elem_tag {
        TAG_INT8 => (*(d as *const i8).add(i) as i128, 0.0, false),
        TAG_UINT8 => (*d.add(i) as i128, 0.0, false),
        TAG_INT16 => (*(d as *const i16).add(i) as i128, 0.0, false),
        TAG_UINT16 => (*(d as *const u16).add(i) as i128, 0.0, false),
        TAG_INT32 => (*(d as *const i32).add(i) as i128, 0.0, false),
        TAG_UINT32 => (*(d as *const u32).add(i) as i128, 0.0, false),
        TAG_INT64 => (*(d as *const i64).add(i) as i128, 0.0, false),
        TAG_UINT64 => (*(d as *const u64).add(i) as i128, 0.0, false),
        TAG_FLOAT32 => (0, *(d as *const f32).add(i) as f64, true),
        TAG_FLOAT64 => (0, *(d as *const f64).add(i), true),
        _ => {
            let tv = (*arr).data.add(i) as *const TaggedVal;
            match (*tv).tag {
                TAG_INT32 => ((*tv).payload as i32 as i128, 0.0, false),
                TAG_FLOAT32 => (0, f32::from_bits((*tv).payload as u32) as f64, true),
                TAG_FLOAT64 => (0, f64::from_bits((*tv).payload), true),
                TAG_UINT64 => ((*tv).payload as i128, 0.0, false),
                _ => ((*tv).payload as i64 as i128, 0.0, false),
            }
        }
    }
}

/// Appends `src` to the flat number array `dst` whose element type differs, converting each element.
#[cold]
unsafe fn append_converted(dst: *mut LinArray, src: *const LinArray) {
    use crate::tagged::*;
    if (*dst).elem_tag == TAG_BOOL {
        for k in 0..(*src).len as usize {
            let elem = array_elem_as_tagged(src, k);
            if elem.tag != TAG_BOOL {
                crate::shape::Misfit::Value(None).fault("list");
            }
            lin_flat_array_push_bool(dst, elem.payload as u8);
        }
        return;
    }
    for k in 0..(*src).len as usize {
        let (int, float, is_float) = array_elem_num(src, k);
        match (*dst).elem_tag {
            TAG_INT8 => lin_flat_array_push_i8(dst, if is_float { float as i8 } else { int as i8 }),
            TAG_UINT8 => lin_flat_array_push_u8(dst, if is_float { float as u8 } else { int as u8 }),
            TAG_INT16 => lin_flat_array_push_i16(dst, if is_float { float as i16 } else { int as i16 }),
            TAG_UINT16 => lin_flat_array_push_u16(dst, if is_float { float as u16 } else { int as u16 }),
            TAG_INT32 => lin_flat_array_push_i32(dst, if is_float { float as i32 } else { int as i32 }),
            TAG_UINT32 => lin_flat_array_push_u32(dst, if is_float { float as u32 } else { int as u32 }),
            TAG_INT64 => lin_flat_array_push_i64(dst, if is_float { float as i64 } else { int as i64 }),
            TAG_UINT64 => lin_flat_array_push_u64(dst, if is_float { float as u64 } else { int as u64 }),
            TAG_FLOAT32 => lin_flat_array_push_f32(dst, if is_float { float as f32 } else { int as f32 }),
            _ => lin_flat_array_push_f64(dst, if is_float { float } else { int as f64 }),
        }
    }
}

/// Slice `arr[start..end]` into an array with the REQUESTED physical layout `req_tag`
/// (a flat-scalar element tag, or 0xFF for tagged). Checks the source's real `elem_tag`:
/// same flat tag -> raw flat slice; tagged request -> tagged slice (handles any source);
/// otherwise the elements are converted into a freshly built flat array of `req_tag`.
/// Used by `...rest` bindings so the result always matches the static type.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_slice_as(arr: *const LinArray, start: i64, end: i64, req_tag: u8) -> *mut LinArray {
    use crate::tagged::*;
    if req_tag == 0xFF || !matches!(req_tag, TAG_INT8 | TAG_UINT8 | TAG_INT16 | TAG_UINT16 | TAG_INT32
        | TAG_UINT32 | TAG_INT64 | TAG_UINT64 | TAG_FLOAT32 | TAG_FLOAT64)
    {
        return lin_array_slice_tagged(arr, start, end);
    }
    if (*arr).elem_tag == req_tag {
        return match req_tag {
            TAG_INT8 => lin_flat_array_slice_i8(arr, start, end),
            TAG_UINT8 => lin_flat_array_slice_u8(arr, start, end),
            TAG_INT16 => lin_flat_array_slice_i16(arr, start, end),
            TAG_UINT16 => lin_flat_array_slice_u16(arr, start, end),
            TAG_INT32 => lin_flat_array_slice_i32(arr, start, end),
            TAG_UINT32 => lin_flat_array_slice_u32(arr, start, end),
            TAG_INT64 => lin_flat_array_slice_i64(arr, start, end),
            TAG_UINT64 => lin_flat_array_slice_u64(arr, start, end),
            TAG_FLOAT32 => lin_flat_array_slice_f32(arr, start, end),
            _ => lin_flat_array_slice_f64(arr, start, end),
        };
    }
    let len = (*arr).len as i64;
    let start = start.max(0).min(len);
    let end = end.max(start).min(len);
    let count = (end - start) as u64;
    let out = match req_tag {
        TAG_INT8 => lin_flat_array_alloc_i8(count),
        TAG_UINT8 => lin_flat_array_alloc_u8(count),
        TAG_INT16 => lin_flat_array_alloc_i16(count),
        TAG_UINT16 => lin_flat_array_alloc_u16(count),
        TAG_INT32 => lin_flat_array_alloc_i32(count),
        TAG_UINT32 => lin_flat_array_alloc_u32(count),
        TAG_INT64 => lin_flat_array_alloc_i64(count),
        TAG_UINT64 => lin_flat_array_alloc_u64(count),
        TAG_FLOAT32 => lin_flat_array_alloc_f32(count),
        _ => lin_flat_array_alloc_f64(count),
    };
    for k in 0..count as usize {
        let (iv, fv, is_f) = array_elem_num(arr, start as usize + k);
        let d = (*out).data as *mut u8;
        match req_tag {
            TAG_INT8 => *(d as *mut i8).add(k) = if is_f { fv as i8 } else { iv as i8 },
            TAG_UINT8 => *d.add(k) = if is_f { fv as u8 } else { iv as u8 },
            TAG_INT16 => *(d as *mut i16).add(k) = if is_f { fv as i16 } else { iv as i16 },
            TAG_UINT16 => *(d as *mut u16).add(k) = if is_f { fv as u16 } else { iv as u16 },
            TAG_INT32 => *(d as *mut i32).add(k) = if is_f { fv as i32 } else { iv as i32 },
            TAG_UINT32 => *(d as *mut u32).add(k) = if is_f { fv as u32 } else { iv as u32 },
            TAG_INT64 => *(d as *mut i64).add(k) = if is_f { fv as i64 } else { iv as i64 },
            TAG_UINT64 => *(d as *mut u64).add(k) = if is_f { fv as u64 } else { iv as u64 },
            TAG_FLOAT32 => *(d as *mut f32).add(k) = if is_f { fv as f32 } else { iv as f32 },
            _ => *(d as *mut f64).add(k) = if is_f { fv } else { iv as f64 },
        }
    }
    (*out).len = count;
    out
}

/// Polymorphic slice: dispatch on the array's runtime `elem_tag` and call the
/// matching typed slice fn. Preserves element type (a UInt8[] yields a UInt8[],
/// an Int32[] yields an Int32[], a tagged AnyVal[] yields an AnyVal[]). Backs the
/// std/array `slice` export and (re-exported) std/bytes `slice`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_slice_dyn(arr: *const u8, start: i64, end: i64) -> *mut u8 {
    use crate::tagged::*;
    if arr.is_null() {
        return alloc_tagged(TAG_ARRAY, lin_array_alloc(4) as u64);
    }
    // `AnyVal` arrays cross the FFI boundary as a TaggedVal*(Array); a raw LinArray*
    // can also arrive from typed array params. Unwrap to the inner LinArray*.
    let lin_arr = crate::tagged::list_arg(arr);
    let out: *mut LinArray = match (*lin_arr).elem_tag {
        0xFF => lin_array_slice_tagged(lin_arr, start, end),
        SEALED_PTR_ARRAY_TAG | SEALED_ARRAY_TAG => {
            let len = (*lin_arr).len as i64;
            let start = start.max(0).min(len);
            let end = end.max(start).min(len);
            if (*lin_arr).elem_tag == SEALED_PTR_ARRAY_TAG {
                sealed_ptr_array_copy_range(lin_arr, start as u64, end as u64)
            } else {
                sealed_packed_array_copy_range(lin_arr, start as u64, end as u64)
            }
        }
        TAG_INT32 => lin_flat_array_slice_i32(lin_arr, start, end),
        TAG_INT64 => lin_flat_array_slice_i64(lin_arr, start, end),
        TAG_FLOAT32 => lin_flat_array_slice_f32(lin_arr, start, end),
        TAG_FLOAT64 => lin_flat_array_slice_f64(lin_arr, start, end),
        TAG_UINT8 => lin_flat_array_slice_u8(lin_arr, start, end),
        TAG_INT8 => lin_flat_array_slice_i8(lin_arr, start, end),
        TAG_UINT16 => lin_flat_array_slice_u16(lin_arr, start, end),
        TAG_INT16 => lin_flat_array_slice_i16(lin_arr, start, end),
        TAG_UINT32 => lin_flat_array_slice_u32(lin_arr, start, end),
        TAG_UINT64 => lin_flat_array_slice_u64(lin_arr, start, end),
        TAG_BOOL => lin_flat_array_slice_bool(lin_arr, start, end),
        // Unknown tag: fall back to a tagged slice (treats elements as 16-byte TaggedVals).
        _ => lin_array_slice_tagged(lin_arr, start, end),
    };
    // Return an AnyVal value: TaggedVal*(Array) wrapping the result.
    alloc_tagged(TAG_ARRAY, out as u64)
}

/// Copy all elements from `src` into `dst` (tagged arrays only), MOVING each element's
/// 16-byte `TaggedVal` without retaining its payload. The caller must own the moved-from
/// elements and not release them afterwards (e.g. `concat_dyn`'s widened-flat temp, whose
/// boxes are transferred to `dst` and whose array struct is then freed by `lin_array_free`
/// — which frees only the struct + data buffer, never the element payloads). Using this on
/// a borrowed source that stays live double-counts and leads to a use-after-free; use
/// `lin_array_concat_into_retaining` for that case.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_concat_into(dst: *mut LinArray, src: *const LinArray) {
    if src.is_null() { return; }
    let src_len = (*src).len as usize;
    for i in 0..src_len {
        let elem = (*src).data.add(i);
        lin_array_push_tagged(dst, elem as *const u8);
    }
}

/// Copy all elements from a BORROWED `src` into `dst` (tagged arrays only), RETAINING each
/// element's heap payload so `dst` and `src` are independent owners. This is the correct
/// primitive when `src` stays alive after the copy (e.g. `concat(a, b)` where `a`/`b` are the
/// caller's still-owned arrays). Without the retain, both arrays reference the same payload at
/// one refcount, and freeing either frees the shared payload out from under the other —
/// observable as heap corruption when concatenating fresh (non-interned) strings/objects.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_concat_into_retaining(dst: *mut LinArray, src: *const LinArray) {
    if src.is_null() { return; }
    let src_len = (*src).len as usize;
    for i in 0..src_len {
        let elem = (*src).data.add(i);
        // Retain the payload before the move-copy so dst is an independent owner.
        // LinArrayElem and TaggedVal share the same {tag, payload} layout (push_tagged
        // raw-copies the 16 bytes between them), so the reinterpret is sound.
        crate::tagged::retain_tagged_payload_pub(&*(elem as *const crate::tagged::TaggedVal));
        lin_array_push_tagged(dst, elem as *const u8);
    }
}

/// Append every element of `src`, of any representation, to the tagged array `out`: the one
/// implementation behind `concat` and a list spread.
unsafe fn append_tagged(out: *mut LinArray, src: *const LinArray) {
    use crate::tagged::*;
    if src.is_null() { return; }
    let et = (*src).elem_tag;
    if et == 0xFF {
        // Borrowed tagged source — retain each element so `out` owns its own references.
        let count = (*src).len as usize;
        // The block copy needs the room up front, and checks nothing against an element type.
        if (*out).len as usize + count <= (*out).cap as usize && !needs_conforming(out) && (*out)._pad3[2] == 0 {
            append_tagged_slots(out, (*src).data, count);
        } else {
            lin_array_concat_into_retaining(out, src);
        }
        return;
    }
    if et == SEALED_ARRAY_TAG || et == SEALED_PTR_ARRAY_TAG {
        append_sealed_boxed(out, src);
        return;
    }
    let widened: *mut LinArray = match et {
        TAG_INT32   => lin_flat_to_tagged_i32(src),
        TAG_INT64   => lin_flat_to_tagged_i64(src),
        TAG_FLOAT32 => lin_flat_to_tagged_f32(src),
        TAG_FLOAT64 => lin_flat_to_tagged_f64(src),
        TAG_UINT8   => lin_flat_to_tagged_u8(src),
        TAG_INT8    => lin_flat_to_tagged_i8(src),
        TAG_UINT16  => lin_flat_to_tagged_u16(src),
        TAG_INT16   => lin_flat_to_tagged_i16(src),
        TAG_UINT32  => lin_flat_to_tagged_u32(src),
        TAG_UINT64  => lin_flat_to_tagged_u64(src),
        TAG_BOOL    => lin_flat_to_tagged_bool(src),
        _ => { lin_array_concat_into_retaining(out, src); return; }
    };
    // `widened` is a fresh +1 temp whose boxed scalars are MOVED into `out`; freeing it
    // drops only the struct + buffer (never the element payloads), so this stays a move.
    lin_array_concat_into(out, widened);
    lin_array_free(widened);
}

/// Concatenate `a ++ b`, PRESERVING a flat element representation when both inputs are
/// flat arrays of the same element type. Mirrors `lin_array_slice_dyn`: the pure-Lin
/// `concat` allocated a tagged result (lin_array_allocate), so concatenating two flat
/// `UInt8[]` produced a tagged array — `c[i]` read correctly via the elem_tag-aware get,
/// but byte-level consumers (`u32FromBe`, fs write, FFI) that read `(*arr).data as *const
/// u8` saw 16-byte TaggedVal elements instead of packed bytes. When the two arrays share a
/// flat `elem_tag`, build a flat result of that type; otherwise fall back to a tagged
/// concat. Inputs cross the boundary as `AnyVal` (TaggedVal*(Array)) or raw `LinArray*`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_concat_dyn(a: *const u8, b: *const u8) -> *mut u8 {
    use crate::tagged::*;
    let la = crate::tagged::list_arg(a);
    let lb = crate::tagged::list_arg(b);
    let ta = if la.is_null() { 0xFF } else { (*la).elem_tag };
    let tb = if lb.is_null() { 0xFF } else { (*lb).elem_tag };
    let total = (if la.is_null() { 0 } else { (*la).len }) + (if lb.is_null() { 0 } else { (*lb).len });

    // Both flat and same element type → flat result of that type.
    if ta == tb && ta != 0xFF {
        // (alloc_fn, concat_into_fn) for the shared flat element tag.
        macro_rules! flat_cat {
            ($alloc:ident, $cat:ident) => {{
                let out = $alloc(total.max(1));
                if !la.is_null() { $cat(out, la); }
                if !lb.is_null() { $cat(out, lb); }
                return alloc_tagged(TAG_ARRAY, out as u64);
            }};
        }
        match ta {
            TAG_INT32   => flat_cat!(lin_flat_array_alloc_i32, lin_flat_array_concat_into_i32),
            TAG_INT64   => flat_cat!(lin_flat_array_alloc_i64, lin_flat_array_concat_into_i64),
            TAG_FLOAT32 => flat_cat!(lin_flat_array_alloc_f32, lin_flat_array_concat_into_f32),
            TAG_FLOAT64 => flat_cat!(lin_flat_array_alloc_f64, lin_flat_array_concat_into_f64),
            TAG_UINT8   => flat_cat!(lin_flat_array_alloc_u8,  lin_flat_array_concat_into_u8),
            TAG_INT8    => flat_cat!(lin_flat_array_alloc_i8,  lin_flat_array_concat_into_i8),
            TAG_UINT16  => flat_cat!(lin_flat_array_alloc_u16, lin_flat_array_concat_into_u16),
            TAG_INT16   => flat_cat!(lin_flat_array_alloc_i16, lin_flat_array_concat_into_i16),
            TAG_UINT32  => flat_cat!(lin_flat_array_alloc_u32, lin_flat_array_concat_into_u32),
            TAG_UINT64  => flat_cat!(lin_flat_array_alloc_u64, lin_flat_array_concat_into_u64),
            TAG_BOOL    => flat_cat!(lin_flat_array_alloc_bool, lin_flat_array_concat_into_bool),
            _ => {} // unknown flat tag: fall through to the tagged path
        }
    }

    // Mixed or tagged element types → tagged result. A flat source is first widened to a
    // tagged array (lin_flat_to_tagged_* boxes its raw scalars) so concat_into can copy
    // its elements as TaggedVals; a tagged source is appended directly.
    let out = lin_array_alloc(total.max(4));
    append_tagged(out, la);
    append_tagged(out, lb);
    if !la.is_null() && !lb.is_null() && crate::shape::list_shape(la) == crate::shape::list_shape(lb) {
        crate::shape::copy_list_shape(out, la);
    }
    alloc_tagged(TAG_ARRAY, out as u64)
}

/// Append every element of a SEALED (0xFE inline / 0xFD pointer-backed) record array `src` to the
/// TAGGED array `dst`, as boxed records. The raw slots must never be copied as 16-byte TaggedVals (the
/// packed layout is not that); `lin_array_get_tagged` materializes each element into a fresh owned box
/// whose inner ownership MOVES into `dst` (`lin_array_push_tagged`), then only the shell is freed.
/// `src` stays alive and untouched.
unsafe fn append_sealed_boxed(dst: *mut LinArray, src: *const LinArray) {
    for i in 0..(*src).len as i64 {
        let boxed = lin_array_get_tagged(src, i) as *mut u8;
        lin_array_push_tagged(dst, boxed);
        crate::tagged::lin_tagged_free_box(boxed);
    }
}

/// Append every element of `src` to `dst`, a pointer-backed sealed-record array built for an array literal
/// with a spread. `src` stays alive and `dst` takes its own reference to each element.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sealed_ptr_array_spread_into(dst: *mut LinArray, src: *const LinArray) {
    if src.is_null() || dst.is_null() { return; }
    copy_all_retaining(dst, src);
}

/// Append all elements of `src` into `dst` (a tagged array built by `lin_array_alloc`),
/// handling both flat-scalar and tagged source arrays. For a flat source, scalars are widened
/// to TaggedVal and retained; for a tagged source, each element's heap payload is retained.
/// `src` stays alive after the call — both `dst` and `src` own independent references.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_spread_into(dst: *mut LinArray, src: *const LinArray) {
    if dst.is_null() { return; }
    append_tagged(dst, src);
}

/// Append `item` to the end of `arr`, returning a NEW array. Prepend puts it first.
/// Both PRESERVE the input's representation: a flat array of element tag T stays flat
/// (the item is coerced into T via `lin_push_dyn`); a tagged/`AnyVal` array stays tagged
/// (each copied element AND the item are RETAINED into the result, so the result owns its
/// own +1 reference to every heap payload). Inputs are BORROWED: `arr` is not consumed and
/// `item` is not consumed.
///
/// Unlike `lin_array_concat_into`/`lin_array_concat_dyn` (which copy tagged elements WITHOUT
/// retaining and so rely on a steal-the-reference discipline at the call boundary), this path
/// retains every tagged element it copies. That makes append/prepend RC-self-contained: the
/// returned array can be released independently of `arr`/`item` with no over- or under-release,
/// even when the elements are fresh (non-interned) heap values.
/// Allocate a fresh result array matching `src`'s element representation, sized for
/// `src.len + 1` (the appended/prepended item). A flat source yields a flat result of the
/// same `elem_tag`; a tagged/null source yields a tagged result.
unsafe fn alloc_like(src: *const LinArray, extra: u64) -> *mut LinArray {
    use crate::tagged::*;
    let et = if src.is_null() { 0xFF } else { (*src).elem_tag };
    let cap = (if src.is_null() { 0 } else { (*src).len }) + extra;
    // Sealed-record sources must yield a sealed (0xFD) result: `lin_push_dyn` packs into the destination by its `elem_tag`, and a tagged result
    // would be read back with the sealed layout (#182).
    // A 0xFE source (only ever frozen/immutable, or a detached copy) yields a MUTABLE 0xFD result:
    // sealed `push` and `IndexSet` always use the pointer-backed (8-byte slot) write paths, which
    // would corrupt a fresh 0xFE (stride-sized slot) buffer.
    if et == SEALED_ARRAY_TAG || et == SEALED_PTR_ARRAY_TAG {
        let out = lin_sealed_ptr_array_alloc_with(cap, (*src).elem_named_desc, (*src).elem_desc);
        if et == SEALED_PTR_ARRAY_TAG {
            (*out).elem_drop = (*src).elem_drop;
        }
        return out;
    }
    match et {
        TAG_INT32   => lin_flat_array_alloc_i32(cap.max(1)),
        TAG_INT64   => lin_flat_array_alloc_i64(cap.max(1)),
        TAG_FLOAT32 => lin_flat_array_alloc_f32(cap.max(1)),
        TAG_FLOAT64 => lin_flat_array_alloc_f64(cap.max(1)),
        TAG_UINT8   => lin_flat_array_alloc_u8(cap.max(1)),
        TAG_INT8    => lin_flat_array_alloc_i8(cap.max(1)),
        TAG_UINT16  => lin_flat_array_alloc_u16(cap.max(1)),
        TAG_INT16   => lin_flat_array_alloc_i16(cap.max(1)),
        TAG_UINT32  => lin_flat_array_alloc_u32(cap.max(1)),
        TAG_UINT64  => lin_flat_array_alloc_u64(cap.max(1)),
        TAG_BOOL    => lin_flat_array_alloc_bool(cap.max(1)),
        _           => {
            let out = lin_array_alloc(cap.max(4));
            if et == 0xFF && !src.is_null() {
                (*out).elem_drop = (*src).elem_drop;
            }
            out
        }
    }
}

/// Copy every element of `src` into `out`. For a flat `src` this is a raw scalar byte copy
/// (no RC); for a tagged `src` each element is pushed via `lin_push_dyn`, which RETAINS the
/// inner heap payload so `out` owns its own reference. `out` must already match `src`'s
/// representation (see `alloc_like`).
unsafe fn copy_all_retaining(out: *mut LinArray, src: *const LinArray) {
    use crate::tagged::*;
    if src.is_null() { return; }
    match (*src).elem_tag {
        TAG_INT32   => lin_flat_array_concat_into_i32(out, src),
        TAG_INT64   => lin_flat_array_concat_into_i64(out, src),
        TAG_FLOAT32 => lin_flat_array_concat_into_f32(out, src),
        TAG_FLOAT64 => lin_flat_array_concat_into_f64(out, src),
        TAG_UINT8   => lin_flat_array_concat_into_u8(out, src),
        TAG_INT8    => lin_flat_array_concat_into_i8(out, src),
        TAG_UINT16  => lin_flat_array_concat_into_u16(out, src),
        TAG_INT16   => lin_flat_array_concat_into_i16(out, src),
        TAG_UINT32  => lin_flat_array_concat_into_u32(out, src),
        TAG_UINT64  => lin_flat_array_concat_into_u64(out, src),
        TAG_BOOL    => lin_flat_array_concat_into_bool(out, src),
        SEALED_PTR_ARRAY_TAG if (*out).elem_tag == SEALED_PTR_ARRAY_TAG && crate::sealed::named_desc_same((*out).elem_named_desc, (*src).elem_named_desc) => {
            let len = (*src).len as usize;
            let from = (*src).data as *const *mut u8;
            let mut done = 0;
            // With room for every slot, each record up to the first empty one needs only its
            // reference taken.
            if (*out).len + len as u64 <= (*out).cap {
                let to = ((*out).data as *mut *mut u8).add((*out).len as usize);
                done = crate::memory::retain_run(from, to, len);
                #[cfg(feature = "shared-rc")]
                for i in 0..done {
                    seal_shell_if_immortal(out, *to.add(i));
                }
                (*out).len += done as u64;
            }
            for i in done..len {
                let sptr = *from.add(i);
                if sptr.is_null() {
                    let boxed = lin_array_get_tagged(src, i as i64);
                    lin_push_dyn(out, boxed as *const TaggedVal);
                    lin_tagged_release(boxed as *mut u8);
                } else {
                    lin_sealed_ptr_array_push(out, sptr);
                }
            }
        }
        SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG => {
            // Sealed-record source (#182): box each element as an owned TAG_RECORD and push it
            // into the same-layout `out` (lin_push_dyn retains/packs; we release our box).
            let len = (*src).len as usize;
            for i in 0..len {
                let boxed = lin_array_get_tagged(src, i as i64);
                lin_push_dyn(out, boxed as *const TaggedVal);
                lin_tagged_release(boxed as *mut u8);
            }
        }
        _ => {
            // Tagged source: push each element via lin_push_dyn (copies + retains payload).
            let len = (*src).len as usize;
            for i in 0..len {
                let elem = (*src).data.add(i) as *const TaggedVal;
                lin_push_dyn(out, elem);
            }
        }
    }
}

/// `arr ++ [item]` — append `item` at the end, preserving representation. See the doc above.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_append_dyn(arr: *const u8, item: *const u8) -> *mut u8 {
    use crate::tagged::*;
    let src = crate::tagged::list_arg(arr);
    let out = alloc_like(src, 1);
    copy_all_retaining(out, src);
    // lin_push_dyn coerces `item` into a flat element (no RC) or copies+retains it for a
    // tagged result — exactly the per-representation handling we want.
    lin_push_dyn(out, item as *const TaggedVal);
    alloc_tagged(TAG_ARRAY, out as u64)
}

/// `[item] ++ arr` — prepend `item` at the front, preserving representation. See the doc above.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_prepend_dyn(arr: *const u8, item: *const u8) -> *mut u8 {
    use crate::tagged::*;
    let src = crate::tagged::list_arg(arr);
    let out = alloc_like(src, 1);
    lin_push_dyn(out, item as *const TaggedVal);
    copy_all_retaining(out, src);
    alloc_tagged(TAG_ARRAY, out as u64)
}

/// Copy all i32 elements from `src` flat array into `dst` flat array.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flat_array_concat_into_i32(dst: *mut LinArray, src: *const LinArray) {
    if src.is_null() { return; }
    if (*src).elem_tag != crate::tagged::TAG_INT32 {
        return append_converted(dst, src);
    }
    let src_len = (*src).len as usize;
    let src_data = (*src).data as *const i32;
    let len = (*dst).len as usize;
    if len + src_len <= (*dst).cap as usize {
        std::ptr::copy_nonoverlapping(src_data, ((*dst).data as *mut i32).add(len), src_len);
        (*dst).len = (len + src_len) as u64;
        return;
    }
    for i in 0..src_len {
        lin_flat_array_push_i32(dst, *src_data.add(i));
    }
}

/// Copy all i64 elements from `src` flat array into `dst` flat array.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flat_array_concat_into_i64(dst: *mut LinArray, src: *const LinArray) {
    if src.is_null() { return; }
    if (*src).elem_tag != crate::tagged::TAG_INT64 {
        return append_converted(dst, src);
    }
    let src_len = (*src).len as usize;
    let src_data = (*src).data as *const i64;
    let len = (*dst).len as usize;
    if len + src_len <= (*dst).cap as usize {
        std::ptr::copy_nonoverlapping(src_data, ((*dst).data as *mut i64).add(len), src_len);
        (*dst).len = (len + src_len) as u64;
        return;
    }
    for i in 0..src_len {
        lin_flat_array_push_i64(dst, *src_data.add(i));
    }
}

/// Copy all f32 elements from `src` flat array into `dst` flat array.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flat_array_concat_into_f32(dst: *mut LinArray, src: *const LinArray) {
    if src.is_null() { return; }
    if (*src).elem_tag != crate::tagged::TAG_FLOAT32 {
        return append_converted(dst, src);
    }
    let src_len = (*src).len as usize;
    let src_data = (*src).data as *const f32;
    let len = (*dst).len as usize;
    if len + src_len <= (*dst).cap as usize {
        std::ptr::copy_nonoverlapping(src_data, ((*dst).data as *mut f32).add(len), src_len);
        (*dst).len = (len + src_len) as u64;
        return;
    }
    for i in 0..src_len {
        lin_flat_array_push_f32(dst, *src_data.add(i));
    }
}

/// Copy all f64 elements from `src` flat array into `dst` flat array.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flat_array_concat_into_f64(dst: *mut LinArray, src: *const LinArray) {
    if src.is_null() { return; }
    if (*src).elem_tag != crate::tagged::TAG_FLOAT64 {
        return append_converted(dst, src);
    }
    let src_len = (*src).len as usize;
    let src_data = (*src).data as *const f64;
    let len = (*dst).len as usize;
    if len + src_len <= (*dst).cap as usize {
        std::ptr::copy_nonoverlapping(src_data, ((*dst).data as *mut f64).add(len), src_len);
        (*dst).len = (len + src_len) as u64;
        return;
    }
    for i in 0..src_len {
        lin_flat_array_push_f64(dst, *src_data.add(i));
    }
}

/// Load element `i` of `arr` into a `TaggedVal` (by value, no heap allocation), handling
/// BOTH tagged arrays (`elem_tag == 0xFF`, elements already laid out as TaggedVal) and flat
/// scalar arrays (raw i8/i16/i32/i64/f32/f64/bool elements). Used by `lin_array_eq` so it can
/// compare any array — including flat ones reached by recursion through a nested heap array.
pub(crate) unsafe fn array_elem_as_tagged(arr: *const LinArray, i: usize) -> crate::tagged::TaggedVal {
    use crate::tagged::*;
    let mut tv: TaggedVal = std::mem::zeroed();
    let et = (*arr).elem_tag;
    if et == 0xFF {
        // Tagged element: copy the in-place TaggedVal-layout element directly.
        let elem = (*arr).data.add(i) as *const TaggedVal;
        return *elem;
    }
    // Flat scalar element: read the raw value of the right width and box it inline.
    match et {
        TAG_INT32 => { tv.tag = TAG_INT32; tv.payload = (*((*arr).data as *const i32).add(i)) as i64 as u64; }
        TAG_INT64 => { tv.tag = TAG_INT64; tv.payload = (*((*arr).data as *const i64).add(i)) as u64; }
        TAG_FLOAT32 => { tv.tag = TAG_FLOAT32; tv.payload = (*((*arr).data as *const f32).add(i)).to_bits() as u64; }
        TAG_FLOAT64 => { tv.tag = TAG_FLOAT64; tv.payload = (*((*arr).data as *const f64).add(i)).to_bits(); }
        TAG_UINT8 => { tv.tag = TAG_INT32; tv.payload = (*((*arr).data as *const u8).add(i)) as i64 as u64; }
        TAG_INT8 => { tv.tag = TAG_INT32; tv.payload = (*((*arr).data as *const i8).add(i)) as i64 as u64; }
        TAG_UINT16 => { tv.tag = TAG_INT32; tv.payload = (*((*arr).data as *const u16).add(i)) as i64 as u64; }
        TAG_INT16 => { tv.tag = TAG_INT32; tv.payload = (*((*arr).data as *const i16).add(i)) as i64 as u64; }
        TAG_UINT32 => { tv.tag = TAG_INT64; tv.payload = (*((*arr).data as *const u32).add(i)) as u64; }
        TAG_UINT64 => { tv.tag = TAG_UINT64; tv.payload = *((*arr).data as *const u64).add(i); }
        TAG_BOOL => { tv.tag = TAG_BOOL; tv.payload = (*((*arr).data as *const u8).add(i)) as u64; }
        _ => { tv.tag = TAG_NULL; }
    }
    tv
}

/// Structural array equality (element-by-element, deep). Works for tagged AND flat scalar
/// arrays, and is the recursion target for nested arrays (a TAG_ARRAY element routes here
/// via `lin_tagged_eq`). Each element is compared via `lin_tagged_eq`, so scalars compare by
/// value (incl. cross-numeric) and heap elements (String/Array/Object) recurse deeply. A raw
/// payload `!=` would compare heap elements by POINTER — wrong for distinct-but-equal values.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_eq(a: *const LinArray, b: *const LinArray) -> u8 {
    crate::deep::walk_into(a as usize, b as usize, || {
        if a == b { return 1; }
        if a.is_null() || b.is_null() { return 0; }
        let len = (*a).len;
        if len != (*b).len { return 0; }
        let a_sealed = (*a).elem_tag == SEALED_ARRAY_TAG || (*a).elem_tag == SEALED_PTR_ARRAY_TAG;
        let b_sealed = (*b).elem_tag == SEALED_ARRAY_TAG || (*b).elem_tag == SEALED_PTR_ARRAY_TAG;
        if a_sealed || b_sealed {
            // For sealed arrays (0xFE/0xFD), `array_elem_as_tagged` returns TAG_NULL for unknown tags.
            // Use `lin_array_get_tagged` instead — it materializes sealed elements to owned LinMap boxes,
            // so `lin_tagged_eq` can do a deep structural compare. Release both boxes after each compare.
            for i in 0..len as usize {
                let ae = lin_array_get_tagged(a, i as i64);
                let be = lin_array_get_tagged(b, i as i64);
                let eq = crate::tagged::lin_tagged_eq(ae as *const u8, be as *const u8);
                crate::tagged::lin_tagged_release(ae as *mut u8);
                crate::tagged::lin_tagged_release(be as *mut u8);
                if eq == 0 { return 0; }
            }
            return 1;
        }
        // Compare element-by-element via `lin_tagged_eq` uniformly (handles flat and tagged,
        // scalars by value, heap elements deeply); the per-element TaggedVal copy is cheap and
        // avoids reading a flat scalar buffer with the 16-byte tagged stride.
        for i in 0..len as usize {
            let ae = array_elem_as_tagged(a, i);
            let be = array_elem_as_tagged(b, i);
            if crate::tagged::lin_tagged_eq(
                &ae as *const crate::tagged::TaggedVal as *const u8,
                &be as *const crate::tagged::TaggedVal as *const u8,
            ) == 0 {
                return 0;
            }
        }
        1
    })
}

/// Flat i32 array equality.
#[no_mangle]
pub unsafe extern "C" fn lin_flat_array_eq_i32(a: *const LinArray, b: *const LinArray) -> u8 {
    if a == b { return 1; }
    if a.is_null() || b.is_null() { return 0; }
    let len = (*a).len;
    if len != (*b).len { return 0; }
    let da = (*a).data as *const i32;
    let db = (*b).data as *const i32;
    for i in 0..len as usize {
        if *da.add(i) != *db.add(i) { return 0; }
    }
    1
}

/// Flat i64 array equality.
#[no_mangle]
pub unsafe extern "C" fn lin_flat_array_eq_i64(a: *const LinArray, b: *const LinArray) -> u8 {
    if a == b { return 1; }
    if a.is_null() || b.is_null() { return 0; }
    let len = (*a).len;
    if len != (*b).len { return 0; }
    let da = (*a).data as *const i64;
    let db = (*b).data as *const i64;
    for i in 0..len as usize {
        if *da.add(i) != *db.add(i) { return 0; }
    }
    1
}

/// Flat f32 array equality: element-wise IEEE `==` (so `NaN` never equals itself, like the scalar `==`).
#[no_mangle]
pub unsafe extern "C" fn lin_flat_array_eq_f32(a: *const LinArray, b: *const LinArray) -> u8 {
    if a.is_null() || b.is_null() { return (a == b) as u8; }
    let len = (*a).len;
    if len != (*b).len { return 0; }
    let da = (*a).data as *const f32;
    let db = (*b).data as *const f32;
    for i in 0..len as usize {
        if *da.add(i) != *db.add(i) { return 0; }
    }
    1
}

/// Flat f64 array equality: element-wise IEEE `==`.
#[no_mangle]
pub unsafe extern "C" fn lin_flat_array_eq_f64(a: *const LinArray, b: *const LinArray) -> u8 {
    if a.is_null() || b.is_null() { return (a == b) as u8; }
    let len = (*a).len;
    if len != (*b).len { return 0; }
    let da = (*a).data as *const f64;
    let db = (*b).data as *const f64;
    for i in 0..len as usize {
        if *da.add(i) != *db.add(i) { return 0; }
    }
    1
}

// -------------------------------------------------------------------------
// Flat (unboxed) scalar arrays
// -------------------------------------------------------------------------
//
// When the element type is a known scalar (i32, i64, f32, f64) the codegen
// emits calls to these functions instead of the tagged LinArrayElem variants.
// Layout: same header as LinArray, but `data` points to raw T-sized elements.
// We reuse the LinArray struct — the `data` pointer just stores T* cast to
// *mut LinArrayElem.  A flat i32 array stores 4-byte elements; the tag byte
// is never written.
//
// Flat array: refcount | elem_tag | _pad3 | len | cap | data(*mut T)
// The `data` field is typed as *mut LinArrayElem for layout compatibility but
// treated as *mut T internally — always accessed via the flat functions below.
// elem_tag stores TAG_INT32/TAG_INT64/TAG_FLOAT32/TAG_FLOAT64 so the equality
// function can dispatch to the right comparison without extra type info.

/// The slot an array write addresses. `[]` writes are positive-only, like reads: a negative index is
/// out of bounds, never a position counted from the end.
#[inline]
unsafe fn write_index(arr: *const LinArray, idx: i64) -> i64 {
    if idx < 0 {
        lin_flat_array_oob(arr, idx)
    }
    idx
}

// Unconditional OOB trap for the positive-only `[]` path: called by codegen when a bounds check
// fires on an index that was declared nonneg (so the runtime's negative-wrap path must not run).
// Always calls runtime_fault — never returns.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flat_array_oob(arr: *const LinArray, idx: i64) -> ! {
    let len = (*arr).len as i64;
    crate::fault::runtime_fault(&format!("Runtime error: array index {} out of bounds (len {})", idx, len));
}

/// `lin_flat_array_oob` with the faulting expression's static `path:line:col` (`loc`, null if unknown).
/// Called only from the cold out-of-bounds block of an inline bounds check. `_data` is unused: passing
/// the data pointer here keeps LLVM from moving its load behind the check, out of reach of LICM.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flat_array_oob_at(arr: *const LinArray, idx: i64, loc: *const crate::string::LinString, _data: *const u8) -> ! {
    let len = (*arr).len as i64;
    crate::fault::runtime_fault_at(loc, &format!("Runtime error: array index {} out of bounds (len {})", idx, len));
}

// --- i32 ---

#[no_mangle]
pub unsafe extern "C" fn lin_flat_array_alloc_i32(initial_cap: u64) -> *mut LinArray {
    let cap = initial_cap.max(4);
    let ptr = alloc_header();
    (*ptr).refcount = 1;
    (*ptr).elem_tag = crate::tagged::TAG_INT32;
    (*ptr)._pad3 = [0; 3];
    (*ptr).len = 0;
    (*ptr).cap = cap;
    let data_layout = Layout::from_size_align_unchecked(
        std::mem::size_of::<i32>() * cap as usize,
        std::mem::align_of::<i32>(),
    );
    (*ptr).data = alloc(data_layout) as *mut LinArrayElem;
    ptr
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flat_array_push_i32(arr: *mut LinArray, val: i32) {
    let len = (*arr).len;
    let cap = (*arr).cap;
    if len == cap && !reclaim_front(arr) {
        let cap = (*arr).cap;
        refuse_copy(arr);
        let new_cap = cap * 2;
        let old_layout = Layout::from_size_align_unchecked(
            std::mem::size_of::<i32>() * cap as usize,
            std::mem::align_of::<i32>(),
        );
        let new_size = std::mem::size_of::<i32>() * new_cap as usize;
        (*arr).data = realloc((*arr).data as *mut u8, old_layout, new_size) as *mut LinArrayElem;
        (*arr).cap = new_cap;
    }
    let data = (*arr).data as *mut i32;
    *data.add(len as usize) = val;
    (*arr).len = len + 1;
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flat_array_get_i32(arr: *const LinArray, idx: i64) -> i32 {
    let len = (*arr).len as i64;
    if idx < 0 || idx >= len {
        crate::fault::runtime_fault(&format!("Runtime error: array index {} out of bounds (len {})", idx, len));
    }
    let data = (*arr).data as *const i32;
    *data.add(idx as usize)
}

#[no_mangle]
pub unsafe extern "C" fn lin_flat_array_free_i32(arr: *mut LinArray) {
    free_data(arr);
    dealloc(arr as *mut u8, array_layout());
}

// --- i64 ---

#[no_mangle]
pub unsafe extern "C" fn lin_flat_array_alloc_i64(initial_cap: u64) -> *mut LinArray {
    let cap = initial_cap.max(4);
    let ptr = alloc_header();
    (*ptr).refcount = 1;
    (*ptr).elem_tag = crate::tagged::TAG_INT64;
    (*ptr)._pad3 = [0; 3];
    (*ptr).len = 0;
    (*ptr).cap = cap;
    let data_layout = Layout::from_size_align_unchecked(
        std::mem::size_of::<i64>() * cap as usize,
        std::mem::align_of::<i64>(),
    );
    (*ptr).data = alloc(data_layout) as *mut LinArrayElem;
    ptr
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flat_array_push_i64(arr: *mut LinArray, val: i64) {
    let len = (*arr).len;
    let cap = (*arr).cap;
    if len == cap && !reclaim_front(arr) {
        let cap = (*arr).cap;
        refuse_copy(arr);
        let new_cap = cap * 2;
        let old_layout = Layout::from_size_align_unchecked(
            std::mem::size_of::<i64>() * cap as usize,
            std::mem::align_of::<i64>(),
        );
        let new_size = std::mem::size_of::<i64>() * new_cap as usize;
        (*arr).data = realloc((*arr).data as *mut u8, old_layout, new_size) as *mut LinArrayElem;
        (*arr).cap = new_cap;
    }
    let data = (*arr).data as *mut i64;
    *data.add(len as usize) = val;
    (*arr).len = len + 1;
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flat_array_get_i64(arr: *const LinArray, idx: i64) -> i64 {
    let len = (*arr).len as i64;
    if idx < 0 || idx >= len {
        crate::fault::runtime_fault(&format!("Runtime error: array index {} out of bounds (len {})", idx, len));
    }
    let data = (*arr).data as *const i64;
    *data.add(idx as usize)
}

#[no_mangle]
pub unsafe extern "C" fn lin_flat_array_free_i64(arr: *mut LinArray) {
    free_data(arr);
    dealloc(arr as *mut u8, array_layout());
}

// --- f32 ---

#[no_mangle]
pub unsafe extern "C" fn lin_flat_array_alloc_f32(initial_cap: u64) -> *mut LinArray {
    let cap = initial_cap.max(4);
    let ptr = alloc_header();
    (*ptr).refcount = 1;
    (*ptr).elem_tag = crate::tagged::TAG_FLOAT32;
    (*ptr)._pad3 = [0; 3];
    (*ptr).len = 0;
    (*ptr).cap = cap;
    let data_layout = Layout::from_size_align_unchecked(
        std::mem::size_of::<f32>() * cap as usize,
        std::mem::align_of::<f32>(),
    );
    (*ptr).data = alloc(data_layout) as *mut LinArrayElem;
    ptr
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flat_array_push_f32(arr: *mut LinArray, val: f32) {
    let len = (*arr).len;
    let cap = (*arr).cap;
    if len == cap && !reclaim_front(arr) {
        let cap = (*arr).cap;
        refuse_copy(arr);
        let new_cap = cap * 2;
        let old_layout = Layout::from_size_align_unchecked(
            std::mem::size_of::<f32>() * cap as usize,
            std::mem::align_of::<f32>(),
        );
        let new_size = std::mem::size_of::<f32>() * new_cap as usize;
        (*arr).data = realloc((*arr).data as *mut u8, old_layout, new_size) as *mut LinArrayElem;
        (*arr).cap = new_cap;
    }
    let data = (*arr).data as *mut f32;
    *data.add(len as usize) = val;
    (*arr).len = len + 1;
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flat_array_get_f32(arr: *const LinArray, idx: i64) -> f32 {
    let len = (*arr).len as i64;
    if idx < 0 || idx >= len {
        crate::fault::runtime_fault(&format!("Runtime error: array index {} out of bounds (len {})", idx, len));
    }
    let data = (*arr).data as *const f32;
    *data.add(idx as usize)
}

#[no_mangle]
pub unsafe extern "C" fn lin_flat_array_free_f32(arr: *mut LinArray) {
    free_data(arr);
    dealloc(arr as *mut u8, array_layout());
}

// --- f64 ---

#[no_mangle]
pub unsafe extern "C" fn lin_flat_array_alloc_f64(initial_cap: u64) -> *mut LinArray {
    let cap = initial_cap.max(4);
    let ptr = alloc_header();
    (*ptr).refcount = 1;
    (*ptr).elem_tag = crate::tagged::TAG_FLOAT64;
    (*ptr)._pad3 = [0; 3];
    (*ptr).len = 0;
    (*ptr).cap = cap;
    let data_layout = Layout::from_size_align_unchecked(
        std::mem::size_of::<f64>() * cap as usize,
        std::mem::align_of::<f64>(),
    );
    (*ptr).data = alloc(data_layout) as *mut LinArrayElem;
    ptr
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flat_array_push_f64(arr: *mut LinArray, val: f64) {
    let len = (*arr).len;
    let cap = (*arr).cap;
    if len == cap && !reclaim_front(arr) {
        let cap = (*arr).cap;
        refuse_copy(arr);
        let new_cap = cap * 2;
        let old_layout = Layout::from_size_align_unchecked(
            std::mem::size_of::<f64>() * cap as usize,
            std::mem::align_of::<f64>(),
        );
        let new_size = std::mem::size_of::<f64>() * new_cap as usize;
        (*arr).data = realloc((*arr).data as *mut u8, old_layout, new_size) as *mut LinArrayElem;
        (*arr).cap = new_cap;
    }
    let data = (*arr).data as *mut f64;
    *data.add(len as usize) = val;
    (*arr).len = len + 1;
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flat_array_get_f64(arr: *const LinArray, idx: i64) -> f64 {
    let len = (*arr).len as i64;
    if idx < 0 || idx >= len {
        crate::fault::runtime_fault(&format!("Runtime error: array index {} out of bounds (len {})", idx, len));
    }
    let data = (*arr).data as *const f64;
    *data.add(idx as usize)
}

#[no_mangle]
pub unsafe extern "C" fn lin_flat_array_free_f64(arr: *mut LinArray) {
    free_data(arr);
    dealloc(arr as *mut u8, array_layout());
}

// --- Sized allocation helpers ---
// These allocate an array of exactly `len` elements with len==cap and populate
// it immediately, avoiding all push/realloc overhead.

/// Allocate a tagged array of `len` null elements (TAG_NULL, payload=0).
/// Write `tagged` to every slot of `arr`, a tagged list straight from [`lin_array_alloc_null`]. Each
/// slot takes a reference of its own; the caller keeps the one it has. A null `tagged` is `Null`,
/// which the slots already hold.
#[no_mangle]
pub unsafe extern "C" fn lin_array_fill(arr: *mut LinArray, tagged: *const crate::tagged::TaggedVal) {
    if tagged.is_null() {
        return;
    }
    let value = std::ptr::read(tagged);
    for i in 0..(*arr).len as usize {
        crate::tagged::retain_tagged_payload_pub(&value);
        std::ptr::write((*arr).data.add(i) as *mut crate::tagged::TaggedVal, std::ptr::read(&value));
    }
}

/// All slots are pre-filled; no push calls needed. len is also the capacity.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_alloc_null(len: u64) -> *mut LinArray {
    check_length(len);
    let cap = len.max(1);
    let ptr = alloc_header();
    (*ptr).refcount = 1;
    (*ptr).elem_tag = 0xFF;
    (*ptr)._pad3 = [0; 3];
    (*ptr).len = len;
    (*ptr).cap = cap;
    (*ptr).elem_drop = std::ptr::null();
    (*ptr).elem_named_desc = std::ptr::null();
    let elem_layout = array_elem_layout(cap);
    let data = alloc_zeroed(elem_layout) as *mut LinArrayElem;
    (*ptr).data = data;
    // alloc_zeroed fills with 0; tag=0 is TAG_NULL and payload=0 — already correct.
    ptr
}

/// Allocate a flat i32 array of `len` elements all set to `val`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flat_array_alloc_filled_i32(len: u64, val: i32) -> *mut LinArray {
    check_length(len);
    let cap = len.max(1);
    let ptr = alloc_header();
    (*ptr).refcount = 1;
    (*ptr).elem_tag = crate::tagged::TAG_INT32;
    (*ptr)._pad3 = [0; 3];
    (*ptr).len = len;
    (*ptr).cap = cap;
    let data_layout = Layout::from_size_align_unchecked(
        std::mem::size_of::<i32>() * cap as usize,
        std::mem::align_of::<i32>(),
    );
    let data = alloc(data_layout) as *mut i32;
    for i in 0..len as usize { *data.add(i) = val; }
    (*ptr).data = data as *mut LinArrayElem;
    ptr
}

/// Allocate a flat i64 array of `len` elements all set to `val`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flat_array_alloc_filled_i64(len: u64, val: i64) -> *mut LinArray {
    check_length(len);
    let cap = len.max(1);
    let ptr = alloc_header();
    (*ptr).refcount = 1;
    (*ptr).elem_tag = crate::tagged::TAG_INT64;
    (*ptr)._pad3 = [0; 3];
    (*ptr).len = len;
    (*ptr).cap = cap;
    let data_layout = Layout::from_size_align_unchecked(
        std::mem::size_of::<i64>() * cap as usize,
        std::mem::align_of::<i64>(),
    );
    let data = alloc(data_layout) as *mut i64;
    for i in 0..len as usize { *data.add(i) = val; }
    (*ptr).data = data as *mut LinArrayElem;
    ptr
}

/// Allocate a flat f32 array of `len` elements all set to `val`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flat_array_alloc_filled_f32(len: u64, val: f32) -> *mut LinArray {
    check_length(len);
    let cap = len.max(1);
    let ptr = alloc_header();
    (*ptr).refcount = 1;
    (*ptr).elem_tag = crate::tagged::TAG_FLOAT32;
    (*ptr)._pad3 = [0; 3];
    (*ptr).len = len;
    (*ptr).cap = cap;
    let data_layout = Layout::from_size_align_unchecked(
        std::mem::size_of::<f32>() * cap as usize,
        std::mem::align_of::<f32>(),
    );
    let data = alloc(data_layout) as *mut f32;
    for i in 0..len as usize { *data.add(i) = val; }
    (*ptr).data = data as *mut LinArrayElem;
    ptr
}

/// Allocate a flat f64 array of `len` elements all set to `val`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_flat_array_alloc_filled_f64(len: u64, val: f64) -> *mut LinArray {
    check_length(len);
    let cap = len.max(1);
    let ptr = alloc_header();
    (*ptr).refcount = 1;
    (*ptr).elem_tag = crate::tagged::TAG_FLOAT64;
    (*ptr)._pad3 = [0; 3];
    (*ptr).len = len;
    (*ptr).cap = cap;
    let data_layout = Layout::from_size_align_unchecked(
        std::mem::size_of::<f64>() * cap as usize,
        std::mem::align_of::<f64>(),
    );
    let data = alloc(data_layout) as *mut f64;
    for i in 0..len as usize { *data.add(i) = val; }
    (*ptr).data = data as *mut LinArrayElem;
    ptr
}

// -------------------------------------------------------------------------
// In-place flat setter + slice for all flat scalar element types.
// -------------------------------------------------------------------------
//
// `lin_flat_array_set_<sfx>` writes a raw scalar at `idx` (positive-only like get;
// OOB exits). `lin_flat_array_slice_<sfx>` copies the
// raw scalar elements arr[start..end] into a freshly allocated flat array of the
// same element type. Bounds semantics mirror `lin_array_slice_tagged`.

macro_rules! flat_set_slice {
    ($t:ty, $set:ident, $slice:ident, $alloc:ident) => {
        #[no_mangle]
        pub unsafe extern "C-unwind" fn $set(arr: *mut LinArray, idx: i64, val: $t) {
            let len = (*arr).len as i64;
            let actual = write_index(arr, idx);
            if actual >= len {
                crate::fault::runtime_fault(&format!("Runtime error: array index {} out of bounds (len {})", idx, len));
            }
            let data = (*arr).data as *mut $t;
            *data.add(actual as usize) = val;
        }

        #[no_mangle]
        pub unsafe extern "C" fn $slice(arr: *const LinArray, start: i64, end: i64) -> *mut LinArray {
            let len = (*arr).len as i64;
            let start = start.max(0).min(len);
            let end = end.max(start).min(len);
            let count = (end - start) as u64;
            let out = $alloc(count.max(1));
            let src = (*arr).data as *const $t;
            let dst = (*out).data as *mut $t;
            for i in 0..count as usize {
                *dst.add(i) = *src.add(start as usize + i);
            }
            (*out).len = count;
            out
        }
    };
}

flat_set_slice!(i32, lin_flat_array_set_i32, lin_flat_array_slice_i32, lin_flat_array_alloc_i32);
flat_set_slice!(i64, lin_flat_array_set_i64, lin_flat_array_slice_i64, lin_flat_array_alloc_i64);
flat_set_slice!(f32, lin_flat_array_set_f32, lin_flat_array_slice_f32, lin_flat_array_alloc_f32);
flat_set_slice!(f64, lin_flat_array_set_f64, lin_flat_array_slice_f64, lin_flat_array_alloc_f64);

// -------------------------------------------------------------------------
// Small-integer flat array families: u8 / i8 / u16 / i16.
// -------------------------------------------------------------------------
//
// Identical to the i32 family but with the correct element stride (1 byte for
// u8/i8, 2 bytes for u16/i16). `elem_tag` is set to the matching small-int tag so
// dispatch (e.g. lin_array_set, to_string) can find the right comparison/width.

macro_rules! flat_small_int {
    ($t:ty, $tag:expr, $alloc:ident, $push:ident, $get:ident, $set:ident,
     $free:ident, $filled:ident, $concat:ident, $eq:ident, $slice:ident) => {
        #[no_mangle]
        pub unsafe extern "C" fn $alloc(initial_cap: u64) -> *mut LinArray {
            let cap = initial_cap.max(4);
            let ptr = alloc_header();
            (*ptr).refcount = 1;
            (*ptr).elem_tag = $tag;
            (*ptr)._pad3 = [0; 3];
            (*ptr).len = 0;
            (*ptr).cap = cap;
            let data_layout = Layout::from_size_align_unchecked(
                std::mem::size_of::<$t>() * cap as usize,
                std::mem::align_of::<$t>(),
            );
            (*ptr).data = crate::alloc_object(data_layout) as *mut LinArrayElem;
            ptr
        }

        #[no_mangle]
        pub unsafe extern "C-unwind" fn $push(arr: *mut LinArray, val: $t) {
            let len = (*arr).len;
            let cap = (*arr).cap;
            if len == cap && !reclaim_front(arr) {
                let cap = (*arr).cap;
                refuse_copy(arr);
                let new_cap = cap * 2;
                let old_layout = Layout::from_size_align_unchecked(
                    std::mem::size_of::<$t>() * cap as usize,
                    std::mem::align_of::<$t>(),
                );
                let new_size = std::mem::size_of::<$t>() * new_cap as usize;
                (*arr).data = realloc((*arr).data as *mut u8, old_layout, new_size) as *mut LinArrayElem;
                (*arr).cap = new_cap;
            }
            let data = (*arr).data as *mut $t;
            *data.add(len as usize) = val;
            (*arr).len = len + 1;
        }

        #[no_mangle]
        pub unsafe extern "C-unwind" fn $get(arr: *const LinArray, idx: i64) -> $t {
            let len = (*arr).len as i64;
            if idx < 0 || idx >= len {
                crate::fault::runtime_fault(&format!("Runtime error: array index {} out of bounds (len {})", idx, len));
            }
            let data = (*arr).data as *const $t;
            *data.add(idx as usize)
        }

        #[no_mangle]
        pub unsafe extern "C-unwind" fn $set(arr: *mut LinArray, idx: i64, val: $t) {
            let len = (*arr).len as i64;
            let actual = write_index(arr, idx);
            if actual >= len {
                crate::fault::runtime_fault(&format!("Runtime error: array index {} out of bounds (len {})", idx, len));
            }
            let data = (*arr).data as *mut $t;
            *data.add(actual as usize) = val;
        }

        #[no_mangle]
        pub unsafe extern "C" fn $free(arr: *mut LinArray) {
            free_data(arr);
            dealloc(arr as *mut u8, array_layout());
        }

        #[no_mangle]
        pub unsafe extern "C-unwind" fn $filled(len: u64, val: $t) -> *mut LinArray {
            check_length(len);
            let cap = len.max(1);
            let ptr = alloc_header();
            (*ptr).refcount = 1;
            (*ptr).elem_tag = $tag;
            (*ptr)._pad3 = [0; 3];
            (*ptr).len = len;
            (*ptr).cap = cap;
            let data_layout = Layout::from_size_align_unchecked(
                std::mem::size_of::<$t>() * cap as usize,
                std::mem::align_of::<$t>(),
            );
            let data = alloc(data_layout) as *mut $t;
            for i in 0..len as usize { *data.add(i) = val; }
            (*ptr).data = data as *mut LinArrayElem;
            ptr
        }

        #[no_mangle]
        pub unsafe extern "C-unwind" fn $concat(dst: *mut LinArray, src: *const LinArray) {
            if src.is_null() { return; }
            if (*src).elem_tag != $tag {
                return append_converted(dst, src);
            }
            let src_len = (*src).len as usize;
            let src_data = (*src).data as *const $t;
            let len = (*dst).len as usize;
            if len + src_len <= (*dst).cap as usize {
                std::ptr::copy_nonoverlapping(src_data, ((*dst).data as *mut $t).add(len), src_len);
                (*dst).len = (len + src_len) as u64;
                return;
            }
            for i in 0..src_len {
                $push(dst, *src_data.add(i));
            }
        }

        #[no_mangle]
        pub unsafe extern "C" fn $eq(a: *const LinArray, b: *const LinArray) -> u8 {
            if a == b { return 1; }
            if a.is_null() || b.is_null() { return 0; }
            let len = (*a).len;
            if len != (*b).len { return 0; }
            let da = (*a).data as *const $t;
            let db = (*b).data as *const $t;
            for i in 0..len as usize {
                if *da.add(i) != *db.add(i) { return 0; }
            }
            1
        }

        #[no_mangle]
        pub unsafe extern "C" fn $slice(arr: *const LinArray, start: i64, end: i64) -> *mut LinArray {
            let len = (*arr).len as i64;
            let start = start.max(0).min(len);
            let end = end.max(start).min(len);
            let count = (end - start) as u64;
            let out = $alloc(count.max(1));
            let src = (*arr).data as *const $t;
            let dst = (*out).data as *mut $t;
            for i in 0..count as usize {
                *dst.add(i) = *src.add(start as usize + i);
            }
            (*out).len = count;
            out
        }
    };
}

flat_small_int!(u8, crate::tagged::TAG_UINT8,
    lin_flat_array_alloc_u8, lin_flat_array_push_u8, lin_flat_array_get_u8,
    lin_flat_array_set_u8, lin_flat_array_free_u8, lin_flat_array_alloc_filled_u8,
    lin_flat_array_concat_into_u8, lin_flat_array_eq_u8, lin_flat_array_slice_u8);

// One byte a `Boolean`, 0 or 1. A `Boolean[]` that started as parsed or `AnyVal` data stays tagged.
flat_small_int!(u8, crate::tagged::TAG_BOOL,
    lin_flat_array_alloc_bool, lin_flat_array_push_bool, lin_flat_array_get_bool,
    lin_flat_array_set_bool, lin_flat_array_free_bool, lin_flat_array_alloc_filled_bool,
    lin_flat_array_concat_into_bool, lin_flat_array_eq_bool, lin_flat_array_slice_bool);

flat_small_int!(i8, crate::tagged::TAG_INT8,
    lin_flat_array_alloc_i8, lin_flat_array_push_i8, lin_flat_array_get_i8,
    lin_flat_array_set_i8, lin_flat_array_free_i8, lin_flat_array_alloc_filled_i8,
    lin_flat_array_concat_into_i8, lin_flat_array_eq_i8, lin_flat_array_slice_i8);

flat_small_int!(u16, crate::tagged::TAG_UINT16,
    lin_flat_array_alloc_u16, lin_flat_array_push_u16, lin_flat_array_get_u16,
    lin_flat_array_set_u16, lin_flat_array_free_u16, lin_flat_array_alloc_filled_u16,
    lin_flat_array_concat_into_u16, lin_flat_array_eq_u16, lin_flat_array_slice_u16);

flat_small_int!(i16, crate::tagged::TAG_INT16,
    lin_flat_array_alloc_i16, lin_flat_array_push_i16, lin_flat_array_get_i16,
    lin_flat_array_set_i16, lin_flat_array_free_i16, lin_flat_array_alloc_filled_i16,
    lin_flat_array_concat_into_i16, lin_flat_array_eq_i16, lin_flat_array_slice_i16);

// Unsigned 32/64-bit flat families. Same generated shape as the small-int families, but
// elem_tag carries TAG_UINT32/TAG_UINT64 so display/JSON read the elements UNSIGNED.
// (Signed i32/i64 keep their own families with TAG_INT32/TAG_INT64.) The macro generates
// set+slice itself, so there is NO name collision with the flat_set_slice! families (those
// only cover i32/i64/f32/f64 — distinct symbol names).
flat_small_int!(u32, crate::tagged::TAG_UINT32,
    lin_flat_array_alloc_u32, lin_flat_array_push_u32, lin_flat_array_get_u32,
    lin_flat_array_set_u32, lin_flat_array_free_u32, lin_flat_array_alloc_filled_u32,
    lin_flat_array_concat_into_u32, lin_flat_array_eq_u32, lin_flat_array_slice_u32);

flat_small_int!(u64, crate::tagged::TAG_UINT64,
    lin_flat_array_alloc_u64, lin_flat_array_push_u64, lin_flat_array_get_u64,
    lin_flat_array_set_u64, lin_flat_array_free_u64, lin_flat_array_alloc_filled_u64,
    lin_flat_array_concat_into_u64, lin_flat_array_eq_u64, lin_flat_array_slice_u64);

/// Convert a flat `Boolean` array to a tagged LinArray.
#[no_mangle]
pub unsafe extern "C" fn lin_flat_to_tagged_bool(flat: *const LinArray) -> *mut LinArray {
    let len = (*flat).len;
    let tagged = lin_array_alloc(len.max(4));
    let src = (*flat).data as *const u8;
    for i in 0..len as usize {
        let slot = (*tagged).data.add(i);
        (*slot).tag = crate::tagged::TAG_BOOL;
        (*slot).payload = u64::from(*src.add(i));
    }
    (*tagged).len = len;
    tagged
}

/// Convert a flat u8 array to a tagged LinArray (each element tagged as TAG_INT32).
/// Small integers widen to Int32 in the tagged (AnyVal) representation.
#[no_mangle]
pub unsafe extern "C" fn lin_flat_to_tagged_u8(flat: *const LinArray) -> *mut LinArray {
    let len = (*flat).len;
    let tagged = lin_array_alloc(len.max(4));
    let src = (*flat).data as *const u8;
    for i in 0..len as usize {
        let slot = (*tagged).data.add(i);
        (*slot).tag = crate::tagged::TAG_INT32;
        (*slot).payload = *src.add(i) as i64 as u64;
    }
    (*tagged).len = len;
    tagged
}

/// Convert a flat i8 array to a tagged LinArray (each element tagged as TAG_INT32).
#[no_mangle]
pub unsafe extern "C" fn lin_flat_to_tagged_i8(flat: *const LinArray) -> *mut LinArray {
    let len = (*flat).len;
    let tagged = lin_array_alloc(len.max(4));
    let src = (*flat).data as *const i8;
    for i in 0..len as usize {
        let slot = (*tagged).data.add(i);
        (*slot).tag = crate::tagged::TAG_INT32;
        (*slot).payload = *src.add(i) as i64 as u64;
    }
    (*tagged).len = len;
    tagged
}

/// Convert a flat u16 array to a tagged LinArray (each element tagged as TAG_INT32).
#[no_mangle]
pub unsafe extern "C" fn lin_flat_to_tagged_u16(flat: *const LinArray) -> *mut LinArray {
    let len = (*flat).len;
    let tagged = lin_array_alloc(len.max(4));
    let src = (*flat).data as *const u16;
    for i in 0..len as usize {
        let slot = (*tagged).data.add(i);
        (*slot).tag = crate::tagged::TAG_INT32;
        (*slot).payload = *src.add(i) as i64 as u64;
    }
    (*tagged).len = len;
    tagged
}

/// Convert a flat i16 array to a tagged LinArray (each element tagged as TAG_INT32).
#[no_mangle]
pub unsafe extern "C" fn lin_flat_to_tagged_i16(flat: *const LinArray) -> *mut LinArray {
    let len = (*flat).len;
    let tagged = lin_array_alloc(len.max(4));
    let src = (*flat).data as *const i16;
    for i in 0..len as usize {
        let slot = (*tagged).data.add(i);
        (*slot).tag = crate::tagged::TAG_INT32;
        (*slot).payload = *src.add(i) as i64 as u64;
    }
    (*tagged).len = len;
    tagged
}

/// Convert a flat u32 array to a tagged LinArray. Each element is zero-extended into a
/// positive Int64 box (TAG_INT64), matching how a boxed UInt32 scalar is represented, so
/// values above i32::MAX render unsigned (e.g. 4294967295) instead of negative.
#[no_mangle]
pub unsafe extern "C" fn lin_flat_to_tagged_u32(flat: *const LinArray) -> *mut LinArray {
    let len = (*flat).len;
    let tagged = lin_array_alloc(len.max(4));
    let src = (*flat).data as *const u32;
    for i in 0..len as usize {
        let slot = (*tagged).data.add(i);
        (*slot).tag = crate::tagged::TAG_INT64;
        (*slot).payload = *src.add(i) as u64;
    }
    (*tagged).len = len;
    tagged
}

/// Convert a flat u64 array to a tagged LinArray. Each element is tagged TAG_UINT64 so the
/// payload is read back unsigned (matching the boxed UInt64 scalar representation).
#[no_mangle]
pub unsafe extern "C" fn lin_flat_to_tagged_u64(flat: *const LinArray) -> *mut LinArray {
    let len = (*flat).len;
    let tagged = lin_array_alloc(len.max(4));
    let src = (*flat).data as *const u64;
    for i in 0..len as usize {
        let slot = (*tagged).data.add(i);
        (*slot).tag = crate::tagged::TAG_UINT64;
        (*slot).payload = *src.add(i);
    }
    (*tagged).len = len;
    tagged
}

/// Distinct elements a set of `unique` has room for before it first grows.
/// The longest list whose set of integers is sized for all of it at once.
const SIZED_SET: usize = 1 << 19;

/// Call `first` with each integer of `data` that has not appeared before it, in order.
fn for_each_distinct<T: Copy + Eq + Default + Into<u64>>(data: &[T], mut first: impl FnMut(T)) {
    let empty = T::default();
    let home = |v: T, mask: usize| crate::map::int_key_hash(v.into()) as usize & mask;
    // Zero marks a free slot, so it is noted apart.
    let mut zero_seen = false;
    let largest = (data.len() * 2).next_power_of_two().max(8);
    let mut table: Vec<T> = vec![empty; if data.len() <= SIZED_SET { largest } else { 1 << 13 }];
    let mut mask = table.len() - 1;
    let mut held = 0;
    for (at, &v) in data.iter().enumerate() {
        if v == empty {
            if !std::mem::replace(&mut zero_seen, true) {
                first(v);
            }
            continue;
        }
        let mut slot = home(v, mask);
        while table[slot] != empty && table[slot] != v {
            slot = (slot + 1) & mask;
        }
        if table[slot] == v {
            continue;
        }
        table[slot] = v;
        held += 1;
        first(v);
        // Half full, or seven tenths once the set is large and its size in memory counts. Where nearly
        // every value so far was new, the rest probably are too.
        if held * 10 >= table.len() * if table.len() <= SIZED_SET * 2 { 5 } else { 7 } && table.len() < largest {
            let factor = if held * 10 >= at * 9 { 8 } else { 2 };
            let larger = vec![empty; (table.len() * factor).min(largest)];
            let old = std::mem::replace(&mut table, larger);
            mask = table.len() - 1;
            for v in old.into_iter().filter(|&v| v != empty) {
                let mut slot = home(v, mask);
                while table[slot] != empty {
                    slot = (slot + 1) & mask;
                }
                table[slot] = v;
            }
        }
    }
}

/// `unique` over a sealed-record array: a structural hash of each record's fields plus the typed
/// same-layout equality (`records_eq_same_layout`), with no per-element key string or box. Keeps
/// first-occurrence order. `None` when any element has a slot kind or layout the typed paths cannot
/// decide (array/map/tagged fields, a null element, mixed layouts), so the caller takes the dynamic
/// key path for the whole array.
unsafe fn unique_sealed_typed(arr: *const LinArray) -> Option<*mut LinArray> {
    use crate::sealed::{fields_eq_with_desc, fields_hash_with_desc, record_hash_same_layout, records_eq_same_layout, SEALED_HEADER};
    use crate::tagged::{lin_tagged_release, TaggedVal};
    let len = (*arr).len as usize;
    let inline = (*arr).elem_tag == SEALED_ARRAY_TAG;
    let stride = (*arr).elem_stride as usize;
    let desc = (*arr).elem_named_desc;
    if inline && desc.is_null() {
        return None;
    }
    let base = |i: usize| -> *const u8 {
        if inline {
            ((*arr).data as *const u8).add(i * stride).sub(SEALED_HEADER)
        } else {
            *(((*arr).data as *const *const u8).add(i))
        }
    };
    let hash_of = |p: *const u8| -> Option<u64> {
        if p.is_null() {
            None
        } else if inline {
            fields_hash_with_desc(desc, p)
        } else {
            record_hash_same_layout(p)
        }
    };
    let eq_of = |a: *const u8, b: *const u8| -> Option<bool> {
        if inline { fields_eq_with_desc(desc, a, b) } else { records_eq_same_layout(a, b) }
    };

    let cap = (len * 2).next_power_of_two().max(8);
    let mask = cap - 1;
    let mut table: Vec<u32> = vec![0; cap];
    let mut hashes: Vec<u64> = Vec::with_capacity(len);
    let mut keep: Vec<u32> = Vec::with_capacity(len);
    'elems: for i in 0..len {
        let p = base(i);
        let h = hash_of(p)?;
        let mut slot = (h as usize) & mask;
        loop {
            let e = table[slot];
            if e == 0 {
                table[slot] = keep.len() as u32 + 1;
                hashes.push(h);
                keep.push(i as u32);
                continue 'elems;
            }
            let k = (e - 1) as usize;
            if hashes[k] == h && eq_of(base(keep[k] as usize), p)? {
                continue 'elems;
            }
            slot = (slot + 1) & mask;
        }
    }

    let out = alloc_like(arr, 0);
    for &i in &keep {
        if inline {
            let boxed = lin_array_get_tagged(arr, i as i64);
            lin_push_dyn(out, boxed as *const TaggedVal);
            lin_tagged_release(boxed as *mut u8);
        } else {
            lin_sealed_ptr_array_push(out, base(i as usize) as *mut u8);
        }
    }
    Some(out)
}

/// Return a new array with duplicate elements removed, keeping the first occurrence in source order.
///
/// Flat integer arrays use a set of the integers (`for_each_distinct`), record arrays hash their
/// fields (`unique_sealed_typed`), and everything else goes through `keyset`.
///
/// Called from `std/array.unique` as `(AnyVal) => AnyVal` via a `lin-runtime` FFI import.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_unique(arr_box: *const u8) -> *mut u8 {
    use crate::tagged::*;

    if arr_box.is_null() {
        let out = lin_array_alloc(4);
        return alloc_tagged(TAG_ARRAY, out as u64);
    }
    let tv = arr_box as *const TaggedVal;
    if (*tv).tag != TAG_ARRAY {
        // Non-array: return empty tagged array.
        let out = lin_array_alloc(4);
        return alloc_tagged(TAG_ARRAY, out as u64);
    }
    let arr = (*tv).payload as *const LinArray;
    if arr.is_null() {
        let out = lin_array_alloc(4);
        return alloc_tagged(TAG_ARRAY, out as u64);
    }

    let len = (*arr).len;
    let et = (*arr).elem_tag;

    // ── Scalar integer fast path (INT32 / INT64 / UINT32 / UINT64) ──────────────────────────
    let count = len as usize;
    match et {
        TAG_INT32 | TAG_UINT32 => {
            let out = alloc_like(arr, 0);
            let data = std::slice::from_raw_parts((*arr).data as *const u32, count);
            for_each_distinct(data, |v| match et {
                TAG_INT32 => lin_flat_array_push_i32(out, v as i32),
                _ => lin_flat_array_push_u32(out, v),
            });
            return alloc_tagged(TAG_ARRAY, out as u64);
        }
        TAG_INT64 | TAG_UINT64 => {
            let out = alloc_like(arr, 0);
            let data = std::slice::from_raw_parts((*arr).data as *const u64, count);
            for_each_distinct(data, |v| match et {
                TAG_INT64 => lin_flat_array_push_i64(out, v as i64),
                _ => lin_flat_array_push_u64(out, v),
            });
            return alloc_tagged(TAG_ARRAY, out as u64);
        }
        _ => {}
    }

    if et == SEALED_ARRAY_TAG || et == SEALED_PTR_ARRAY_TAG {
        if let Some(out) = unique_sealed_typed(arr) {
            return alloc_tagged(TAG_ARRAY, out as u64);
        }
    }

    let out = if et == 0xFF { lin_array_alloc(len.max(4)) } else { alloc_like(arr, 0) };
    let mut seen = crate::keyset::KeySet::default();
    // The elements the set borrows from, which for a packed record list are boxes made for it.
    let mut kept = Vec::new();
    for i in 0..count {
        let element = crate::keyset::Element::read_element(arr, i);
        if !seen.add_distinct(element.value) {
            continue;
        }
        match et {
            0xFF => lin_push_dyn(out, (*arr).data.add(i) as *const TaggedVal),
            SEALED_ARRAY_TAG | SEALED_PTR_ARRAY_TAG => lin_push_dyn(out, &element.value),
            TAG_FLOAT32 => lin_flat_array_push_f32(out, *((*arr).data as *const f32).add(i)),
            TAG_FLOAT64 => lin_flat_array_push_f64(out, *((*arr).data as *const f64).add(i)),
            TAG_UINT8 => lin_flat_array_push_u8(out, *((*arr).data as *const u8).add(i)),
            TAG_INT8 => lin_flat_array_push_i8(out, *((*arr).data as *const i8).add(i)),
            TAG_UINT16 => lin_flat_array_push_u16(out, *((*arr).data as *const u16).add(i)),
            TAG_INT16 => lin_flat_array_push_i16(out, *((*arr).data as *const i16).add(i)),
            TAG_BOOL => lin_flat_array_push_bool(out, *((*arr).data as *const u8).add(i)),
            _ => {}
        }
        kept.push(element);
    }
    alloc_tagged(TAG_ARRAY, out as u64)
}

#[cfg(test)]
mod free_layout_tests {
    use super::*;
    use crate::tagged::*;

    // Regression: lin_array_free must size the data-buffer dealloc from elem_tag, not
    // always assume the 16-byte tagged LinArrayElem. Freeing a flat UInt8[] (1 byte/elem)
    // with the tagged layout deallocs 16x too much and corrupts the heap. This pure-logic
    // check fails instantly if anyone reverts flat_elem_size_align to the 16-byte size,
    // without needing the non-deterministic ASan crash to happen to trigger.
    #[test]
    fn a_list_cut_far_below_its_capacity_gives_memory_back() {
        unsafe {
            let list = alloc_flat(TAG_UINT8, 1000);
            (*list).len = 1000;
            for i in 0..1000 {
                *((*list).data as *mut u8).add(i) = i as u8;
            }
            cut_unshared(list, 1, 1000);
            assert_eq!(((*list).len, (*list).cap, (*list).front), (999, 999, 1));
            cut_unshared(list, 2, 12);
            assert_eq!(((*list).len, (*list).cap), (10, 20));
            assert_eq!(std::slice::from_raw_parts((*list).data as *const u8, 3), [3, 4, 5]);
            cut_unshared(list, 0, 0);
            assert_eq!(((*list).len, (*list).cap), (0, 4));
            lin_array_release(list);
        }
    }

    unsafe fn floats(list: *const LinArray) -> Vec<f64> {
        std::slice::from_raw_parts((*list).data as *const f64, (*list).len as usize).to_vec()
    }

    #[test]
    fn contents_adopted_by_a_list_with_a_front_gap_bring_their_own_front() {
        unsafe {
            let list = lin_flat_array_alloc_f64(64);
            for n in 0..40 {
                lin_flat_array_push_f64(list, n as f64);
            }
            cut_unshared(list, 8, 40);
            assert_eq!((*list).front, 64);
            let fresh = lin_flat_array_alloc_f64(4);
            lin_flat_array_push_f64(fresh, 7.0);
            assert_eq!(lin_array_adopt_contents(list, fresh), list);
            assert_eq!(((*list).front, floats(list)), (0, vec![7.0]));
            lin_array_release(list);
            lin_array_release(list);
        }
    }

    #[test]
    fn a_list_pushed_and_dropped_forever_stays_small() {
        unsafe {
            for held in (0..40).chain([100, 1000]) {
                let list = lin_flat_array_alloc_f64(4);
                let mut next = 0..;
                for n in next.by_ref().take(held) {
                    lin_flat_array_push_f64(list, n as f64);
                }
                let mut moved = 0;
                for n in next.take(20_000) {
                    lin_flat_array_push_f64(list, n as f64);
                    let before = (*list).data as usize;
                    cut_unshared(list, 1, held + 1);
                    if ((*list).data as usize) <= before {
                        moved += (*list).len as usize;
                    }
                    assert!(((*list).cap + (*list).front as u64 / 8) as usize <= 4 * held + 32, "{held}: buffer grew");
                    assert_eq!((*list).len as usize, held);
                    assert_eq!(floats(list).first().copied(), (held != 0).then(|| (n + 1 - held) as f64));
                }
                assert!(moved <= 2 * 20_000, "{held}: {moved} elements moved");
                lin_array_release(list);
            }
        }
    }

    #[test]
    fn a_drain_moves_a_bounded_number_of_elements() {
        unsafe {
            let n = 100_000;
            let list = lin_flat_array_alloc_f64(4);
            for i in 0..n {
                lin_flat_array_push_f64(list, i as f64);
            }
            let mut moved = 0;
            for i in 0..n {
                assert_eq!(*((*list).data as *const f64), i as f64);
                let before = (*list).data as usize;
                cut_unshared(list, 1, (*list).len as usize);
                if ((*list).data as usize) <= before {
                    moved += (*list).len as usize;
                }
            }
            assert!(moved <= 2 * n, "{moved} elements moved");
            assert_eq!(((*list).len, (*list).front), (0, 0));
            assert!((*list).cap <= 16);
            lin_array_release(list);
        }
    }

    #[test]
    fn a_packed_list_dropped_from_the_front_keeps_its_stride() {
        unsafe {
            let list = lin_sealed_array_alloc(4, 8, std::ptr::null(), std::ptr::null());
            for n in 0..100u64 {
                lin_sealed_array_push(list, n.to_ne_bytes().as_ptr());
            }
            let mut first = 0u64;
            while (*list).len > 0 {
                cut_unshared(list, 1, (*list).len as usize);
                first += 1;
                if first % 3 == 0 {
                    lin_sealed_array_push(list, (99 + first / 3 as u64).to_ne_bytes().as_ptr());
                }
                assert_eq!((*list).elem_stride, 8);
                if (*list).len > 0 {
                    assert_eq!(*(lin_sealed_array_elem_ptr(list, 0) as *const u64), first);
                }
            }
            lin_array_release(list);
        }
    }

    #[test]
    fn flat_elem_size_align_matches_alloc_width() {
        assert_eq!(flat_elem_size_align(TAG_UINT8), (1, 1));
        assert_eq!(flat_elem_size_align(TAG_INT8), (1, 1));
        assert_eq!(flat_elem_size_align(TAG_UINT16), (2, 2));
        assert_eq!(flat_elem_size_align(TAG_INT16), (2, 2));
        assert_eq!(flat_elem_size_align(TAG_INT32), (4, 4));
        assert_eq!(flat_elem_size_align(TAG_UINT32), (4, 4));
        assert_eq!(flat_elem_size_align(TAG_FLOAT32), (4, 4));
        assert_eq!(flat_elem_size_align(TAG_INT64), (8, 8));
        assert_eq!(flat_elem_size_align(TAG_UINT64), (8, 8));
        assert_eq!(flat_elem_size_align(TAG_FLOAT64), (8, 8));
        // Tagged arrays (0xFF) and anything unknown use the 16-byte element.
        assert_eq!(
            flat_elem_size_align(0xFF),
            (std::mem::size_of::<LinArrayElem>(), std::mem::align_of::<LinArrayElem>())
        );
    }

    // Alloc/grow/release cycles for the flat widths. The release frees the data buffer via
    // lin_array_free; with the wrong layout this is an allocator mismatch that miri and
    // `cargo test` under -Zsanitizer=address catch deterministically.
    #[test]
    fn flat_u8_alloc_push_release_roundtrips() {
        unsafe {
            // Start at cap 4 and push past it to force a realloc, exercising the grow path.
            let arr = lin_flat_array_alloc_u8(4);
            for b in 0u16..=300 {
                lin_flat_array_push_u8(arr, b as u8);
            }
            assert_eq!((*arr).len, 301);
            assert_eq!(lin_flat_array_get_u8(arr, 0), 0);
            assert_eq!(lin_flat_array_get_u8(arr, 255), 255);
            lin_array_release(arr); // refcount starts at 1 -> frees here
        }
    }

    #[test]
    fn flat_widths_release_cleanly() {
        unsafe {
            let a = lin_flat_array_alloc_i16(4);
            for v in 0..50i16 { lin_flat_array_push_i16(a, v); }
            lin_array_release(a);

            let b = lin_flat_array_alloc_u16(4);
            for v in 0..50u16 { lin_flat_array_push_u16(b, v); }
            lin_array_release(b);

            let c = lin_flat_array_alloc_i8(4);
            for v in 0..50i8 { lin_flat_array_push_i8(c, v); }
            lin_array_release(c);
        }
    }

    // append/prepend on a FLAT u8 array must stay flat (elem_tag preserved) and place the new
    // element's raw byte in the right slot — the latent-bug check (a tagged result would store a
    // 16-byte TaggedVal and `data as *const u8` would read a zero/garbage byte at index 2).
    #[test]
    fn append_prepend_preserve_flat_u8_representation() {
        unsafe {
            let b = lin_flat_array_alloc_u8(4);
            lin_flat_array_push_u8(b, 1);
            lin_flat_array_push_u8(b, 2);
            // A u8 value crosses as a boxed scalar: small ints box as TAG_INT32 (lin_box_int32),
            // so the item arrives tagged TAG_INT32. lin_push_dyn coerces it into the flat u8 slot.
            let item = alloc_tagged(TAG_INT32, 3);

            // append -> [1,2,3], still flat u8
            let app_box = lin_array_append_dyn(b as *const u8, item as *const u8);
            let app = (*(app_box as *const TaggedVal)).payload as *mut LinArray;
            assert_eq!((*app).elem_tag, TAG_UINT8, "append result must stay flat u8");
            assert_eq!((*app).len, 3);
            let bytes = std::slice::from_raw_parts((*app).data as *const u8, 3);
            assert_eq!(bytes, &[1u8, 2, 3], "raw packed bytes (NOT zero at idx 2)");

            // prepend -> [3,1,2], still flat u8
            let pre_box = lin_array_prepend_dyn(b as *const u8, item as *const u8);
            let pre = (*(pre_box as *const TaggedVal)).payload as *mut LinArray;
            assert_eq!((*pre).elem_tag, TAG_UINT8, "prepend result must stay flat u8");
            let pbytes = std::slice::from_raw_parts((*pre).data as *const u8, 3);
            assert_eq!(pbytes, &[3u8, 1, 2]);

            // Input `b` is borrowed and unchanged.
            assert_eq!((*b).len, 2);

            // The result arrays (rc=1) are owned by their returned boxes; release via the box
            // exactly once (releasing both the box AND the array directly would double-free).
            lin_tagged_release(app_box);
            lin_tagged_release(pre_box);
            lin_array_release(b);
            lin_tagged_release(item as *mut u8);
        }
    }

    // append/prepend on a TAGGED String array: each copied element AND the item must be
    // RC-retained into the result, so releasing the result frees its own refs without touching
    // the borrowed inputs. Under ASan a missing retain surfaces as a UAF when reading back the
    // strings after the inputs drop; a missing release surfaces as a leak. Loop to amplify.
    #[test]
    fn append_prepend_tagged_strings_rc_balanced() {
        unsafe {
            // Build the growing-accumulator pattern that the pure-Lin/concat path mishandles:
            // acc = append(acc, freshString) in a loop, releasing the previous acc each round.
            let mk = |s: &str| crate::string::lin_string_from_bytes(s.as_ptr(), s.len());
            let mut acc = lin_array_alloc(4); // empty tagged
            (*acc).len = 0;
            for i in 0..200 {
                let s = mk(&format!("item{i}")); // fresh (non-interned) string, rc=1
                let item_box = alloc_tagged(TAG_STR, s as u64); // owns the +1 via this box
                let next_box = lin_array_append_dyn(
                    acc as *const u8, item_box as *const u8,
                );
                // Release the item box (append retained its own ref into the result).
                lin_tagged_release(item_box);
                // Release the previous acc (its elements were retained into next, so they live).
                lin_array_release(acc);
                acc = (*(next_box as *const TaggedVal)).payload as *mut LinArray;
                // Free only the box shell; the inner array survives in `acc`.
                crate::tagged::lin_tagged_free_box(next_box);
            }
            assert_eq!((*acc).len, 200);
            // Read back every string — a UAF here means a retain was missing.
            for i in 0..200usize {
                let elem = (*acc).data.add(i) as *const TaggedVal;
                assert_eq!((*elem).tag, TAG_STR);
                let sp = (*elem).payload as *const crate::string::LinString;
                let want = format!("item{i}");
                let wp = mk(&want);
                assert!(crate::string::lin_string_eq(sp, wp), "element {i} survived RC and matches");
                crate::string::lin_string_release(wp);
            }
            lin_array_release(acc);
        }
    }
}

#[cfg(test)]
mod slice_as_tests {
    use super::*;
    use crate::tagged::*;

    #[test]
    fn slice_as_checks_runtime_layout() {
        unsafe {
            // flat i64 source requested as i32 -> converted flat i32
            let src = lin_flat_array_alloc_i64(4);
            for v in [1i64, 2, 3, 4] { lin_flat_array_push_i64(src, v); }
            let out = lin_array_slice_as(src, 1, 4, TAG_INT32);
            assert_eq!((*out).elem_tag, TAG_INT32);
            assert_eq!((*out).len, 3);
            assert_eq!(*((*out).data as *const i32).add(2), 4);
            // same tag -> raw flat slice
            let same = lin_array_slice_as(src, 2, 4, TAG_INT64);
            assert_eq!((*same).elem_tag, TAG_INT64);
            assert_eq!(*((*same).data as *const i64), 3);
            // flat f32 source requested as f64
            let fsrc = lin_flat_array_alloc_f32(2);
            lin_flat_array_push_f32(fsrc, 1.5);
            lin_flat_array_push_f32(fsrc, 2.5);
            let f = lin_array_slice_as(fsrc, 1, 2, TAG_FLOAT64);
            assert_eq!((*f).elem_tag, TAG_FLOAT64);
            assert_eq!(*((*f).data as *const f64), 2.5);
            // tagged request from a flat source
            let t = lin_array_slice_as(src, 0, 2, 0xFF);
            assert_eq!((*t).elem_tag, 0xFF);
            assert_eq!((*t).len, 2);
        }
    }
}

/// A tagged number as an integer or a float, and which of the two it is. `None` for any other value.
#[inline]
fn flat_number(vtag: u8, payload: u64) -> Option<(i128, f64, bool)> {
    use crate::tagged::*;
    Some(match vtag {
        TAG_INT8 => ((payload as i8) as i128, 0.0, false),
        TAG_INT16 => ((payload as i16) as i128, 0.0, false),
        TAG_INT32 => ((payload as i32) as i128, 0.0, false),
        TAG_INT64 => ((payload as i64) as i128, 0.0, false),
        TAG_UINT8 => ((payload as u8) as i128, 0.0, false),
        TAG_UINT16 => ((payload as u16) as i128, 0.0, false),
        TAG_UINT32 => ((payload as u32) as i128, 0.0, false),
        TAG_UINT64 => (payload as i128, 0.0, false),
        TAG_FLOAT32 => (0, f32::from_bits(payload as u32) as f64, true),
        TAG_FLOAT64 => (0, f64::from_bits(payload), true),
        _ => return None,
    })
}

/// Write element `o` of the flat buffer `d`, of element kind `elem_tag`.
#[inline]
unsafe fn store_flat_number(d: *mut u8, o: usize, elem_tag: u8, (iv, fv, is_f): (i128, f64, bool)) {
    use crate::tagged::*;
    match elem_tag {
        TAG_INT32 => *(d as *mut i32).add(o) = iv as i32,
        TAG_UINT32 => *(d as *mut u32).add(o) = iv as u32,
        TAG_INT64 => *(d as *mut i64).add(o) = iv as i64,
        TAG_UINT64 => *(d as *mut u64).add(o) = iv as u64,
        TAG_INT8 => *(d as *mut i8).add(o) = iv as i8,
        TAG_UINT8 => *d.add(o) = iv as u8,
        TAG_INT16 => *(d as *mut i16).add(o) = iv as i16,
        TAG_UINT16 => *(d as *mut u16).add(o) = iv as u16,
        TAG_FLOAT32 => *(d as *mut f32).add(o) = if is_f { fv as f32 } else { iv as f32 },
        TAG_FLOAT64 => *(d as *mut f64).add(o) = if is_f { fv } else { iv as f64 },
        _ => {}
    }
}

/// An empty flat number array, to be filled with [`number_list_push`].
pub(crate) unsafe fn number_list_alloc(elem_tag: u8) -> *mut LinArray {
    let (esize, ealign) = flat_elem_size_align(elem_tag);
    let out = alloc_header();
    (*out).refcount = 1;
    (*out).elem_tag = elem_tag;
    (*out)._pad3 = [0; 3];
    (*out).len = 0;
    (*out).cap = 4;
    (*out).data = alloc(Layout::from_size_align_unchecked(esize * 4, ealign)) as *mut LinArrayElem;
    out
}

/// Append a number to an array from [`number_list_alloc`]. False, and nothing appended, for a value
/// that is not a number or is a float the list's integers would have to take.
#[inline]
pub(crate) unsafe fn number_list_push(arr: *mut LinArray, vtag: u8, payload: u64) -> bool {
    use crate::tagged::*;
    let elem_tag = (*arr).elem_tag;
    let Some(number) = flat_number(vtag, payload) else { return false };
    if number.2 && !matches!(elem_tag, TAG_FLOAT32 | TAG_FLOAT64) {
        return false;
    }
    let len = (*arr).len;
    if len == (*arr).cap {
        resize_number_list(arr, len * 2);
    }
    store_flat_number((*arr).data as *mut u8, len as usize, elem_tag, number);
    (*arr).len = len + 1;
    true
}

/// Give back the room a filled array does not use.
pub(crate) unsafe fn number_list_fit(arr: *mut LinArray) {
    let cap = (*arr).len.max(4);
    if cap != (*arr).cap {
        resize_number_list(arr, cap);
    }
}

unsafe fn resize_number_list(arr: *mut LinArray, cap: u64) {
    let (esize, ealign) = flat_elem_size_align((*arr).elem_tag);
    let old = Layout::from_size_align_unchecked(esize * (*arr).cap as usize, ealign);
    (*arr).data = realloc((*arr).data as *mut u8, old, esize * cap as usize) as *mut LinArrayElem;
    (*arr).cap = cap;
}

/// (#154) View an array reached through `AnyVal` as a FLAT scalar array of element kind
/// `elem_tag` (the target `Int32[]`/`Float64[]`/`UInt8[]`/... of a `val xs: Int32[] = anyVal`
/// coercion). Always returns a +1-owned array:
/// - same flat kind: the SAME buffer, retained (an alias, exactly as a typed view always was);
/// - a TAGGED (0xFF) or different-kind flat array: a FRESH flat array of `elem_tag`, each element
///   converted with the numeric widening rules. An element that is not a number (or a float going
///   into an integer buffer) is a clear runtime fault. The source is untouched.
/// A flat reader would otherwise interpret the 16-byte tagged slots at the flat stride (garbage).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_array_as_flat(arr: *mut LinArray, elem_tag: u8) -> *mut LinArray {
    use crate::tagged::*;
    if arr.is_null() {
        return arr;
    }
    if (*arr).elem_tag == elem_tag || matches!((*arr).elem_tag, 0xFE | 0xFD) {
        crate::string::rc_inc!(arr as *mut u32);
        return arr;
    }
    let len = (*arr).len;
    let (esize, ealign) = flat_elem_size_align(elem_tag);
    let cap = len.max(4);
    let out = alloc_header();
    (*out).refcount = 1;
    (*out).elem_tag = elem_tag;
    (*out)._pad3 = [0; 3];
    (*out).len = 0;
    (*out).cap = cap;
    (*out).data = alloc(Layout::from_size_align_unchecked(esize * cap as usize, ealign)) as *mut LinArrayElem;
    let is_float_target = matches!(elem_tag, TAG_FLOAT32 | TAG_FLOAT64);
    for i in 0..len as i64 {
        let b = lin_array_get_tagged(arr, i);
        let (vtag, payload) = if b.is_null() { (TAG_NULL, 0u64) } else { ((*b).tag, (*b).payload) };
        let number = flat_number(vtag, payload);
        if !b.is_null() {
            lin_tagged_release(b as *mut u8);
        }
        if !number.is_some_and(|(_, _, is_f)| !is_f || is_float_target) {
            lin_array_free(out);
            crate::fault::runtime_fault(&format!(
                "Runtime error: cannot convert a {} element to a flat {} array",
                flat_set_value_name(vtag), flat_set_value_name(elem_tag)
            ));
        }
        if let Some(number) = number {
            store_flat_number((*out).data as *mut u8, i as usize, elem_tag, number);
        }
        (*out).len = (i + 1) as u64;
    }
    // A conversion of a copy is a copy.
    if (*arr)._pad3[2] & !FIXED_LENGTH != 0 {
        seal_copy(out);
    } else if (*arr)._pad3[2] != 0 {
        fix_length(out);
    }
    out
}

#[cfg(test)]
mod sealed_ptr_copy_tests {
    use super::*;

    #[test]
    fn slice_range_shares_and_retains_records() {
        static DESC: [u64; 8] = [0; 8];
        unsafe {
            let desc = DESC.as_ptr() as *const u8;
            let mut recs = [[1u32; 8], [1u32; 8], [crate::string::IMMORTAL_RC; 8]];
            let src = lin_sealed_ptr_array_alloc(4, desc);
            for r in recs.iter_mut() {
                (*src).len += 1;
                *((*src).data as *mut *mut u8).add((*src).len as usize - 1) = r.as_mut_ptr() as *mut u8;
            }
            let out = sealed_ptr_array_copy_range(src, 1, 3);
            assert_eq!((*out).len, 2);
            assert_eq!((*out).elem_tag, SEALED_PTR_ARRAY_TAG);
            assert_eq!(recs[0][0], 1);
            assert_eq!(recs[1][0], 2);
            assert_eq!(recs[2][0], crate::string::IMMORTAL_RC);
            assert_eq!(*((*out).data as *const *mut u8), recs[1].as_mut_ptr() as *mut u8);
        }
    }
}

#[cfg(test)]
mod header_layout_tests {
    use super::LinArray;
    use std::mem::{offset_of, size_of};

    /// The codegen emits constant `LinArray` headers (`const_empty_array_global`); its layout test pins the same numbers.
    #[test]
    fn lin_array_header_layout_matches_codegen_constant() {
        assert_eq!(
            [offset_of!(LinArray, refcount), offset_of!(LinArray, elem_tag), offset_of!(LinArray, len), offset_of!(LinArray, cap), offset_of!(LinArray, data), offset_of!(LinArray, elem_stride), offset_of!(LinArray, front), offset_of!(LinArray, elem_desc), offset_of!(LinArray, elem_named_desc), offset_of!(LinArray, elem_drop)],
            [0, 4, 8, 16, 24, 32, 36, 40, 48, 56]
        );
        assert_eq!(size_of::<LinArray>(), 64);
    }
}

#[cfg(test)]
mod unshare_tests {
    use super::*;

    unsafe fn one_elem_array(inner: *mut LinArray) -> *mut LinArray {
        let arr = lin_array_alloc(4);
        let slot = (*arr).data;
        (*slot).tag = crate::tagged::TAG_ARRAY;
        (*slot).payload = inner as u64;
        (*arr).len = 1;
        arr
    }

    #[test]
    fn sole_owner_is_returned_unchanged() {
        unsafe {
            let arr = one_elem_array(lin_array_alloc(4));
            assert_eq!(lin_tagged_array_unshare(arr), arr);
            lin_array_release(arr);
        }
    }

    #[test]
    fn shared_array_is_copied_and_the_original_left_intact() {
        unsafe {
            let inner = lin_array_alloc(4);
            let arr = one_elem_array(inner);
            crate::string::rc_inc!(arr as *mut u32);
            let out = lin_tagged_array_unshare(arr);
            assert_ne!(out, arr);
            assert_eq!((*arr).refcount, 1);
            assert_eq!((*out).refcount, 1);
            assert_eq!((*inner).refcount, 2);
            (*(*out).data).tag = crate::tagged::TAG_NULL;
            assert_eq!((*(*arr).data).tag, crate::tagged::TAG_ARRAY);
            (*(*out).data).tag = crate::tagged::TAG_ARRAY;
            lin_array_release(out);
            lin_array_release(arr);
        }
    }
}

#[cfg(test)]
mod reserve_tests {
    use super::*;

    #[test]
    fn a_reservation_that_cannot_be_made_is_not_made() {
        // With the report of a failed allocation in place, as a compiled program has it.
        crate::configure_allocator();
        unsafe {
            let arr = lin_array_alloc(4);
            for len in [u64::MAX, u64::MAX / 32, 1 << 50] {
                lin_array_reserve_filtered(arr, len);
                assert_eq!((*arr).cap, 4);
            }
            lin_array_reserve_filtered(arr, 1000);
            assert_eq!((*arr).cap, 1000);
            lin_array_release(arr);
        }
    }
}
