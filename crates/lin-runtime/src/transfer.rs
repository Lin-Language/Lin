//! Transfer-by-deep-copy for crossing a thread boundary (ADR-041, Option C).
//!
//! When a value or a thunk's captured environment crosses into another OS thread, Lin
//! copies it so each thread owns a private, disjoint object graph — refcounts stay
//! non-atomic because nothing is shared. The set of values that can cross is exactly the
//! *transferable* types (the checker forbids `Function`/`Iterator`/cyclic graphs at a
//! boundary), so a deep copy is total and bounded.
//!
//! Two entry points:
//!   * `lin_transfer_clone(TaggedVal*)` — deep-copies a transferable value graph (scalars,
//!     strings, arrays, objects, recursively). Used for the closure's captured `val`s and
//!     (defensively) for results. Immortal/interned strings are shared, not copied (never
//!     mutated or freed). A CACHED scalar box (a small int or a bool: an immutable static that no
//!     release frees) is returned as the SAME pointer rather than a fresh `alloc_tagged`; every
//!     other box is a new allocation. `Shared`/`Frozen` boxes (Phases 6-7) will be shared by
//!     atomic-refcount bump, not copied through — handled when those types land.
//!   * `transfer_clone_env(env_ptr, desc)` — deep-copies a closure's env allocation using the
//!     codegen-emitted capture descriptor (passed in from the closure's offset-40 slot, PERFORMANCE.md § Closure captures)
//!     recording each slot's kind.

use crate::tagged::{TaggedVal, TAG_STR, TAG_ARRAY};
use crate::string::{LinString, lin_string_alloc, IMMORTAL_RC};
use crate::array::{LinArray, lin_array_alloc};

/// Deep-copy a `LinString`. Immortal (interned literal) strings are shared as-is — they are
/// never mutated or freed, so concurrent reads of their bytes/refcount are race-free.
unsafe fn clone_string<const LOCAL: bool>(s: *const LinString) -> *mut LinString {
    if s.is_null() {
        return std::ptr::null_mut();
    }
    if crate::string::rc_is_frozen(crate::string::rc_peek(&(*s).refcount)) {
        return s as *mut LinString;
    }
    if LOCAL {
        crate::string::lin_string_inc_ref(s as *mut LinString);
        return s as *mut LinString;
    }
    let len = (*s).len;
    let fresh = lin_string_alloc(len as usize);
    if len > 0 {
        std::ptr::copy_nonoverlapping((*s).data.as_ptr(), (*fresh).data.as_mut_ptr(), len as usize);
    }
    fresh
}

/// Deep-copy a `LinMap` (`{ String: T }` index-signature container) for cross-thread transfer.
/// Share-nothing: allocate a fresh map and re-insert a DEEP CLONE of every live key/value pair, so
/// the worker owns a private, disjoint graph. Keys are cloned strings; each value's heap payload is
/// recursively transferred via `transfer_payload` (scalars copy verbatim; strings/arrays/objects/
/// nested maps deep-copy). The fresh map has refcount 1; `lin_map_set` takes its own +1 on each
/// inserted key + value payload, so we DROP our construction references afterwards (release the
/// cloned key; release the cloned value payload via a temporary box) to leave exactly the map's own
/// +1 per entry. Frozen/immortal maps are shared read-only (zero-copy), mirroring clone_array.
/// Deep-clone ONE tagged value for cross-thread transfer, returning a fully independent
/// `(tag, payload)` that shares NO pointer with `src` (the transfer invariant, ADR-041).
/// TAG_RECORD transfers as a fresh deep-copied sealed struct (TAG_RECORD) via clone_sealed (no
/// intermediate LinMap). TAG_SUMNODE materialises to a fresh LinMap and transfers as TAG_MAP.
/// Every other tag keeps its tag with a deep-cloned payload via `transfer_payload` (scalars
/// verbatim; string/array/map deep-copy; Shared/TarEntry retained). Used by `clone_map`,
/// `clone_array`, and the CAP_OBJECT env clone so they share one correct implementation.
pub(crate) unsafe fn transfer_clone_value<const LOCAL: bool>(src: &TaggedVal) -> TaggedVal {
    use crate::tagged::{TAG_MAP, TAG_RECORD, TAG_SUMNODE};
    if src.tag == TAG_RECORD {
        // Deep-copy the sealed struct directly via clone_sealed (descriptor-walk, no intermediate LinMap).
        // The clone is a fresh TAG_RECORD owned by the worker thread — no aliasing with the source.
        let cloned = clone_sealed::<LOCAL>(src.payload as *const u8);
        TaggedVal { tag: TAG_RECORD, _pad: [0; 7], payload: cloned as u64 }
    } else if src.tag == TAG_SUMNODE && !LOCAL && is_frozen(src.payload as *const u8) {
        *src
    } else if src.tag == TAG_SUMNODE {
        // KEEP-PACKED-THROUGH-RECORD-FIELDS thread-transfer: a kept-packed `*SumNode` value MUST
        // NOT cross the thread boundary by pointer (it would alias → cross-thread double-free).
        // Materialise it to a fresh +1 LinMap, deep-clone that, and transfer as a uniform TAG_MAP.
        let map = crate::sumnode::lin_sumnode_materialize(src.payload as *mut u8);
        let cloned = clone_map::<LOCAL>(map as *const crate::map::LinMap);
        if !map.is_null() { crate::map::lin_map_release(map as *mut crate::map::LinMap); }
        TaggedVal { tag: TAG_MAP, _pad: [0; 7], payload: cloned as u64 }
    } else {
        let payload = transfer_payload::<LOCAL>(src.tag, src.payload);
        TaggedVal { tag: src.tag, _pad: [0; 7], payload }
    }
}

unsafe fn clone_map<const LOCAL: bool>(src: *const crate::map::LinMap) -> *mut crate::map::LinMap {
    if src.is_null() {
        return std::ptr::null_mut();
    }
    if crate::string::rc_is_frozen(crate::string::rc_peek(&(*src).refcount)) && !LOCAL {
        return src as *mut crate::map::LinMap;
    }
    once_on_path(src.cast(), |s| copy_map::<LOCAL>(s.cast()).cast()).cast()
}

#[inline(always)]
unsafe fn copy_map<const LOCAL: bool>(src: *const crate::map::LinMap) -> *mut crate::map::LinMap {
    let dst = crate::map::lin_map_alloc(
        (*src).len,
        (*src).key_kind | if (*src).key_unsigned() { crate::map::KEY_FLAG_UNSIGNED } else { 0 },
    );
    let len = (*src).len as usize;
    // Iterate the source's INSERTION-ORDER key list (not raw hash slots) so the clone preserves
    // declaration order (option A: insertion order everywhere). Inserting in this sequence rebuilds
    // the destination's own order array identically.
    if len > 0 && !(*src).order.is_null() {
        let is_int = crate::map::map_is_int_keyed(src);
        for i in 0..len {
            let key_bits = crate::map::order_key(src, i);
            // Fetch the value slot for this ordered key.
            let found = if is_int {
                crate::map::map_value_int(src, key_bits as i64)
            } else {
                crate::map::map_value(src, key_bits as *const crate::string::LinString)
            };
            let Some(vsrc) = found else {
                continue; // key vanished — defensive, should not happen
            };
            let v = transfer_clone_value::<LOCAL>(&vsrc);
            // Insert into the destination map. For String maps, deep-clone the key; for Int maps
            // the key is a scalar (no RC).
            if is_int {
                crate::map::map_store_int(dst, key_bits as i64, &v);
                crate::tagged::release_tagged_payload_pub(&v);
            } else {
                // Deep-clone the string key.
                let key = clone_string::<LOCAL>(key_bits as *mut crate::string::LinString);
                // lin_map_set retains the key (first insert) and retains the value payload.
                crate::map::map_store(dst, key, &v);
                crate::string::lin_string_release(key);
                crate::tagged::release_tagged_payload_pub(&v);
            }
        }
    }
    crate::shape::copy_map_shape(dst, src);
    if !LOCAL && (*src).read_only & crate::map::MAP_FROZEN != 0 {
        (*dst).read_only |= crate::map::MAP_READ_ONLY | crate::map::MAP_FROZEN;
    }
    dst
}

/// Deep-copy a sealed record (sealed-records Stages 1–2). Share-nothing: allocate a fresh struct of
/// the same byte `size` (read from offset 4) carrying the same field descriptor (offset 8), copy the
/// field bytes verbatim (this gets every SCALAR field right in one move), then — for each HEAP field
/// Whether the header at `p` (a string, list, map, record or sum node) has the immortal count, so that
/// every thread may use the value as it is.
#[inline(always)]
unsafe fn is_frozen(p: *const u8) -> bool {
    crate::string::rc_is_frozen(crate::string::rc_peek(p.cast()))
}

/// A copy a conversion made of a frozen record stays read-only in the copy another thread is given.
unsafe fn keep_frozen_mark(src: *const u8, fresh: *mut u8) {
    let flags = crate::sealed::header_flags(src);
    if flags & crate::sealed::FROZEN_BIT != 0 {
        *(fresh as *mut u32).add(1) |= crate::sealed::READ_ONLY_BIT | crate::sealed::FROZEN_BIT;
    }
}

/// Deep-copy a `*SumNode` for cross-thread transfer. Allocates a fresh SumNode of the same total
/// size (read from header offset 4) and descriptor, byte-copies the header+payload, then recursively
/// deep-clones any heap fields listed in the variant's SumDesc entry. The fresh node has refcount 1.
pub(crate) unsafe fn clone_sumnode<const LOCAL: bool>(src: *mut u8) -> *mut u8 {
    if src.is_null() {
        return std::ptr::null_mut();
    }
    if !LOCAL && is_frozen(src) {
        return src;
    }
    once_on_path(src, |s| copy_sumnode::<LOCAL>(s.cast_mut()))
}

unsafe fn copy_sumnode<const LOCAL: bool>(src: *mut u8) -> *mut u8 {
    // Header: [u32 rc | u32 size | u64 desc_ptr | u32 tag | u32 pad | payload...]
    let size = crate::sealed::header_size(src);
    let desc = *((src.add(8)) as *const *const u8); // SumDesc ptr @ 8
    let fresh = crate::sumnode::lin_sumnode_alloc(size, desc);
    if !LOCAL {
        keep_frozen_mark(src, fresh);
    }
    // Byte-copy the entire node (header + payload). The tag, scalar fields, and heap pointers are
    // all set; rc on fresh is 1 (correct), size and desc were set by alloc. Heap slots temporarily
    // ALIAS the source — fixed below via the variant's SumDesc heap-field table.
    // Copy from the inline TAG (offset 16, inside the 24-byte header) on: `lin_sumnode_alloc`
    // sets only rc / size / desc, so starting at the payload (24) left every clone tagged as
    // variant 0 (a cross-thread `*SumNode` read back as the wrong variant, PERFORMANCE.md § Nullable sums).
    let tag_off = crate::sumnode::SUMNODE_TAG_OFFSET;
    if size > tag_off {
        std::ptr::copy_nonoverlapping(src.add(tag_off), fresh.add(tag_off), size - tag_off);
    }
    // Deep-clone heap fields using the SumDesc variant table (the tag was copied above).
    crate::sumnode::for_each_variant_slot(fresh, desc, false, |slot| {
        use crate::sumnode::VariantSlot;
        let (p, f): (*mut *mut u8, unsafe fn(*mut u8) -> *mut u8) = match slot {
            VariantSlot::Tagged(tv) => {
                *tv = transfer_clone_value::<LOCAL>(&*tv);
                return;
            }
            VariantSlot::Str(p) => (p, |x| clone_string::<LOCAL>(x as *const LinString) as *mut u8),
            VariantSlot::Array(p) => (p, |x| clone_array::<LOCAL>(x as *const LinArray) as *mut u8),
            VariantSlot::Sealed(p) => (p, |x| clone_sealed::<LOCAL>(x as *const u8)),
            VariantSlot::Child(p) => (p, |x| clone_sumnode::<LOCAL>(x)),
            VariantSlot::Map(p) => (p, |x| clone_map::<LOCAL>(x as *const crate::map::LinMap) as *mut u8),
        };
        if !(*p).is_null() {
            *p = f(*p);
        }
    });
    fresh
}

/// Deep-copy a sealed struct (`lin_sealed_alloc` allocation) for cross-thread transfer. Allocates a
/// fresh struct of the same size and descriptor, byte-copies the payload, then for each heap field
/// listed in the descriptor — OVERWRITE its pointer slot with a DEEP CLONE of the payload (string →
/// clone_string, array → clone_array, nested sealed → clone_sealed recursively). The verbatim copy
/// would otherwise leave a heap slot ALIASING the source's payload (a cross-thread share, which the
/// transfer model forbids); replacing each heap slot with a fresh +1 clone makes the copy disjoint.
/// The fresh struct has refcount 1 (set by `lin_sealed_alloc`); each cloned heap field is +1 owned.
unsafe fn clone_sealed<const LOCAL: bool>(src: *const u8) -> *mut u8 {
    if src.is_null() {
        return std::ptr::null_mut();
    }
    // A frozen record is shared like a frozen array or map. A copy per thread would also put counts
    // that different threads write side by side on one cache line.
    if !LOCAL && is_frozen(src) {
        return src as *mut u8;
    }
    once_on_path(src, |s| copy_sealed::<LOCAL>(s))
}

#[inline(always)]
unsafe fn copy_sealed<const LOCAL: bool>(src: *const u8) -> *mut u8 {
    let size = crate::sealed::header_size(src);
    let desc = *((src.add(8)) as *const *const u8);   // heap descriptor @ 8
    let named_desc = *((src.add(16)) as *const *const u8); // named descriptor @ 16 (SEALED_HEADER=24)
    let fresh = crate::sealed::lin_sealed_alloc(size, desc, named_desc);
    if !LOCAL {
        keep_frozen_mark(src, fresh);
    }
    // Copy the field payload (everything past the 24-byte header). Scalars are now correct; heap
    // field slots currently ALIAS the source — fixed below. The header's rc/size/desc on `fresh`
    // are already correct from the alloc.
    if size > crate::sealed::SEALED_HEADER {
        std::ptr::copy_nonoverlapping(
            src.add(crate::sealed::SEALED_HEADER),
            fresh.add(crate::sealed::SEALED_HEADER),
            size - crate::sealed::SEALED_HEADER,
        );
    }
    // Deep-clone each heap field, replacing the aliased pointer with a private +1 copy.
    crate::sealed::for_each_slot(fresh, desc, 0, |s| clone_slot::<LOCAL>(s));
    fresh
}

/// Replace one decoded descriptor slot (currently ALIASING the source after a byte copy) with a
/// private deep clone. Shared by the struct and the array-element walks.
#[inline]
unsafe fn clone_slot<const LOCAL: bool>(slot: crate::sealed::Slot) {
    use crate::sealed::{PtrKind, Slot};
    match slot {
        // Inline tagged slot: deep-clone the value by tag.
        Slot::Tagged(tv) => *tv = transfer_clone_value::<LOCAL>(&*tv),
        Slot::Ptr(kind, p) => {
            let payload = *p;
            if payload.is_null() {
                return;
            }
            *p = match kind {
                PtrKind::Str => clone_string::<LOCAL>(payload as *const LinString) as *mut u8,
                PtrKind::Array => clone_array::<LOCAL>(payload as *const LinArray) as *mut u8,
                PtrKind::Sealed => clone_sealed::<LOCAL>(payload as *const u8),
                PtrKind::Map => clone_map::<LOCAL>(payload as *const crate::map::LinMap) as *mut u8,
                PtrKind::SumNode => clone_sumnode::<LOCAL>(payload),
            };
        }
    }
}

/// Deep-copy a SEALED-RECORD packed array (`elem_tag == 0xFE`, PERFORMANCE.md § Representation is determined by the type) for cross-thread
/// transfer. Share-nothing: allocate a fresh `0xFE` array with the SAME `elem_stride`, `elem_desc`
/// (heap-only RC descriptor) and `elem_named_desc` (the boxed-reader materialise descriptor),
/// byte-copy the contiguous packed element buffer (every SCALAR field correct in one move), then —
/// for each element — DEEP-CLONE each heap field listed in the descriptor, overwriting the aliased
/// pointer with a private +1 copy. This mirrors `clone_sealed` (a standalone struct) but over a
/// header-LESS element payload, so field offsets are rebased by `-SEALED_HEADER` exactly like
/// `release_sealed_array_elems` / `release_payload_fields`. A scalar-only record (NULL `elem_desc`)
/// is a pure buffer copy (no inner heap to clone). The fresh array has refcount 1; each cloned heap
/// field is +1 owned by its element slot — so the worker's later `lin_array_release` (which walks
/// the same descriptor via `release_sealed_array_elems`) frees them exactly once, on the worker.
unsafe fn clone_sealed_array<const LOCAL: bool>(src: *const LinArray) -> *mut LinArray {
    let len = (*src).len;
    let stride = (*src).elem_stride as u64;
    let desc = (*src).elem_desc;
    let named = (*src).elem_named_desc;
    // Allocate a fresh 0xFE array of the same stride/desc, capacity >= len.
    let dst = crate::array::lin_sealed_array_alloc(len.max(4), stride, desc, named);
    (*dst).len = len;
    // Byte-copy the packed element buffer verbatim. Scalars are now correct; heap-field pointer
    // slots currently ALIAS the source's payloads — fixed per element below.
    if len > 0 && stride > 0 {
        std::ptr::copy_nonoverlapping(
            (*src).data as *const u8,
            (*dst).data as *mut u8,
            (len * stride) as usize,
        );
    }
    // Deep-clone each element's heap fields, replacing each aliased pointer with a private +1 copy.
    // NULL desc (scalar-only) -> nothing to do.
    for ei in 0..len as usize {
        let payload = ((*dst).data as *mut u8).add(ei * stride as usize);
        crate::sealed::for_each_slot(payload, desc, crate::sealed::SEALED_HEADER, |s| clone_slot::<LOCAL>(s));
    }
    dst
}

/// The `deepClone` of a packed record array: a pointer-backed one, as compiled code takes the copy to
/// be when it pushes to it or stores a record into it. `frozen()` is what packs the source.
unsafe fn unpack_sealed_array(src: *const LinArray) -> *mut LinArray {
    let named = (*src).elem_named_desc;
    let heap_desc = crate::sealed::build_heap_desc_from_named_desc(named);
    let dst = crate::array::lin_sealed_ptr_array_alloc_with((*src).len.max(4), named, heap_desc);
    for i in 0..(*src).len {
        let boxed = crate::array::lin_array_get_tagged(src, i as i64);
        let record = (*(boxed as *const TaggedVal)).payload as *const u8;
        crate::array::lin_sealed_ptr_array_push_owned(dst, copy_sealed::<true>(record));
        crate::tagged::lin_tagged_release(boxed as *mut u8);
    }
    dst
}

/// Deep-copy a pointer-backed sealed-record array (`elem_tag == 0xFD`, Stage 1) for cross-thread
/// transfer. Share-nothing: allocate a fresh 0xFD array, then for each slot deep-clone the sealed
/// struct pointer via `clone_sealed`. The clone starts at rc=1 (from `clone_sealed`/alloc); we push
/// it to the new array with `lin_sealed_ptr_array_push` (which retains → rc=2), then release our
/// construction reference (rc=1). Worker's later `lin_array_release` will release each slot once.
unsafe fn clone_sealed_ptr_array<const LOCAL: bool>(src: *const LinArray) -> *mut LinArray {
    let len = (*src).len;
    let named = (*src).elem_named_desc;
    let dst = crate::array::lin_sealed_ptr_array_alloc_with(len.max(4), named, (*src).elem_desc);
    let slots = (*src).data as *const *mut u8;
    let flat = (*src).elem_desc.is_null();
    for i in 0..len as usize {
        let sptr = *slots.add(i);
        if sptr.is_null() {
            continue; // null slots don't occur in valid 0xFD arrays; skip to preserve length
        }
        if flat && (LOCAL || !is_frozen(sptr)) {
            crate::array::lin_sealed_ptr_array_push_owned(dst, copy_flat_record(sptr));
            continue;
        }
        let cloned = clone_sealed::<LOCAL>(sptr);             // rc=1 from alloc
        crate::array::lin_sealed_ptr_array_push(dst, cloned); // retains → rc=2
        crate::sealed::lin_sealed_release_self(cloned);        // release our ref → rc=1
    }
    dst
}

/// A writable copy, with a count of 1, of a record that has no heap field: its whole block, without
/// the zeroing and the slot walk of [`copy_sealed`].
#[inline(always)]
unsafe fn copy_flat_record(src: *const u8) -> *mut u8 {
    let size = crate::sealed::header_size(src);
    let layout = std::alloc::Layout::from_size_align_unchecked(size, 8);
    let fresh = crate::alloc_object(layout);
    if fresh.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    std::ptr::copy_nonoverlapping(src, fresh, size);
    *(fresh as *mut u32) = 1;
    // The size word of the source may carry the flags of a read-only or shared copy.
    *(fresh as *mut u32).add(1) = size as u32;
    fresh
}

/// Deep-copy a `LinArray`, flat, tagged, or sealed-packed. Flat scalar arrays copy their raw buffer;
/// tagged arrays recursively transfer each element; sealed-packed (`0xFE`) arrays deep-copy the
/// packed buffer + each element's heap fields (`clone_sealed_array`); pointer-backed sealed arrays
/// (`0xFD`) deep-copy each struct pointer slot (`clone_sealed_ptr_array`).
pub(crate) unsafe fn clone_array<const LOCAL: bool>(src: *const LinArray) -> *mut LinArray {
    if src.is_null() {
        return std::ptr::null_mut();
    }
    // Frozen arrays are immutable and shared read-only across threads: share by reference (zero-copy),
    // never deep-copy through (Frozen<T>, ADR-044). Safe because their contents and refcount are never
    // written. An array reachable from a module global (shared count) is writable, so it is copied like
    // any other: share-nothing (ADR-041).
    if crate::string::rc_is_frozen(crate::string::rc_peek(&(*src).refcount)) && !LOCAL {
        return src as *mut LinArray;
    }
    once_on_path(src.cast(), |s| copy_array::<LOCAL>(s.cast()).cast()).cast()
}

#[inline(always)]
unsafe fn copy_array<const LOCAL: bool>(src: *const LinArray) -> *mut LinArray {
    let len = (*src).len;
    let elem_tag = (*src).elem_tag;
    if elem_tag == crate::array::SEALED_ARRAY_TAG {
        // Sealed-record packed array: deep-copy the packed buffer + each element's heap fields,
        // preserving stride/desc/named_desc. `lin_array_clone_flat` (below) would MIS-SIZE the
        // buffer (it assumes a flat scalar width, not `elem_stride`) and drop the descriptors,
        // corrupting a packed record-array crossing a thread boundary (PERFORMANCE.md § Representation is determined by the type transfer bug).
        return if LOCAL { unpack_sealed_array(src) } else { clone_sealed_array::<LOCAL>(src) };
    }
    if elem_tag == crate::array::SEALED_PTR_ARRAY_TAG {
        // Pointer-backed sealed-record array: each slot is an 8-byte struct pointer.
        // `lin_array_clone_flat` would MIS-SIZE (assumes flat scalar, not 8-byte pointers) and
        // drop the named_desc, corrupting the clone. Deep-copy each struct pointer individually.
        return clone_sealed_ptr_array::<LOCAL>(src);
    }
    if elem_tag != 0xFF {
        // Flat scalar array: copy the raw element buffer verbatim (no pointers inside).
        return crate::array::lin_array_clone_flat(src);
    }
    // Tagged array: allocate and transfer each element.
    let dst = lin_array_alloc(len.max(4));
    for i in 0..len as usize {
        let se = (*src).data.add(i);
        let de = (*dst).data.add(i);
        let src_tv = TaggedVal { tag: (*se).tag, _pad: [0; 7], payload: (*se).payload };
        let cloned = transfer_clone_value::<LOCAL>(&src_tv);
        (*de).tag = cloned.tag;
        (*de).payload = cloned.payload;
    }
    (*dst).len = len;
    crate::shape::copy_list_shape(dst, src);
    if (*src)._pad3[2] & crate::array::FIXED_LENGTH != 0 {
        crate::array::fix_length(dst);
    }
    if !LOCAL && (*src)._pad3[2] & crate::array::FROZEN_LIST != 0 {
        crate::array::freeze_header(dst, false);
    }
    dst
}


/// Transfer one tagged payload (the 8-byte field) by kind: scalars copy verbatim; heap
/// pointers are deep-copied.
/// NOTE: TAG_RECORD and TAG_SUMNODE are NOT handled here — `transfer_clone_value` handles them
/// directly (TAG_RECORD via clone_sealed → fresh TAG_RECORD; TAG_SUMNODE via materialize → TAG_MAP).
unsafe fn transfer_payload<const LOCAL: bool>(tag: u8, payload: u64) -> u64 {
    use crate::tagged::{TAG_SHARED, TAG_MAP, TAG_TAR_ENTRY, TAG_BIGNUM, TAG_DECIMAL};
    match tag {
        TAG_STR => clone_string::<LOCAL>(payload as *const LinString) as u64,
        TAG_ARRAY => clone_array::<LOCAL>(payload as *const LinArray) as u64,
        TAG_MAP => clone_map::<LOCAL>(payload as *const crate::map::LinMap) as u64,
        // A promise embedded in a transferred value (a captured `Promise`) is SHARED, not copied:
        // atomic +1; the worker's env release drops it through the TAG_PROMISE arm (ADR-041).
        crate::tagged::TAG_PROMISE => {
            crate::async_rt::lin_promise_retain(payload as *const u8);
            payload
        }
        TAG_SHARED => {
            // Nesting/boundary rule (ADR-041 §2.3.1): a Shared box embedded in a transferred
            // value is NOT deep-copied through — bump its atomic refcount and SHARE the box.
            crate::shared::lin_shared_retain_box(payload as *const u8);
            payload
        }
        // BigInt / Decimal are opaque, IMMUTABLE, ATOMICALLY-refcounted heap handles (same shape as
        // Shared). They surface to the checker as `AnyVal` (`export type BigInt = AnyVal`), so the
        // async capture/return gate cannot reject them by type — they CAN reach this boundary inside
        // a transferred graph. Previously they fell through to `_ => payload`, aliasing the box across
        // the thread with NO refcount bump → freed when one side released while the other still held
        // it (cross-thread double-free). Retain the box (atomic +1) and share it, exactly like
        // TAG_SHARED: immutable + atomic RC makes sharing sound; the worker's release goes through the
        // matching `lin_bignum_release_box` / `lin_decimal_release_box` arm.
        // A Stream inside a transferred value (a `message`/`request` payload or a worker reply) is an
        // ATOMICALLY-refcounted handle whose backend is internally synchronised, so like Shared it is
        // SHARED across the boundary: retain it (atomic +1). Passing it through verbatim made the
        // copy's release free the sender's stream (use-after-free).
        crate::tagged::TAG_STREAM => {
            // Only a stream whose whole chain is closure-free (an OS source -- file/tcp/process/
            // stdin -- or closure-free adapters over one) can be shared: a `map`/`filter`/`flatMap`
            // over a Lin closure would run that closure, and its non-atomically-refcounted env, on
            // two threads. The failure is recorded (not raised) so the entry point can release the
            // partial copy cleanly and report it.
            if !crate::stream::lin_stream_is_transferable(payload as *const u8) {
                xfer_fail(STREAM_FAIL_MSG);
                return 0;
            }
            crate::stream::lin_stream_retain_box(payload as *const u8);
            payload
        }
        // A thread-pool handle crosses by SHARING: atomic +1 (a worker handle likewise).
        crate::tagged::TAG_HANDLE => {
            crate::async_rt::handle_retain(payload as *const u8);
            payload
        }
        TAG_BIGNUM => {
            crate::bignum::lin_bignum_retain_box(payload as *const u8);
            payload
        }
        TAG_DECIMAL => {
            crate::decimal::lin_decimal_retain_box(payload as *const u8);
            payload
        }
        // A closure inside a transferred value (a record's function field, a `Function` element) is
        // DEEP-COPIED like a captured closure, so each thread owns its own: passing the pointer through
        // aliased one closure across threads under non-atomic RC (a double free). A closure whose env
        // captures something that cannot be copied faults instead of aliasing it.
        crate::tagged::TAG_FUNCTION => {
            if !closure_is_transferable(payload as *const u8) {
                xfer_fail(FUNCTION_FAIL_MSG);
                return 0;
            }
            clone_closure(payload as *const u8) as u64
        }
        // Scalars: copy verbatim. (TAG_FUNCTION is not transferable data — the checker
        // prevents it appearing here; pass through as a last resort.)
        // TarEntry is NOT transferable (holds a shared cursor into a live stream). If one
        // somehow reaches this path despite the checker gate, retain and copy to avoid a dangling
        // pointer in the worker (the worker will then hold an aliased entry, which is incorrect
        // but at least not a UAF — the checker is the primary guard). Ideally this is unreachable.
        TAG_TAR_ENTRY => {
            crate::stream::lin_tar_entry_retain_box(payload as *const u8);
            payload
        }
        _ => payload,
    }
}

const CYCLE_FAIL_MSG: &str = "a value that contains itself cannot be copied";
/// The [`crate::deep::open`] key of a copy.
const COPY: usize = 4;

/// Copy the container at `src`, at any depth. One met again inside itself fails the copy, once the
/// copy is deep enough for that to be noticed.
#[inline(always)]
unsafe fn once_on_path(src: *const u8, copy: unsafe fn(*const u8) -> *mut u8) -> *mut u8 {
    if crate::deep::stack_low() {
        copy_low(src, copy)
    } else {
        copy(src)
    }
}

#[cold]
#[inline(never)]
unsafe fn copy_low(src: *const u8, copy: unsafe fn(*const u8) -> *mut u8) -> *mut u8 {
    crate::deep::walk(|| match crate::deep::open(src as usize, COPY) {
        Some(_open) => copy(src),
        None => {
            xfer_fail(CYCLE_FAIL_MSG);
            std::ptr::null_mut()
        }
    })
}

/// `deepClone(v)`: a copy of `v` sharing nothing that can change.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_deep_clone(p: *const u8) -> *mut u8 {
    match checked_copy::<true>(p) {
        Ok(copy) => copy,
        Err(msg) => crate::fault::runtime_fault(&format!("Runtime error: {msg}")),
    }
}

/// `shallowClone(v)` of a value whose kind is known only here: a new list, map or record holding the
/// same values, and `v` itself when it is none of these.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_shallow_clone(p: *const u8) -> *mut u8 {
    use crate::tagged::{TAG_MAP, TAG_RECORD, TAG_SUMNODE};
    if p.is_null() || crate::tagged::is_cached_box_pub(p) {
        return p as *mut u8;
    }
    let v = &*(p as *const TaggedVal);
    let payload = match v.tag {
        TAG_ARRAY if v.payload != 0 => {
            let src = v.payload as *const LinArray;
            let dst = crate::array::lin_list_copy(src, 0, (*src).len as i64, 0xFF);
            if (*src)._pad3[2] & crate::array::FIXED_LENGTH != 0 {
                crate::array::fix_length(dst);
            }
            dst as u64
        }
        TAG_MAP if v.payload != 0 => {
            let src = v.payload as *const crate::map::LinMap;
            let dst = crate::map::lin_map_alloc(
                (*src).len,
                (*src).key_kind | if (*src).key_unsigned() { crate::map::KEY_FLAG_UNSIGNED } else { 0 },
            );
            crate::map::lin_map_merge(dst, src);
            crate::shape::copy_map_shape(dst, src);
            dst as u64
        }
        TAG_RECORD if v.payload != 0 => shallow_sealed(v.payload as *const u8) as u64,
        TAG_SUMNODE if v.payload != 0 => {
            let map = crate::sumnode::lin_sumnode_materialize(v.payload as *mut u8);
            return crate::tagged::alloc_tagged(TAG_MAP, map as u64);
        }
        _ => {
            crate::tagged::retain_tagged_payload_pub(v);
            v.payload
        }
    };
    crate::tagged::alloc_tagged(v.tag, payload)
}

unsafe fn shallow_sealed(src: *const u8) -> *mut u8 {
    use crate::sealed::{PtrKind, Slot};
    use crate::tagged::{retain_tagged_payload_pub, TAG_MAP, TAG_RECORD, TAG_SUMNODE};
    let size = crate::sealed::header_size(src);
    let desc = *((src.add(8)) as *const *const u8);
    let named_desc = *((src.add(16)) as *const *const u8);
    let fresh = crate::sealed::lin_sealed_alloc(size, desc, named_desc);
    if size > crate::sealed::SEALED_HEADER {
        std::ptr::copy_nonoverlapping(
            src.add(crate::sealed::SEALED_HEADER),
            fresh.add(crate::sealed::SEALED_HEADER),
            size - crate::sealed::SEALED_HEADER,
        );
    }
    crate::sealed::for_each_slot(fresh, desc, 0, |slot| match slot {
        Slot::Tagged(tv) => retain_tagged_payload_pub(&*tv),
        Slot::Ptr(kind, p) => {
            let tag = match kind {
                PtrKind::Str => TAG_STR,
                PtrKind::Array => TAG_ARRAY,
                PtrKind::Sealed => TAG_RECORD,
                PtrKind::Map => TAG_MAP,
                PtrKind::SumNode => TAG_SUMNODE,
            };
            retain_tagged_payload_pub(&TaggedVal { tag, _pad: [0; 7], payload: *p as u64 });
        }
    });
    fresh
}

const STREAM_FAIL_MSG: &str = "this Stream cannot cross a thread boundary; only file/network/process/stdin streams (and simple closure-free adapters over them) can";
const FUNCTION_FAIL_MSG: &str = "a function value inside a transferred value captures a mutable variable or a moved resource (a Stream), or uses a module-level `var`, and cannot cross a thread boundary";

thread_local! {
    /// The first non-transferable value met by the copy in progress on this thread. Copies are
    /// TRANSACTIONAL: a value that cannot cross records its failure here and is copied as a null
    /// payload (so the partial graph stays safely releasable); the entry point then releases the
    /// whole partial copy and reports the failure, so a copy never faults midway and never leaks
    /// the streams it has already retained.
    static XFER_FAILURE: std::cell::RefCell<Option<&'static str>> = const { std::cell::RefCell::new(None) };
}

fn xfer_fail(msg: &'static str) {
    XFER_FAILURE.with(|f| {
        let mut f = f.borrow_mut();
        if f.is_none() {
            *f = Some(msg);
        }
    });
}

fn xfer_reset() {
    XFER_FAILURE.with(|f| *f.borrow_mut() = None);
}

fn xfer_take() -> Option<&'static str> {
    XFER_FAILURE.with(|f| f.borrow_mut().take())
}

/// The raw copy of a boxed value (records, never raises, a non-transferable member).
unsafe fn clone_boxed_raw<const LOCAL: bool>(p: *const u8) -> *mut u8 {
    if p.is_null() {
        return std::ptr::null_mut();
    }
    // A cached scalar box (a small int / bool) is an immutable static that no release ever frees, so
    // it crosses a thread boundary by pointer: no allocation here and no free on the other side.
    if crate::tagged::is_cached_box_pub(p) {
        return p as *mut u8;
    }
    let src = &*(p as *const TaggedVal);
    // Deep-clone the value graph. transfer_clone_value handles the record/sum-node -> LinMap
    // materialisation (Phase 3 dynamic-object unification) and deep-copies every other tag.
    let cloned = transfer_clone_value::<LOCAL>(src);
    crate::tagged::alloc_tagged(cloned.tag, cloned.payload)
}

/// Deep-copy a transferable value graph rooted at a boxed `TaggedVal*` (null copies to null), or
/// `Err(reason)` if some member cannot cross a thread boundary (a closure over a `var`/moved
/// resource, a Stream composed with a closure). On `Err` NOTHING is left allocated or retained, so
/// the caller can turn it into an Error value or a fault without leaking. The caller owns an `Ok`
/// result.
pub unsafe fn transfer_clone_checked(p: *const u8) -> Result<*mut u8, String> {
    checked_copy::<false>(p)
}

/// [`transfer_clone_checked`], or with `LOCAL` the copy of a `deepClone`, which stays on this
/// thread: strings are retained and nothing frozen is shared.
unsafe fn checked_copy<const LOCAL: bool>(p: *const u8) -> Result<*mut u8, String> {
    xfer_reset();
    let copy = clone_boxed_raw::<LOCAL>(p);
    match xfer_take() {
        None => Ok(copy),
        Some(msg) => {
            crate::tagged::lin_tagged_release(copy);
            Err(msg.to_string())
        }
    }
}

/// `transfer_clone_checked` for callers that can only fault: a non-transferable value raises a
/// runtime fault (after the partial copy has been released). The entry point is `C-unwind` so the
/// fault reaches the surrounding async boundary instead of aborting at an `extern "C"` frame.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_transfer_clone(p: *const u8) -> *mut u8 {
    match transfer_clone_checked(p) {
        Ok(copy) => copy,
        Err(msg) => crate::fault::runtime_fault(&format!("Runtime error: {msg}")),
    }
}

// -------------------------------------------------------------------------
// Hand-over without a copy
// -------------------------------------------------------------------------

enum Held {
    Value(TaggedVal),
    Array(*const LinArray),
    Map(*const crate::map::LinMap),
    Record(*const u8),
}

enum Count {
    One,
    Frozen,
    Other,
}

unsafe fn count(rc: *const u32) -> Count {
    let rc = crate::string::rc_peek(rc);
    if rc == 1 {
        Count::One
    } else if crate::string::rc_is_frozen(rc) {
        Count::Frozen
    } else {
        Count::Other
    }
}

/// Whether every heap object reachable from the boxed value `p` is held by that graph alone or is
/// frozen, so that the graph can be given to another thread as it is: no program can tell it from
/// its deep copy. Anything a copy would rebuild differently (a read-only or packed sum value) or
/// that is bound to a thread (a function, a stream) makes the answer no. Stops at the first such
/// object.
pub(crate) unsafe fn solely_owned(p: *const u8) -> bool {
    if p.is_null() || crate::tagged::is_cached_box_pub(p) {
        return true;
    }
    let mut pending: Vec<Held> = Vec::new();
    hold_value(&*(p as *const TaggedVal), &mut pending) && hold_all(pending)
}

/// [`solely_owned`] for a captured word of kind `kind`.
unsafe fn solely_owned_capture(kind: u8, word: *const u8) -> bool {
    let root = match kind {
        CAP_STR => return hold_string(word as *const LinString),
        CAP_ARRAY => Held::Array(word as *const LinArray),
        CAP_OBJECT => Held::Map(word as *const crate::map::LinMap),
        CAP_SEALED => Held::Record(word),
        CAP_TAGGED => return solely_owned(word),
        _ => return false,
    };
    hold_all(vec![root])
}

unsafe fn hold_all(mut pending: Vec<Held>) -> bool {
    while let Some(held) = pending.pop() {
        let ok = match held {
            Held::Value(v) => hold_value(&v, &mut pending),
            Held::Array(a) => hold_array(a, &mut pending),
            Held::Map(m) => hold_map(m, &mut pending),
            Held::Record(r) => hold_record(r, &mut pending),
        };
        if !ok {
            return false;
        }
    }
    true
}

unsafe fn hold_string(s: *const LinString) -> bool {
    s.is_null() || !matches!(count(std::ptr::addr_of!((*s).refcount)), Count::Other)
}

/// Check one value, queueing the container it points to.
unsafe fn hold_value(v: &TaggedVal, pending: &mut Vec<Held>) -> bool {
    use crate::tagged::*;
    match v.tag {
        TAG_STR => hold_string(v.payload as *const LinString),
        TAG_ARRAY => {
            pending.push(Held::Array(v.payload as *const LinArray));
            true
        }
        TAG_MAP => {
            pending.push(Held::Map(v.payload as *const crate::map::LinMap));
            true
        }
        TAG_RECORD => {
            pending.push(Held::Record(v.payload as *const u8));
            true
        }
        // Atomically counted, and shared by a copy too.
        TAG_PROMISE | TAG_SHARED | TAG_HANDLE | TAG_BIGNUM | TAG_DECIMAL => true,
        TAG_SUMNODE | TAG_FUNCTION | TAG_STREAM | TAG_TAR_ENTRY => false,
        tag => tag <= TAG_FLOAT64,
    }
}

unsafe fn hold_array(a: *const LinArray, pending: &mut Vec<Held>) -> bool {
    if a.is_null() {
        return true;
    }
    match count(std::ptr::addr_of!((*a).refcount)) {
        Count::Frozen => return true,
        Count::Other => return false,
        Count::One => {}
    }
    // A read-only copy or a view becomes an ordinary list when copied.
    if (*a)._pad3[1] != 0 || (*a)._pad3[2] & !crate::array::FIXED_LENGTH != 0 {
        return false;
    }
    let len = (*a).len as usize;
    match (*a).elem_tag {
        0xFF => {
            for i in 0..len {
                let e = (*a).data.add(i);
                if !hold_value(&TaggedVal { tag: (*e).tag, _pad: [0; 7], payload: (*e).payload }, pending) {
                    return false;
                }
            }
            true
        }
        crate::array::SEALED_ARRAY_TAG => {
            let (desc, stride) = ((*a).elem_desc, (*a).elem_stride as usize);
            if desc.is_null() {
                return true;
            }
            (0..len).all(|i| {
                hold_slots(((*a).data as *mut u8).add(i * stride), desc, crate::sealed::SEALED_HEADER, pending)
            })
        }
        crate::array::SEALED_PTR_ARRAY_TAG => {
            let slots = (*a).data as *const *const u8;
            (0..len).all(|i| hold_record(*slots.add(i), pending))
        }
        _ => true,
    }
}

unsafe fn hold_record(r: *const u8, pending: &mut Vec<Held>) -> bool {
    if r.is_null() {
        return true;
    }
    if !matches!(count(r as *const u32), Count::One) || crate::sealed::header_flags(r) != 0 {
        return false;
    }
    hold_slots(r as *mut u8, *(r.add(8) as *const *const u8), 0, pending)
}

unsafe fn hold_slots(base: *mut u8, desc: *const u8, rebase: usize, pending: &mut Vec<Held>) -> bool {
    use crate::sealed::{PtrKind, Slot};
    let mut ok = true;
    crate::sealed::for_each_slot(base, desc, rebase, |slot| {
        if !ok {
            return;
        }
        ok = match slot {
            Slot::Tagged(v) => hold_value(&*v, pending),
            Slot::Ptr(kind, p) => {
                let p = *p;
                match kind {
                    _ if p.is_null() => true,
                    PtrKind::Str => hold_string(p as *const LinString),
                    PtrKind::Array => {
                        pending.push(Held::Array(p as *const LinArray));
                        true
                    }
                    PtrKind::Map => {
                        pending.push(Held::Map(p as *const crate::map::LinMap));
                        true
                    }
                    PtrKind::Sealed => {
                        pending.push(Held::Record(p as *const u8));
                        true
                    }
                    PtrKind::SumNode => false,
                }
            }
        };
    });
    ok
}

unsafe fn hold_map(m: *const crate::map::LinMap, pending: &mut Vec<Held>) -> bool {
    if m.is_null() {
        return true;
    }
    match count(std::ptr::addr_of!((*m).refcount)) {
        Count::Frozen => return true,
        Count::Other => return false,
        Count::One => {}
    }
    if (*m).read_only != 0 {
        return false;
    }
    let string_keys = !crate::map::map_is_int_keyed(m);
    let mut ok = true;
    crate::map::map_for_each_slot(m, |key, v| {
        ok = ok && (!string_keys || hold_string(key as *const LinString)) && hold_value(&v, pending);
    });
    ok
}

/// Whether copying the env of `thunk` only reads what it captures and cannot fail, so that the copy
/// may be made by the thread that runs the thunk while the spawning thread waits: every capture is a
/// scalar, a string, or a list of numbers or of records without heap fields.
pub(crate) unsafe fn copy_only_reads(thunk: *const u8) -> bool {
    let env = *(thunk.add(16) as *const *const u8);
    let desc = *(thunk.add(40) as *const *const u8);
    if !env_is_transferable(env, desc) {
        return false;
    }
    if env.is_null() || desc.is_null() {
        return true;
    }
    let kinds = desc.add(std::mem::size_of::<u32>());
    (0..capture_count(desc)).all(|i| {
        let word = *(env.add(8 + i * 8) as *const *const u8);
        match *kinds.add(i) {
            CAP_NONE | CAP_STR => true,
            CAP_ARRAY => {
                let a = word as *const LinArray;
                a.is_null()
                    || crate::array::elements_are_flat_records(a)
                    || ((*a)._pad3[2] & crate::array::LIST_VIEW == 0
                        && !matches!((*a).elem_tag, 0xFF | crate::array::SEALED_ARRAY_TAG | crate::array::SEALED_PTR_ARRAY_TAG))
            }
            _ => false,
        }
    })
}

/// The env a thread gets to run the thunk whose env is `env_ptr`, or `None` when it cannot be
/// copied. With `dying`, the thunk closure is released by its caller as soon as this returns: if
/// that is its only reference, a capture that nothing else holds any part of is moved out of its
/// env rather than copied.
pub(crate) unsafe fn spawn_env(thunk: *const u8, env_ptr: *mut u8, desc: *const u8, dying: bool) -> Option<*mut u8> {
    if !env_is_transferable(env_ptr, desc) {
        return None;
    }
    let mut moved: Vec<(usize, u64)> = Vec::new();
    if dying && !env_ptr.is_null() && !desc.is_null() && matches!(count(thunk as *const u32), Count::One) {
        let kinds = desc.add(std::mem::size_of::<u32>());
        for i in 0..capture_count(desc) {
            let off = 8 + i * 8;
            let word = *(env_ptr.add(off) as *const u64);
            if word != 0 && solely_owned_capture(*kinds.add(i), word as *const u8) {
                moved.push((off, word));
            }
        }
    }
    // Out of the env while the rest is copied: a null word copies as null and is not released.
    for &(off, _) in &moved {
        *(env_ptr.add(off) as *mut u64) = 0;
    }
    let copy = transfer_clone_env_checked(env_ptr, desc).ok();
    for &(off, word) in &moved {
        match copy {
            Some(copy) => *(copy.add(off) as *mut u64) = word,
            None => *(env_ptr.add(off) as *mut u64) = word,
        }
    }
    copy
}

/// A new box holding what the list or map in the box `p` holds, leaving that one empty, or `None`
/// when something else holds any part of it. For a caller that releases its list or map straight
/// afterwards: it still has one to release, and nothing is copied.
pub(crate) unsafe fn take_contents(p: *const u8) -> Option<*mut u8> {
    use crate::tagged::TAG_MAP;
    if p.is_null() || crate::tagged::is_cached_box_pub(p) {
        return None;
    }
    let tv = &*(p as *const TaggedVal);
    let held_once = matches!(tv.tag, TAG_ARRAY | TAG_MAP) && matches!(count(tv.payload as *const u32), Count::One);
    if !held_once || !solely_owned(p) {
        return None;
    }
    let taken = match tv.tag {
        TAG_ARRAY => {
            let empty = lin_array_alloc(4);
            std::ptr::swap_nonoverlapping(empty, tv.payload as *mut LinArray, 1);
            empty as u64
        }
        _ => {
            let source = tv.payload as *mut crate::map::LinMap;
            let empty = crate::map::lin_map_alloc(4, crate::map::KEY_KIND_STRING);
            std::ptr::swap_nonoverlapping(empty, source, 1);
            empty as u64
        }
    };
    Some(crate::tagged::alloc_tagged(tv.tag, taken))
}

// -------------------------------------------------------------------------
// Closure environment transfer
// -------------------------------------------------------------------------

// Capture descriptor kind codes (one byte per captured env slot, env slot `i` at byte offset
// `8 + i*8`). These mirror `lin_ir::ir::CaptureRelease::code()` — the SAME descriptor drives
// both closure-release and this thread-transfer path. The descriptor pointer lives in the
// CLOSURE at offset 40 (PERFORMANCE.md § Closure captures); the async caller passes it in explicitly.
pub const CAP_NONE: u8 = 0; // scalar (copy verbatim) or a borrowed var-cell pointer
pub const CAP_STR: u8 = 1; // *mut LinString
pub const CAP_ARRAY: u8 = 2; // *mut LinArray
pub const CAP_OBJECT: u8 = 3; // *mut LinObject
pub const CAP_CLOSURE: u8 = 4; // *mut LinClosure — NOT deep-copyable across a thread boundary
pub const CAP_TAGGED: u8 = 5; // *mut TaggedVal (boxed AnyVal/union) — deep-copy via lin_transfer_clone
/// Captured STREAM (streams brief §9; the capture/IR name is "Move", from the affine source side).
/// The closure env owns one reference to the boxed stream. Copying the env for another thread
/// (a spawned thunk, a worker handler) SHARES it with an atomic retain — never steals it — so the
/// source closure keeps its own reference (released with that closure) and the thunk can be spawned
/// again; the copy's `release_env_copy` releases the copy's reference via `lin_tagged_release`
/// (TAG_STREAM finalizer, closes the fd when the last holder drops). Mirrors `ir::CaptureRelease::Move`.
pub const CAP_MOVE: u8 = 6;
/// SEALED scalar record (sealed-records Stage 1): a packed `[u32 rc | u32 size | scalars]` struct
/// (NOT a `LinObject`). Deep-copied across a thread boundary by a flat byte copy of `size` bytes
/// (all fields are scalars, no inner heap to clone) and released via `lin_sealed_release_self`
/// (reads the size from offset 4). Mirrors `ir::CaptureRelease::Sealed`.
pub const CAP_SEALED: u8 = 7;
/// PERFORMANCE.md § Nullable sums: a captured `S | Null` sum value (a raw nullable `*SumNode`). Deep-copied across a
/// thread boundary by `clone_sumnode` (null-safe) and released via `lin_sumnode_release_self`.
/// Mirrors `ir::CaptureRelease::SumNode`.
pub const CAP_SUMNODE: u8 = 8;
/// A shared captured-`var` cell (refcounted, `memory::lin_cell_alloc`). Descriptor byte =
/// `CAP_CELL_BASE + content kind` (the `CAP_*` code of the value the cell holds; mirrors
/// `ir::CaptureRelease::Cell`). An `async` thunk cannot transfer one (the spawn path runs it
/// inline); `worker(...)` deep-copies the cell into a private one owned by the worker (#403).
pub const CAP_CELL_BASE: u8 = 16;

pub use lin_common::tags::CAPDESC_THREAD_BOUND;

/// The number of captures a descriptor describes.
///
/// # Safety
/// `desc` must point at a capture descriptor.
pub unsafe fn capture_count(desc: *const u8) -> usize {
    (*(desc as *const u32) & !CAPDESC_THREAD_BOUND) as usize
}

/// # Safety
/// `desc` is null or points at a capture descriptor.
pub unsafe fn is_thread_bound(desc: *const u8) -> bool {
    !desc.is_null() && *(desc as *const u32) & CAPDESC_THREAD_BOUND != 0
}
#[inline]
fn is_cell_kind(k: u8) -> bool {
    k >= CAP_CELL_BASE
}

/// Deep-copy a captured closure value (`CAP_CLOSURE`) for cross-thread transfer. A closure is a
/// 56-byte struct (`lin_closure_release` documents the layout): rc @0, signature id @4, fn_ptr @8, env_ptr @16,
/// env_size @24, default_descriptor @32, capture_descriptor @40, typed_fn @48 (the signature id and
/// typed entry are copied verbatim with the rest). We allocate a fresh struct with
/// refcount 1 (owned solely by the worker's env copy), copy the two code/descriptor pointers
/// verbatim (they are static read-only globals / LLVM function pointers), and RECURSIVELY deep-copy
/// the captured closure's own env via `transfer_clone_env` using ITS capture descriptor (offset 40)
/// — so a function value that itself captures heap data still produces a fully private graph on the
/// worker. A null source yields a null copy.
///
/// SAFETY: the caller must have established (via `closure_is_transferable`) that this closure's env
/// contains no non-transferable capture; otherwise the recursive clone would alias an
/// un-copyable resource.
unsafe fn clone_closure(src: *const u8) -> *mut u8 {
    if src.is_null() {
        return std::ptr::null_mut();
    }
    // A static closure (immortal, no env) is shared as is; a closure `frozen()` made immortal still
    // owns an env that must be deep-copied.
    if *(src as *const u32) >= IMMORTAL_RC && (*(src.add(16) as *const *const u8)).is_null() {
        return src as *mut u8;
    }
    const CLOSURE_SIZE: usize = 56;
    let fresh = crate::memory::lin_alloc(CLOSURE_SIZE);
    // Copy the whole struct verbatim first (gets fn_ptr, env_size, both descriptors right), then
    // fix up the refcount and env pointer.
    std::ptr::copy_nonoverlapping(src, fresh, CLOSURE_SIZE);
    *(fresh as *mut u32) = 1; // sole owner = the worker's env copy
    let src_env = *(src.add(16) as *const *const u8);
    let inner_desc = *(src.add(40) as *const *const u8);
    let env_copy = clone_env_with(src_env, inner_desc, EnvMode::Nested);
    *(fresh.add(16) as *mut *mut u8) = env_copy;
    // The copy's env is always its own allocation, whatever shape the source used.
    let env_bytes = if env_copy.is_null() { 0 } else { *(env_copy as *const u64) };
    *(fresh.add(24) as *mut u64) = env_bytes;
    fresh
}

/// Give `closure` a private deep copy of its captured env and release the old one, so sealing the
/// env immortal afterwards cannot freeze data other owners still mutate. `false` (nothing changed)
/// when the closure captures a `var` or another value that cannot be copied.
pub(crate) unsafe fn privatize_closure_env(closure: *mut u8) -> bool {
    if !closure_is_transferable(closure) {
        return false;
    }
    let env = *(closure.add(16) as *const *mut u8);
    let env_size = *(closure.add(24) as *const u64);
    let desc = *(closure.add(40) as *const *const u8);
    if env.is_null() || desc.is_null() {
        return true;
    }
    let fresh = clone_env_with(env, desc, EnvMode::Nested);
    *(closure.add(16) as *mut *mut u8) = fresh;
    // The copy is always its own allocation; an inline env (`env_size == 0`) stays in the closure's block.
    *(closure.add(24) as *mut u64) = if fresh.is_null() { 0 } else { *(fresh as *const u64) };
    crate::memory::release_captures(env, desc);
    if env_size > 0 {
        std::alloc::dealloc(env, std::alloc::Layout::from_size_align_unchecked(env_size as usize, 8));
    }
    true
}

/// True if `closure`, or a closure it captured, reaches a module-level `var`.
///
/// # Safety
/// `closure` is null or a closure.
pub(crate) unsafe fn closure_reaches_thread_bound(closure: *const u8) -> bool {
    if closure.is_null() {
        return false;
    }
    let env = *(closure.add(16) as *const *const u8);
    let desc = *(closure.add(40) as *const *const u8);
    if desc.is_null() {
        return false;
    }
    is_thread_bound(desc)
        || (!env.is_null()
            && (0..capture_count(desc)).any(|i| {
                *desc.add(std::mem::size_of::<u32>() + i) == CAP_CLOSURE
                    && closure_reaches_thread_bound(*(env.add(8 + i * 8) as *const *const u8))
            }))
}

/// True if a captured closure value can be safely deep-copied for cross-thread transfer: its env
/// (offset 16) is either null, or every capture in it is itself transferable (recursing into nested
/// `CAP_CLOSURE` captures). A captured `var`-cell (lowered as `CAP_NONE`, a borrowed pointer) is
/// already banned from async thunks by the checker (ADR-042), so the recursion only ever sees
/// owning, deep-copyable captures.
unsafe fn closure_is_transferable(closure: *const u8) -> bool {
    if closure.is_null() {
        return true;
    }
    let env_ptr = *(closure.add(16) as *const *const u8);
    let desc = *(closure.add(40) as *const *const u8);
    // A NESTED closure (a function value inside a transferred value, or captured by the thunk) is
    // deep-copied and stays alive next to its original, so every capture must be a plain deep copy:
    // a captured stream (`CAP_MOVE`) is not representable there (only a spawned thunk's own env and a
    // worker's env share one). Such a closure faults instead of being aliased.
    env_is_transferable_with(env_ptr, desc, false)
}

/// Deep-copy a closure env allocation given its capture descriptor `desc` (a static read-only
/// `{u32 count, u8 kinds[]}` global from the closure's offset-40 slot). `env_ptr` layout:
/// `{ u64 size @0, cap0 @8, cap1 @16, ... }`. Returns a fresh env whose heap captures are
/// private copies, or null if `env_ptr`/`desc` is null. The new env's offset-0 word is its
/// size (the descriptor is NOT stored in the env — it stays on the closure).
pub unsafe fn transfer_clone_env_checked(env_ptr: *const u8, desc: *const u8) -> Result<*mut u8, String> {
    if is_thread_bound(desc) {
        return Err(FUNCTION_FAIL_MSG.to_string());
    }
    xfer_reset();
    let copy = transfer_clone_env(env_ptr, desc);
    match xfer_take() {
        None => Ok(copy),
        Some(msg) => {
            // Every slot of the partial copy holds a reference the copy itself took (a stream was
            // retained, not stolen), so releasing it never touches what the source still owns.
            if !copy.is_null() && !desc.is_null() {
                let count = capture_count(desc) as u64;
                release_env_copy(copy, desc, 8 + count * 8);
            }
            Err(msg.to_string())
        }
    }
}

/// The raw env copy: a non-transferable member is recorded (see `XFER_FAILURE`), not raised. Use
/// `transfer_clone_env_checked` from outside this module.
pub unsafe fn transfer_clone_env(env_ptr: *const u8, desc: *const u8) -> *mut u8 {
    clone_env_with(env_ptr, desc, EnvMode::Spawn)
}

/// How an env is being copied.
enum EnvMode<'a> {
    /// A spawned thunk's own env (`async`, pool tasks): a plain stream is shared with a retain, a
    /// `var` cell is rejected (the spawn path runs such a thunk inline).
    Spawn,
    /// A worker handler's env (#403): everything is COPIED or SHARED, nothing is moved out of the
    /// parent. A `var` cell becomes a private cell; a plain stream is shared with a retain (as a
    /// message is); a stream that cannot cross fails the copy.
    Worker(&'a mut CellMap),
    /// The env of a closure nested inside a transferred value: a move or a cell cannot be
    /// represented, so it fails the copy.
    Nested,
}

/// Deep-copy one captured word of (non-cell, non-move) kind `kind`.
unsafe fn clone_capture_word(kind: u8, src_word: u64) -> u64 {
    match kind {
        CAP_NONE => src_word,
        // A captured FUNCTION value: recursively deep-copy the whole closure (its own env
        // included) so the worker owns a private graph. (Previously copied verbatim, which
        // would have shared the parent's closure across threads — instead the spawn path ran
        // such thunks inline, defeating `timeout`.)
        CAP_CLOSURE => {
            // A closure over a `var`/moved resource, or one with no capture descriptor, cannot be
            // copied: fail the transfer instead of aliasing it.
            if !closure_is_transferable(src_word as *const u8) {
                xfer_fail(FUNCTION_FAIL_MSG);
                return 0;
            }
            clone_closure(src_word as *const u8) as u64
        }
        CAP_STR => clone_string::<false>(src_word as *const LinString) as u64,
        CAP_ARRAY => clone_array::<false>(src_word as *const LinArray) as u64,
        // CAP_OBJECT: env slot holds a raw *mut LinMap (Phase 3: open objects are LinMap-backed).
        // Deep-clone the map so the worker owns a private copy.
        CAP_OBJECT => {
            let src_map = src_word as *const crate::map::LinMap;
            if src_map.is_null() {
                0u64
            } else {
                clone_map::<false>(src_map) as u64
            }
        }
        CAP_TAGGED => clone_boxed_raw::<false>(src_word as *const u8) as u64,
        CAP_SEALED => clone_sealed::<false>(src_word as *const u8) as u64,
        CAP_SUMNODE => clone_sumnode::<false>(src_word as *mut u8) as u64,
        _ => src_word,
    }
}

/// Deep-copy a captured `var` cell (#403): a NEW refcounted cell (rc 1) of the same content kind
/// holding a deep copy of the current value. The content kind is read from the cell's own header
/// (the same byte its drop glue dispatches on). A moved stream is shared with a retain, like a
/// message; content that cannot be copied is recorded as a transfer failure.
unsafe fn clone_cell(src: *const u8) -> *mut u8 {
    if src.is_null() {
        return std::ptr::null_mut();
    }
    let base = src.sub(16);
    let total = *(base.add(4) as *const u32) as usize;
    let kind = crate::memory::lin_cell_kind(src as *mut u8);
    let value_size = total - 16;
    let fresh = crate::memory::lin_cell_alloc(value_size, kind as usize);
    // Copy the whole value area first (covers scalar cells and any width beyond the first word),
    // then replace the first word with a deep copy for heap-owning contents.
    std::ptr::copy_nonoverlapping(src, fresh, value_size);
    if kind != CAP_NONE && value_size >= 8 {
        let w = *(src as *const u64);
        let c = if kind == CAP_MOVE { clone_boxed_raw::<false>(w as *const u8) as u64 } else { clone_capture_word(kind, w) };
        *(fresh as *mut u64) = c;
    }
    fresh
}

/// Cells already copied while cloning the env(s) of ONE worker: `(source cell, private copy)`. The
/// handler and `onClose` closures may capture the same `var`; both must see the SAME private cell.
pub type CellMap = Vec<(usize, usize)>;

unsafe fn clone_env_with(env_ptr: *const u8, desc: *const u8, mut mode: EnvMode) -> *mut u8 {
    if env_ptr.is_null() || desc.is_null() {
        return std::ptr::null_mut();
    }
    let count = capture_count(desc);
    let kinds = desc.add(std::mem::size_of::<u32>());
    let env_size = 8 + count * 8;
    let new_env = crate::memory::lin_alloc(env_size);
    *(new_env as *mut u64) = env_size as u64; // size header at offset 0
    for i in 0..count {
        let off = 8 + i * 8;
        let src_word = *(env_ptr.add(off) as *const u64);
        let kind = *kinds.add(i);
        let new_word = if is_cell_kind(kind) {
            match &mut mode {
                EnvMode::Worker(map) => match map.iter().find(|(old, _)| *old == src_word as usize) {
                    Some(&(_, new)) => {
                        crate::memory::lin_cell_retain(new as *mut u8);
                        new as u64
                    }
                    None => {
                        let c = clone_cell(src_word as *const u8);
                        map.push((src_word as usize, c as usize));
                        c as u64
                    }
                },
                _ => {
                    xfer_fail(FUNCTION_FAIL_MSG);
                    0
                }
            }
        } else if kind == CAP_MOVE {
            match &mode {
                // SHARE the resource (retain), never move it out of the source: the source closure
                // keeps its own reference (released when that closure is freed) and every copy holds
                // its own, so a thunk can be spawned again (`retry`, `parallel([t, t])`) and a copy
                // that fails partway releases only references it took. A stream that cannot be
                // shared (composed with a closure) fails the copy.
                EnvMode::Spawn | EnvMode::Worker(_) => clone_boxed_raw::<false>(src_word as *const u8) as u64,
                EnvMode::Nested => {
                    xfer_fail(FUNCTION_FAIL_MSG);
                    0
                }
            }
        } else {
            clone_capture_word(kind, src_word)
        };
        *(new_env.add(off) as *mut u64) = new_word;
    }
    new_env
}

/// Deep-copy a WORKER handler's closure env (#403): like `transfer_clone_env_checked`, but a
/// captured `var` cell is copied into a new private cell (a cell captured by several of the
/// worker's closures maps to the same copy via `cells`) instead of being rejected. On `Err`
/// nothing is left allocated.
pub unsafe fn transfer_clone_worker_env(env_ptr: *const u8, desc: *const u8, cells: &mut CellMap) -> Result<*mut u8, String> {
    xfer_reset();
    let copy = clone_env_with(env_ptr, desc, EnvMode::Worker(cells));
    match xfer_take() {
        None => Ok(copy),
        Some(msg) => {
            if !copy.is_null() && !desc.is_null() {
                let count = capture_count(desc) as u64;
                release_env_copy(copy, desc, 8 + count * 8);
            }
            Err(msg.to_string())
        }
    }
}

/// Release the owned reference a captured word of kind `kind` holds (a `CaptureRelease` code). The
/// ONE mapping from kind to release, shared by closure/env teardown and the drop of a `var` cell.
pub unsafe fn release_word(kind: u8, word: u64) {
    match kind {
        CAP_STR => crate::string::lin_string_release(word as *mut LinString),
        CAP_ARRAY => crate::array::lin_array_release(word as *mut LinArray),
        // CAP_OBJECT: after Phase 3, open objects are LinMap-backed.
        CAP_OBJECT => crate::map::lin_map_release(word as *mut crate::map::LinMap),
        CAP_CLOSURE => crate::memory::lin_closure_release(word as *mut u8),
        CAP_TAGGED | CAP_MOVE => crate::tagged::lin_tagged_release(word as *mut u8),
        CAP_SEALED => crate::sealed::lin_sealed_release_self(word as *mut u8),
        CAP_SUMNODE => crate::sumnode::lin_sumnode_release_self(word as *mut u8),
        _ => {} // CAP_NONE: no owned heap payload to release
    }
}

/// Release a deep-copied env produced by `transfer_clone_env`: drop the owned reference to each
/// heap capture (the copies were created with refcount 1, owned by no Lin binding — the worker
/// holds the sole reference), then free the env allocation. `desc` is the capture descriptor;
/// `env_size` is `8 + count*8`.
pub unsafe fn release_env_copy(env_ptr: *mut u8, desc: *const u8, env_size: u64) {
    if env_ptr.is_null() {
        return;
    }
    if !desc.is_null() {
        let count = capture_count(desc);
        let kinds = desc.add(std::mem::size_of::<u32>());
        for i in 0..count {
            let off = 8 + i * 8;
            let word = *(env_ptr.add(off) as *const u64);
            let kind = *kinds.add(i);
            if is_cell_kind(kind) {
                // A private (worker-owned) cell copy: drop the env's reference (null-safe); the last
                // one releases the content by the kind stored in the cell.
                crate::memory::lin_cell_release(word as *mut u8);
            } else {
                // CAP_MOVE: the copy owns the stream reference it retained.
                release_word(kind, word);
            }
        }
    }
    let layout = std::alloc::Layout::from_size_align_unchecked(env_size as usize, 8);
    std::alloc::dealloc(env_ptr, layout);
}

/// True if a closure with env `env_ptr` and capture descriptor `desc` can be safely deep-copied
/// for transfer: a null env (no captures) is trivially transferable; otherwise `desc` must be
/// present and every capture must be deep-copyable. A captured FUNCTION value (`CAP_CLOSURE`) is
/// transferable as long as it is itself recursively transferable (its own env is deep-copyable) —
/// `clone_closure` handles the deep copy. When false, the spawn path must run the thunk inline.
pub unsafe fn env_is_transferable(env_ptr: *const u8, desc: *const u8) -> bool {
    env_is_transferable_with(env_ptr, desc, true)
}

/// `env_is_transferable`, with `allow_move` saying whether a `CAP_MOVE` capture is acceptable (true
/// only for the spawned thunk's own env).
unsafe fn env_is_transferable_with(env_ptr: *const u8, desc: *const u8, allow_move: bool) -> bool {
    if is_thread_bound(desc) {
        return false;
    }
    if env_ptr.is_null() {
        return true;
    }
    if desc.is_null() {
        return false;
    }
    let count = capture_count(desc);
    let kinds = desc.add(std::mem::size_of::<u32>());
    for i in 0..count {
        if is_cell_kind(*kinds.add(i)) || (!allow_move && *kinds.add(i) == CAP_MOVE) {
            return false;
        }
        if *kinds.add(i) == CAP_CLOSURE {
            // Recurse into the captured closure: transferable iff its own env is.
            let inner = *(env_ptr.add(8 + i * 8) as *const *const u8);
            if !closure_is_transferable(inner) {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tagged::{alloc_tagged, TAG_INT32};

    // PERFORMANCE.md § Representation is determined by the type: `clone_map` deep-copies a `LinMap` share-nothing for cross-thread transfer.
    // Asserts: (1) the clone is a DISTINCT map with the same key/value content, (2) a STRING value is
    // a PRIVATE copy (distinct pointer, share-nothing), (3) RC is balanced — dropping the source does
    // NOT free the clone's string, and dropping the clone frees only its own. A by-pointer share
    // would be a cross-thread UAF (caught under ASan). Also exercises a SCALAR value (verbatim copy).
    #[test]
    fn clone_map_is_private_and_rc_balanced() {
        use crate::map::{lin_map_alloc, lin_map_set, map_value, lin_map_length, lin_map_release};
        use crate::string::{lin_string_from_bytes, lin_string_release, lin_string_eq, LinString};
        use crate::tagged::{TaggedVal, TAG_STR, TAG_INT64};
        unsafe {
            let src = lin_map_alloc(4, 0);
            // key "name" -> string "hello" (a fresh, non-interned +1)
            let kname = lin_string_from_bytes(b"name".as_ptr(), 4);
            let sval = lin_string_from_bytes(b"hello".as_ptr(), 5);
            assert_eq!((*sval).refcount, 1);
            let tv_s = TaggedVal { tag: TAG_STR, _pad: [0; 7], payload: sval as u64 };
            lin_map_set(src, kname, &tv_s); // map retains the string -> rc 2
            assert_eq!((*sval).refcount, 2);
            // key "n" -> Int64 42 (scalar, no inner heap)
            let kn = lin_string_from_bytes(b"n".as_ptr(), 1);
            let tv_n = TaggedVal { tag: TAG_INT64, _pad: [0; 7], payload: 42 };
            lin_map_set(src, kn, &tv_n);
            // Drop our local +1 on the string and keys (map keeps its own refs).
            lin_string_release(sval); // rc -> 1, owned only by the source map
            assert_eq!((*sval).refcount, 1);

            // Deep-copy for transfer.
            let dst = clone_map::<false>(src);
            assert!(!dst.is_null() && dst != src);
            assert_eq!(lin_map_length(dst), 2);
            // The cloned string must be a PRIVATE copy: distinct pointer, same bytes, its own rc 1.
            let got = map_value(dst, kname).unwrap();
            assert_eq!(got.tag, TAG_STR);
            let ds = got.payload as *const LinString;
            assert_ne!(ds, sval as *const LinString, "value string must be a private copy");
            assert!(lin_string_eq(ds, sval));
            assert_eq!((*ds).refcount, 1, "clone owns the sole +1 of its string");
            // The scalar value copies verbatim.
            let gotn = map_value(dst, kn).unwrap();
            assert_eq!(gotn.tag, TAG_INT64);
            assert_eq!(gotn.payload, 42);

            // Drop the SOURCE: frees src's string. The clone's string is independent.
            lin_map_release(src);
            assert_eq!((*ds).refcount, 1, "source drop must not touch the clone's string");
            // Drop the clone: frees its private string exactly once (ASan verifies no leak/UAF).
            lin_map_release(dst);
            lin_string_release(kname);
            lin_string_release(kn);
        }
    }

    #[test]
    fn transfer_scalar_box_is_independent() {
        unsafe {
            let a = alloc_tagged(TAG_INT32, 5);
            let b = lin_transfer_clone(a);
            assert!(!b.is_null());
            assert_ne!(a, b);
            assert_eq!((*(b as *const TaggedVal)).payload, 5);
        }
    }

    #[test]
    fn transfer_shares_a_frozen_record_and_copies_a_mortal_one() {
        use crate::sealed::{lin_sealed_alloc, lin_sealed_release_self, SEALED_HEADER};
        unsafe {
            let size = SEALED_HEADER + 8;
            let rec = lin_sealed_alloc(size, std::ptr::null(), std::ptr::null());
            let copy = clone_capture_word(CAP_SEALED, rec as u64) as *mut u8;
            assert_ne!(copy, rec);
            lin_sealed_release_self(copy);
            crate::frozen::freeze_root(crate::tagged::TAG_RECORD, rec as u64);
            assert_eq!(clone_capture_word(CAP_SEALED, rec as u64) as *mut u8, rec);
        }
    }

    #[test]
    fn transfer_null_is_null() {
        unsafe {
            assert!(lin_transfer_clone(std::ptr::null()).is_null());
        }
    }

    // PERFORMANCE.md § Representation is determined by the type: a SEALED-RECORD packed array (elem_tag 0xFE) with a STRING heap field, deep-copied
    // for cross-thread transfer via `clone_array` -> `clone_sealed_array`. Asserts: (1) the clone is a
    // distinct 0xFE array preserving stride/desc/named_desc, (2) its String field is a PRIVATE copy
    // (a distinct pointer, share-nothing), (3) RC is balanced — dropping the source array does NOT
    // free the clone's string, and dropping the clone frees only its own. The PRE-FIX path
    // (`lin_array_clone_flat`) mis-sized the buffer (16 B/elem, not the real stride) and dropped the
    // descriptors, so the clone aliased the source's String (a cross-thread share -> UAF) — this test
    // would corrupt/UAF under ASan on the old path. Run under `cargo test`'s asan CI leg.
    #[test]
    fn clone_sealed_array_string_field_is_private_and_rc_balanced() {
        use crate::sealed::{lin_sealed_alloc, lin_sealed_release_self, SEALED_HEADER, KIND_STRING};
        unsafe {
            // Record R { name: String @24, n: Int32 @32 }, stride 16. (SEALED_HEADER = 24)
            let mut heap_desc = Vec::new();
            heap_desc.extend_from_slice(&1u32.to_le_bytes()); // 1 heap field
            heap_desc.extend_from_slice(&24u32.to_le_bytes()); // offset
            heap_desc.extend_from_slice(&KIND_STRING.to_le_bytes());
            let stride = 16u64;
            let src = crate::array::lin_sealed_array_alloc(4, stride, heap_desc.as_ptr(), std::ptr::null());
            // Push two elements, each owning a +1 (non-interned) String.
            for txt in ["alpha", "beta"] {
                let st = lin_sealed_alloc(SEALED_HEADER + stride as usize, heap_desc.as_ptr(), std::ptr::null());
                let s = crate::string::lin_string_from_bytes(txt.as_ptr(), txt.len());
                *((st.add(24)) as *mut *mut u8) = s as *mut u8; // struct owns the +1
                *((st.add(32)) as *mut i32) = txt.len() as i32;
                // Borrowed-source push: array retains each heap field (string rc -> 2).
                crate::array::lin_sealed_array_push_struct_retaining(src, st);
                lin_sealed_release_self(st); // string rc -> 1, owned only by the array
            }
            assert_eq!((*src).len, 2);
            // Deep-copy for transfer.
            let dst = clone_array::<false>(src);
            assert!(!dst.is_null() && dst != src);
            assert_eq!((*dst).elem_tag, crate::array::SEALED_ARRAY_TAG);
            assert_eq!((*dst).elem_stride as u64, stride);
            assert_eq!((*dst).len, 2);
            assert_eq!((*dst).elem_desc, heap_desc.as_ptr()); // descriptor preserved
            // Each element's String must be a PRIVATE copy (distinct pointer, same bytes, rc 1).
            for i in 0..2u64 {
                let sp = ((*src).data as *const u8).add((i * stride) as usize);
                let dp = ((*dst).data as *const u8).add((i * stride) as usize);
                let ss = *(sp as *const *const crate::string::LinString);
                let ds = *(dp as *const *const crate::string::LinString);
                assert_ne!(ss, ds, "elem {i} string must be a private copy, not aliased");
                assert!(crate::string::lin_string_eq(ss, ds), "elem {i} bytes must match");
                assert_eq!((*ds).refcount, 1, "clone owns the sole +1 of its string");
            }
            // Drop the SOURCE first: frees src's strings. The clone's strings are independent.
            crate::array::lin_array_release(src);
            // The clone's strings must still be readable (no UAF) and still rc 1.
            for i in 0..2u64 {
                let dp = ((*dst).data as *const u8).add((i * stride) as usize);
                let ds = *(dp as *const *const crate::string::LinString);
                assert_eq!((*ds).refcount, 1);
                let want = if i == 0 { "alpha" } else { "beta" };
                let wp = crate::string::lin_string_from_bytes(want.as_ptr(), want.len());
                assert!(crate::string::lin_string_eq(ds, wp));
                crate::string::lin_string_release(wp);
            }
            // Drop the clone: frees its private strings exactly once (ASan verifies no leak/double-free).
            crate::array::lin_array_release(dst);
        }
    }

    // #403: a worker's env copy turns a shared `var` cell into a PRIVATE cell holding a deep copy of
    // the value; a cell captured twice (handler + onClose) maps to the SAME copy; releasing the env
    // copies frees everything exactly once (ASan/leak-sensitive).
    #[test]
    fn worker_env_copy_gives_private_cells() {
        use crate::memory::{lin_cell_alloc, lin_cell_release};
        use crate::string::{lin_string_from_bytes, lin_string_release, LinString};
        unsafe {
            let s = lin_string_from_bytes(b"hello".as_ptr(), 5);
            let cell = lin_cell_alloc(8, CAP_STR as usize);
            *(cell as *mut *mut LinString) = s;
            // env { size, cell, cell } with descriptor { 2, [CELL(STR), CELL(STR)] }.
            let desc: [u8; 8] = [2, 0, 0, 0, CAP_CELL_BASE + CAP_STR, CAP_CELL_BASE + CAP_STR, 0, 0];
            let env = crate::memory::lin_alloc(24);
            *(env as *mut u64) = 24;
            *(env.add(8) as *mut *mut u8) = cell;
            *(env.add(16) as *mut *mut u8) = cell;

            let mut cells = CellMap::new();
            let copy = transfer_clone_worker_env(env, desc.as_ptr(), &mut cells).unwrap();
            let c0 = *(copy.add(8) as *const *mut u8);
            let c1 = *(copy.add(16) as *const *mut u8);
            assert_ne!(c0, cell, "the worker's cell must not alias the parent's");
            assert_eq!(c0, c1, "one source cell -> one private cell");
            let s2 = *(c0 as *const *mut LinString);
            assert_ne!(s2, s, "the cell content is a deep copy");
            assert_eq!(cells.len(), 1);

            // Mutating the private cell is invisible to the original.
            *(c0 as *mut *mut LinString) = std::ptr::null_mut();
            lin_string_release(s2);
            assert_eq!(*(cell as *const *mut LinString), s);

            release_env_copy(copy, desc.as_ptr(), 24);
            // The original env's two slots held one cell reference each in a real closure; here the
            // cell has its single creator reference, released once.
            lin_cell_release(cell);
            std::alloc::dealloc(env, std::alloc::Layout::from_size_align_unchecked(24, 8));
        }
    }

    #[test]
    fn clone_closure_shares_static_closures_but_copies_immortal_closures_with_an_env() {
        use crate::string::{lin_string_from_bytes, lin_string_release, LinString};
        unsafe {
            let mut statik = [0u64; 7];
            *(statik.as_mut_ptr() as *mut u32) = IMMORTAL_RC;
            assert_eq!(clone_closure(statik.as_ptr() as *const u8), statik.as_mut_ptr() as *mut u8);

            let s = lin_string_from_bytes(b"hello".as_ptr(), 5);
            let desc: [u8; 8] = [1, 0, 0, 0, CAP_STR, 0, 0, 0];
            let env = crate::memory::lin_alloc(16);
            *(env as *mut u64) = 16;
            *(env.add(8) as *mut *mut LinString) = s;
            let mut frozen = [0u64; 7];
            *(frozen.as_mut_ptr() as *mut u32) = IMMORTAL_RC;
            *((frozen.as_mut_ptr() as *mut u8).add(16) as *mut *mut u8) = env;
            *((frozen.as_mut_ptr() as *mut u8).add(40) as *mut *const u8) = desc.as_ptr();

            let copy = clone_closure(frozen.as_ptr() as *const u8);
            assert_ne!(copy, frozen.as_mut_ptr() as *mut u8);
            assert_eq!(*(copy as *const u32), 1);
            let copy_env = *(copy.add(16) as *const *mut u8);
            assert_ne!(copy_env, env, "the copy must own a private env");
            assert_ne!(*(copy_env.add(8) as *const *mut LinString), s);
            release_env_copy(copy_env, desc.as_ptr(), 16);
            std::alloc::dealloc(copy, std::alloc::Layout::from_size_align_unchecked(56, 8));
            lin_string_release(s);
            std::alloc::dealloc(env, std::alloc::Layout::from_size_align_unchecked(16, 8));
        }
    }
}
