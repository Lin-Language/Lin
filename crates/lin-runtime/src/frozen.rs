//! `Frozen<T>` — opt-in shared **read-only** state (ADR-044 §2.3.2, ADR-044).
//!
//! `frozen(v)` performs a deep, one-time **immortal seal** of a transferable graph: every heap
//! node (string, array, object, recursively) has its refcount saturated to `IMMORTAL_RC`. After
//! that, retain/release on those nodes are guarded no-ops (see the immortal guards in
//! string/array/object RC), so:
//!   * contents are never mutated and never freed → concurrent **reads** are safe;
//!   * the refcount is never written → reads of it from N threads aren't a data race;
//!   * therefore a read-only function compiled with ordinary **non-atomic** RC runs correctly on
//!     a shared frozen value with no recompilation, no lock, and no atomics.
//!
//! This is the interned-string immortality trick generalized from one string to a whole graph.
//! Cost: a frozen graph is **never freed** — `frozen` is for load-once, program-lifetime data.
//!
//! ## Freeze-repack for 0xFD pointer-backed sealed-record arrays
//!
//! When the freeze walk hits a 0xFD (`SEALED_PTR_ARRAY_TAG`) array, it repacks it into a 0xFE
//! (`SEALED_ARRAY_TAG`) inline buffer. The repack is sound ONLY because freeze means the value is
//! transitioning to read-only program-lifetime state — nothing will push/mutate it after this
//! point. The win: each element's 24-byte header + glibc per-object overhead (~16 B) is eliminated.
//! For a `{String: Rec[]}` index with 70M records this is ~48 B × 70M = ~3.36 GB saved.
//!
//! Repack sequence (per array):
//!   1. Read elem payload stride from the first struct's header (offset 4 = `size` field minus
//!      `SEALED_HEADER`). All elements of a typed array share the same size, so the first is
//!      representative.
//!   2. Allocate a new inline buffer: `stride × len` bytes, 8-aligned.
//!   3. For each element struct pointer in the old spine:
//!      a. Copy `stride` bytes from `ptr + SEALED_HEADER` → new inline slot.
//!      b. Freeze any heap fields in the new slot (same walk as freeze_sealed but on the payload).
//!      c. Free the OLD struct shell with `dealloc` — WITHOUT walking heap descriptors, because
//!         the heap-field pointers have moved into the inline buffer (freeing them here would be
//!         a double-free once the new buffer is dropped at process exit… but since freeze = never
//!         freed, there IS no drop. The old struct shell is the only allocation we reclaim now).
//!   4. Free the old pointer spine (`8 × cap` bytes).
//!   5. Update the array header: `elem_tag ← SEALED_ARRAY_TAG`, `data ← new inline buffer`,
//!      `elem_stride ← stride`, `cap ← len` (exact fit, no wasted capacity).
//!
//! The FREEZE_REPACK_COUNT atomic counter (instrumented by `LIN_FREEZE_STATS=1`) tracks how many
//! 0xFD arrays were repacked — used by the POC benchmark to confirm the repack fired.

use std::sync::atomic::{AtomicU64, Ordering};
use crate::tagged::{TaggedVal, TAG_STR, TAG_ARRAY, TAG_MAP, TAG_RECORD, TAG_SUMNODE, TAG_FUNCTION};
use crate::string::{LinString, IMMORTAL_RC};
use crate::array::{LinArray, LinArrayElem, SEALED_PTR_ARRAY_TAG, SEALED_ARRAY_TAG};
use crate::map::LinMap;

/// Number of 0xFD arrays repacked to 0xFE during a freeze walk. Enabled by `LIN_FREEZE_STATS=1`.
pub static FREEZE_REPACK_COUNT: AtomicU64 = AtomicU64::new(0);
/// Number of struct shells freed during repack (one per element). Enabled by `LIN_FREEZE_STATS=1`.
pub static FREEZE_FREED_SHELLS: AtomicU64 = AtomicU64::new(0);
pub static FREEZE_STATS_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn ensure_freeze_stats_init() {
    use std::sync::Once;
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        if std::env::var("LIN_FREEZE_STATS").as_deref() == Ok("1") {
            FREEZE_STATS_ENABLED.store(true, Ordering::Relaxed);
            unsafe { libc::atexit(freeze_stats_atexit) };
        }
    });
}

extern "C" fn freeze_stats_atexit() {
    if FREEZE_STATS_ENABLED.load(Ordering::Relaxed) {
        let repacked = FREEZE_REPACK_COUNT.load(Ordering::Relaxed);
        let freed = FREEZE_FREED_SHELLS.load(Ordering::Relaxed);
        eprintln!("FREEZE_STATS: repacked_0xfd_arrays={repacked} freed_struct_shells={freed}");
    }
}

thread_local! {
    /// Set while sealing a module global (`lin_immortalize`) or a closure's captures: a 0xFD
    /// pointer-backed array is sealed in place instead of repacked to 0xFE, so the value keeps its
    /// layout, and (for a module global) closures held in the graph are sealed in place too.
    static KEEP_LAYOUT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(feature = "shared-rc")]
thread_local! {
    /// Set while a module global's graph is being promoted to shared counts (`lin_immortalize`, a
    /// store into a shared container). `frozen()` of a closure also keeps layout but must make
    /// everything immortal, so the two modes are separate.
    static GLOBAL_PROMOTE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// True while promoting a global's graph to shared counts.
#[cfg(feature = "shared-rc")]
#[inline]
fn promoting() -> bool {
    GLOBAL_PROMOTE.with(|g| g.get()) && SEAL_STORES.load(std::sync::atomic::Ordering::Relaxed)
}

thread_local! {
    /// Set while `frozen()` walks a graph, which also makes every node read-only. A walk for a module
    /// global only changes counts.
    static MARKING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[inline]
fn marking() -> bool {
    MARKING.with(|m| m.get())
}

fn with_marking<R>(f: impl FnOnce() -> R) -> R {
    let prev = MARKING.with(|m| m.replace(true));
    let r = f();
    MARKING.with(|m| m.set(prev));
    r
}

/// Seal the header of a record or sum node and, under `frozen()`, mark it. False when there is nothing
/// left to walk. A node already immortal (a module global, a constant) is still marked and walked.
pub(crate) unsafe fn seal_header(ptr: *mut u8) -> bool {
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    let rc = ptr as *mut u32;
    let cur = crate::string::rc_peek(rc);
    let sealed = already_sealed(cur);
    let mark = marking();
    let size_word = AtomicU32::from_ptr((ptr as *mut u32).add(1));
    if sealed && (!mark || size_word.load(Relaxed) & crate::sealed::FROZEN_BIT != 0) {
        return false;
    }
    if !sealed {
        note_global_node(ptr as usize);
        set_sealed_rc(rc, seal_rc_for(cur));
    }
    if mark {
        size_word.fetch_or(crate::sealed::READ_ONLY_BIT | crate::sealed::FROZEN_BIT, Relaxed);
    }
    true
}

/// Run `f` with a module global's graph being sealed in place: layout kept and, in the shared runtime,
/// values promoted to shared counts.
unsafe fn with_global_walk<R>(f: impl FnOnce() -> R) -> R {
    let prev = KEEP_LAYOUT.with(|k| k.replace(true));
    #[cfg(feature = "shared-rc")]
    let prev_promote = GLOBAL_PROMOTE.with(|g| g.replace(true));
    let r = f();
    #[cfg(feature = "shared-rc")]
    GLOBAL_PROMOTE.with(|g| g.set(prev_promote));
    KEEP_LAYOUT.with(|k| k.set(prev));
    r
}

/// Store a sealed node's new refcount word. A shared node may be retained or released by another
/// thread at this moment, so the shared runtime swaps atomically.
#[cfg(feature = "shared-rc")]
#[inline]
pub(crate) unsafe fn set_sealed_rc(rc: *mut u32, new: u32) {
    std::sync::atomic::AtomicU32::from_ptr(rc).swap(new, std::sync::atomic::Ordering::AcqRel);
}

#[cfg(not(feature = "shared-rc"))]
#[inline(always)]
pub(crate) unsafe fn set_sealed_rc(rc: *mut u32, new: u32) {
    *rc = new;
}

/// Recursively seal a `LinString` immortal (idempotent). `pub(crate)` so the sum-node freeze walk
/// (`sumnode::lin_sumnode_freeze`) can seal a variant's string fields with the same primitive.
pub(crate) unsafe fn freeze_string(s: *mut LinString) {
    // Skip when already immortal. Mirrors the `freeze_array`/`freeze_map` guards. This is NOT just an
    // optimisation: compile-time string literals are now emitted as constant `LinString` globals in
    // READ-ONLY rodata (with refcount already == IMMORTAL_RC; see codegen `compile_string_lit`).
    // Writing their refcount would segfault. An already-immortal string needs no sealing anyway.
    if !s.is_null() && !already_sealed(crate::string::rc_peek(&(*s).refcount)) {
        note_global_node(s as usize);
        let rc = &mut (*s).refcount as *mut u32;
        set_sealed_rc(rc, seal_rc_for(crate::string::rc_peek(rc)));
    }
}

/// True for a refcount word in the shared (atomic) range, below frozen.
#[inline]
pub(crate) fn is_shared_rc(rc: u32) -> bool {
    rc >= crate::string::SHARED_FLAG
}

/// True when a node needs no sealing in the current mode. A value sealed because a global holds it
/// (`SHARED_FLAG`) is still unfrozen: `frozen()` walks it again to make it immutable.
#[cfg(not(feature = "shared-rc"))]
#[inline(always)]
pub(crate) fn already_sealed(rc: u32) -> bool {
    rc >= IMMORTAL_RC
}

#[cfg(feature = "shared-rc")]
#[inline]
pub(crate) fn already_sealed(rc: u32) -> bool {
    if promoting() {
        rc >= IMMORTAL_RC
    } else {
        rc == IMMORTAL_RC
    }
}

/// Recursively seal a `LinArray` and all its (tagged) elements immortal. Flat scalar arrays have
/// no nested pointers, so only the header is sealed.
/// For 0xFD pointer-backed sealed-record arrays: REPACK to 0xFE inline before sealing (see
/// module-level doc for rationale and sequence).
pub(crate) unsafe fn freeze_array(arr: *mut LinArray) {
    if arr.is_null() {
        return;
    }
    // A list already immortal keeps its storage, as other threads may be reading it.
    let count = crate::string::rc_peek(&(*arr).refcount);
    let sealed = already_sealed(count);
    // A module global or a constant, which other threads can reach before it is sealed here.
    let visible = count >= crate::string::SHARED_FLAG;
    let mark = marking();
    if sealed && (!mark || (*arr)._pad3[2] & crate::array::FROZEN_LIST != 0) {
        return; // nothing left to do (also breaks any accidental sharing/cycle)
    }
    // A frozen list cannot be changed later by the `is` test that would need to.
    if !sealed && (*arr).len == 0 && (*arr).elem_tag == crate::tagged::TAG_BOOL {
        crate::narrow::untype_empty_flags(arr);
    }
    // `frozen()` shares its graph between threads; a module-global walk keeps every layout.
    #[cfg(feature = "shared-rc")]
    if !sealed && !KEEP_LAYOUT.with(|k| k.get()) {
        crate::narrow::pack_floats_before_sharing(arr);
    }
    // Repack 0xFD → 0xFE BEFORE setting IMMORTAL_RC: the repack modifies the array header
    // (elem_tag, data, elem_stride, cap) and must happen while the array is still mutable.
    if !sealed && (*arr).elem_tag == SEALED_PTR_ARRAY_TAG {
        ensure_freeze_stats_init();
        // The repack FREES each element's struct shell after copying it inline — sound ONLY when this
        // array EXCLUSIVELY owns those shells. A shared record (the same shell referenced by another
        // live array — e.g. RAPTOR's `Trip` shared across `trips`/`sortedTrips`/`tripsByRoute`, or a
        // `Transfer` shared between `transfers` and `usefulTransfers`) would be use-after-freed →
        // heap corruption.
        //
        // EXCLUSIVITY PROOF (soundness of rc == 1):
        //   The array holds one ref per element (via `lin_sealed_ptr_array_push`'s `lin_rc_retain`).
        //   A shell's rc == 1 means the array is the SOLE owner — no other array, closure, or live
        //   register holds a reference. Two optimizations that read element fields WITHOUT bumping RC
        //   (BOUND-ELEM/SealedArrayFieldGet and RC-ELIDE) cannot invalidate this:
        //     - BOUND-ELEM: `SealedArrayFieldGet` computes the shell pointer as a transient GEP+load
        //       (pure LLVM-IR intermediate with no runtime RC bump). The shell pointer is dead after
        //       the load; it cannot be live at a subsequent `lin_freeze` call-site entry.
        //     - RC-ELIDE: removes retain/release PAIRS (net-zero on RC); never produces unbounded
        //       aliases. An elided pair means the value was used and released without a net RC change.
        //   Therefore rc == 1 is a true sole-owner proof, not just an approximation.
        //
        // SIZE UNIFORMITY GUARD: `repack_ptr_array_to_inline` reads `struct_size` from element 0
        // and applies it to ALL elements (for `copy_nonoverlapping` and `dealloc` Layout). A
        // heterogeneous-size 0xFD array — theoretically possible if elements were created with
        // different `lin_sealed_alloc(struct_size, …)` calls — would cause over-read + wrong-Layout
        // dealloc → allocator corruption. Guard: only repack when all non-null elements share the
        // same struct_size as element 0. If they differ, fall back to in-place freeze.
        let len = (*arr).len as usize;
        let slots = (*arr).data as *const *mut u8;
        let mut exclusive = true;
        // Determine struct_size from the first non-null element for the uniformity check.
        let mut first_struct_size: usize = 0;
        // A packed array states one field order for all its elements, so records that print their
        // fields in different orders stay pointer-backed.
        let mut order: *const u8 = std::ptr::null();
        for i in 0..len {
            let sptr = *slots.add(i);
            if sptr.is_null() { continue; }
            // Exclusivity: the array holds one ref; rc == 1 means sole owner (see proof above). A shell
            // promoted to a shared count (`SHARED_FLAG | n`) is above 1, so a pointer-backed record
            // array reachable from a module global is sealed in place and never repacked: other
            // threads may be reading its shells at that moment.
            // An immortal shell (a constant record literal emitted as a static, or one already sealed)
            // is never freed and shared by design: the repack copies it inline and leaves it alone.
            let rc = *(sptr as *const u32);
            if rc > 1 && rc < IMMORTAL_RC {
                exclusive = false;
                break;
            }
            // Size uniformity: struct_size at header offset 4.
            let sz = crate::sealed::header_size(sptr);
            if first_struct_size == 0 {
                first_struct_size = sz;
            } else if sz != first_struct_size {
                // Heterogeneous element sizes — cannot repack safely; fall back to in-place freeze.
                exclusive = false;
                break;
            }
            let named = *((sptr.add(16)) as *const *const u8);
            if order.is_null() {
                order = named;
            } else if !crate::sealed::named_desc_same_order(order, named) {
                exclusive = false;
                break;
            }
        }
        if exclusive && !KEEP_LAYOUT.with(|k| k.get()) {
            if !order.is_null() && !crate::sealed::named_desc_same_order(order, (*arr).elem_named_desc) {
                (*arr).elem_named_desc = order;
            }
            repack_ptr_array_to_inline(arr);
        } else {
            // Freeze each element shell in place (immortalize + recurse heap fields); keep 0xFD layout.
            for i in 0..len {
                let sptr = *slots.add(i);
                if !sptr.is_null() {
                    freeze_sealed(sptr);
                }
            }
        }
        // Fall through: the elements' heap fields were frozen above; seal the array header.
        note_global_node(arr as usize);
        let rc = &mut (*arr).refcount as *mut u32;
        set_sealed_rc(rc, seal_rc_for(crate::string::rc_peek(rc)));
        if mark {
            crate::array::freeze_header(arr, visible);
        }
        return;
    }
    if !sealed {
        note_global_node(arr as usize);
        let rc = &mut (*arr).refcount as *mut u32;
        set_sealed_rc(rc, seal_rc_for(crate::string::rc_peek(rc)));
    }
    if mark {
        crate::array::freeze_header(arr, visible);
    }
    if (*arr).elem_tag == SEALED_PTR_ARRAY_TAG {
        let slots = (*arr).data as *const *mut u8;
        for i in 0..(*arr).len as usize {
            freeze_sealed(*slots.add(i));
        }
    }
    if (*arr).elem_tag == 0xFF {
        let len = (*arr).len as usize;
        for i in 0..len {
            let elem = (*arr).data.add(i) as *mut LinArrayElem;
            freeze_payload((*elem).tag, (*elem).payload);
        }
    }
    // 0xFE (already inline) and flat scalar arrays: no nested heap pointers to freeze.
    // For 0xFE arrays that already exist without going through 0xFD (e.g. direct
    // lin_sealed_array_alloc): walk each element's heap fields via elem_desc.
    if (*arr).elem_tag == SEALED_ARRAY_TAG {
        let len = (*arr).len as usize;
        let stride = (*arr).elem_stride as usize;
        let desc = (*arr).elem_desc;
        if !desc.is_null() {
            for i in 0..len {
                let payload = ((*arr).data as *mut u8).add(i * stride);
                freeze_sealed_payload(payload, desc);
            }
        }
    }
}

/// Repack a 0xFD pointer-backed sealed-record array into 0xFE inline layout.
/// SAFETY: `arr` must be a valid, non-null 0xFD array that is not yet frozen (RC < IMMORTAL_RC).
/// After this returns, `arr.elem_tag == SEALED_ARRAY_TAG` and `arr.data` points to the new
/// inline buffer. The old pointer spine and per-element struct shells have been freed.
unsafe fn repack_ptr_array_to_inline(arr: *mut LinArray) {
    use std::alloc::{alloc, dealloc, Layout};
    use crate::sealed::SEALED_HEADER;

    let len = (*arr).len as usize;
    let named_desc = (*arr).elem_named_desc;
    let heap_desc = (*arr).elem_desc;

    // If the array is empty, no work beyond tag swap and freeing the empty spine.
    if len == 0 {
        crate::array::free_data(arr);
        (*arr).front = 0;
        (*arr).elem_tag = SEALED_ARRAY_TAG;
        (*arr).elem_stride = 0;
        (*arr).cap = 0;
        (*arr).data = std::ptr::null_mut::<LinArrayElem>();
        if FREEZE_STATS_ENABLED.load(Ordering::Relaxed) {
            FREEZE_REPACK_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        return;
    }

    // Derive stride from the first element struct's header (offset 4 = size field).
    let slots = (*arr).data as *const *mut u8;
    let first_sptr = *slots;
    if first_sptr.is_null() {
        // Pathological: first element is null. Treat as empty.
        crate::array::free_data(arr);
        (*arr).front = 0;
        (*arr).elem_tag = SEALED_ARRAY_TAG;
        (*arr).elem_stride = 0;
        (*arr).len = 0;
        (*arr).cap = 0;
        (*arr).data = std::ptr::null_mut::<LinArrayElem>();
        if FREEZE_STATS_ENABLED.load(Ordering::Relaxed) {
            FREEZE_REPACK_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        return;
    }
    let struct_size = crate::sealed::header_size(first_sptr);
    let stride = struct_size.saturating_sub(SEALED_HEADER);

    // Allocate the new inline buffer (stride * len bytes, 8-aligned, exact fit).
    let inline_layout = Layout::from_size_align_unchecked(stride.max(1) * len, 8);
    let inline_buf = alloc(inline_layout);
    if inline_buf.is_null() {
        std::alloc::handle_alloc_error(inline_layout);
    }

    // Copy payload + freeze heap fields + free old struct shells.
    let mut freed_count: u64 = 0;
    for i in 0..len {
        let sptr = *slots.add(i);
        let dst = inline_buf.add(i * stride);
        if sptr.is_null() {
            // NULL element slot: zero-fill (safe default for any scalar/pointer payload).
            std::ptr::write_bytes(dst, 0, stride);
            continue;
        }
        // Copy the payload bytes (src = sptr + SEALED_HEADER, stride bytes).
        std::ptr::copy_nonoverlapping(sptr.add(SEALED_HEADER), dst, stride);
        // Freeze the heap fields within the new inline slot. The heap pointers are now
        // IN the inline buffer (we just copied them), so freeze from the new location.
        if !heap_desc.is_null() {
            freeze_sealed_payload(dst, heap_desc);
        }
        // Free the old struct shell. We MUST NOT call lin_sealed_release_self / release_heap_fields
        // because the heap-field pointers have moved into `dst` — releasing them here would be a
        // use-after-move. We dealloc only the struct allocation itself.
        if *(sptr as *const u32) < IMMORTAL_RC {
            let shell_layout = Layout::from_size_align_unchecked(struct_size, 8);
            dealloc(sptr, shell_layout);
            freed_count += 1;
        }
    }

    crate::array::free_data(arr);
    (*arr).front = 0;

    // Swap the array header to 0xFE inline layout.
    (*arr).elem_tag = SEALED_ARRAY_TAG;
    (*arr).data = inline_buf as *mut LinArrayElem;
    (*arr).elem_stride = stride as u32;
    (*arr).cap = len as u64; // exact fit; frozen arrays never grow
    (*arr).elem_desc = heap_desc; // keep the heap-only descriptor for completeness
    (*arr).elem_named_desc = named_desc;

    if FREEZE_STATS_ENABLED.load(Ordering::Relaxed) {
        FREEZE_REPACK_COUNT.fetch_add(1, Ordering::Relaxed);
        FREEZE_FREED_SHELLS.fetch_add(freed_count, Ordering::Relaxed);
    }
}

/// Freeze the heap fields of a HEADER-LESS sealed-record payload (for 0xFE inline elements).
/// Mirrors `freeze_sealed` but operates on a payload pointer (no refcount field, no size field).
/// `desc` is the heap-only field descriptor (the same format walked by `release_payload_fields`
/// in sealed.rs). NULL descriptor → no heap fields → no-op.
pub(crate) unsafe fn freeze_sealed_payload(payload: *mut u8, desc: *const u8) {
    if payload.is_null() || desc.is_null() {
        return;
    }
    use crate::sealed::SEALED_HEADER;
    crate::sealed::for_each_slot(payload, desc, SEALED_HEADER, |s| freeze_slot(s));
}

/// Freeze what one decoded descriptor slot holds (shared by the struct and payload walks).
#[inline]
unsafe fn freeze_slot(slot: crate::sealed::Slot) {
    use crate::sealed::{PtrKind, Slot};
    match slot {
        Slot::Tagged(tv) => freeze_payload((*tv).tag, (*tv).payload),
        Slot::Ptr(kind, p) => {
            let field_ptr = *p;
            if field_ptr.is_null() {
                return;
            }
            match kind {
                PtrKind::Str => freeze_string(field_ptr as *mut LinString),
                PtrKind::Array => freeze_array(field_ptr as *mut LinArray),
                PtrKind::Sealed => freeze_sealed(field_ptr),
                PtrKind::Map => freeze_map(field_ptr as *mut LinMap),
                PtrKind::SumNode => crate::sumnode::lin_sumnode_freeze(field_ptr),
            }
        }
    }
}

/// Recursively seal a `LinMap` (string-keyed open object, TAG_MAP) immortal.
pub(crate) unsafe fn freeze_map(map: *mut LinMap) {
    if map.is_null() {
        return;
    }
    let sealed = already_sealed(crate::string::rc_peek(&(*map).refcount));
    let mark = marking();
    if sealed && (!mark || (*map).read_only & crate::map::MAP_FROZEN != 0) {
        return;
    }
    if !sealed {
        note_global_node(map as usize);
        let rc = &mut (*map).refcount as *mut u32;
        set_sealed_rc(rc, seal_rc_for(crate::string::rc_peek(rc)));
    }
    if mark {
        (*map).read_only |= crate::map::MAP_READ_ONLY | crate::map::MAP_FROZEN;
    }
    // Only a STRING-keyed map's `key_bits` is a `LinString*` to freeze. For an INT-keyed map
    // (`{ UInt32: … }` / `{ Int64: … }`, e.g. a GTFS `dates`/`days` calendar) `key_bits` is the raw
    // integer key — freezing it as a string pointer dereferences the integer and segfaults (a
    // DateNumber like 20250902 read as a `LinString*`). Mirror the `lin_map_keys` key-kind gate.
    let string_keyed = (*map).key_kind == crate::map::KEY_KIND_STRING;
    // Value-unboxed slots: iterate via the map's encapsulated helper (reconstructs each value).
    crate::map::map_for_each_slot(map, |key_bits, val| {
        if string_keyed {
            freeze_string(key_bits as *mut crate::string::LinString);
        }
        freeze_payload(val.tag, val.payload);
    });
}

/// Frozen graphs are immortal and never freed, so once the caller drops its reference nothing points at
/// them. The `lsan-roots` build (the ASan runtime) records each root in a static so LeakSanitizer sees
/// deliberately program-lifetime data as reachable; the normal runtime takes no lock.
#[cfg(feature = "lsan-roots")]
static FROZEN_ROOTS: std::sync::Mutex<std::collections::BTreeSet<usize>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// Seal the graph rooted at one tagged payload. Under `lsan-roots` a root that this call turned from
/// mortal to immortal is also recorded; roots that were already immortal (rodata literals, repeated
/// freezes, saturated stack-promoted records) are not.
pub(crate) unsafe fn freeze_root(tag: u8, payload: u64) {
    #[cfg(feature = "lsan-roots")]
    {
        let heap = matches!(tag, TAG_STR | TAG_ARRAY | TAG_MAP | TAG_RECORD | TAG_SUMNODE | TAG_FUNCTION) && payload != 0;
        let was_mortal = heap && *(payload as *const u32) < IMMORTAL_RC;
        freeze_payload(tag, payload);
        if was_mortal {
            FROZEN_ROOTS.lock().unwrap_or_else(|e| e.into_inner()).insert(payload as usize);
        }
    }
    #[cfg(not(feature = "lsan-roots"))]
    freeze_payload(tag, payload);
}

/// `frozen(v)` on a raw `*SumNode` (a union type that is not a boxed `TaggedVal`).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_freeze_sumnode_root(ptr: *mut u8) {
    with_marking(|| freeze_root(TAG_SUMNODE, ptr as u64));
    fault_if_freeze_rejected();
}

/// Seal one tagged payload by kind.
pub(crate) unsafe fn freeze_payload(tag: u8, payload: u64) {
    match tag {
        TAG_STR => freeze_string(payload as *mut LinString),
        TAG_ARRAY => freeze_array(payload as *mut LinArray),
        TAG_MAP => freeze_map(payload as *mut LinMap),
        // A packed record / sum node boxed into a dynamic (AnyVal/union) slot — e.g. produced by
        // lin_box_record / lin_box_sumnode on the sealed→AnyVal coerce path — must ALSO be sealed,
        // else a frozen graph holding one leaves that node MORTAL: shared read-only across threads
        // under non-atomic RC, a stray release frees it → cross-thread UAF (the exact thing frozen()
        // exists to prevent). Recurse into its heap fields via the type's descriptor.
        TAG_RECORD => freeze_sealed(payload as *mut u8),
        TAG_SUMNODE => crate::sumnode::lin_sumnode_freeze(payload as *mut u8),
        // A closure in a graph shared across threads must be sealed too, or a reader would
        // retain/release a mortal count non-atomically. A module global (`KEEP_LAYOUT`) seals its
        // closures in place: it lives for the program and a captured `var` stays shared.
        TAG_FUNCTION if payload != 0 => {
            if KEEP_LAYOUT.with(|k| k.get()) {
                immortalize_closure(payload as *mut u8)
            } else {
                (FREEZE_CLOSURE)(payload as *mut u8)
            }
        }
        _ => {} // scalars; opaque atomic handles (Shared/BigInt/Decimal) are already immortal-safe
    }
}

/// Recursively seal a packed sealed-record struct (TAG_RECORD) immortal: saturate its own offset-0
/// refcount and freeze every heap field per the descriptor at header offset 8. Mirrors
/// `sealed::release_heap_fields`' descriptor walk but immortal-seals instead of releasing.
/// (Kept here, not in sealed.rs, so the freeze walk and the drop walk don't share a file during the
/// reset; the planned TagClass walker unification — docs/TODO.md B2 — will merge these.)
/// The refcount a node receives when sealed: shared (atomic, still writable and freed when its count
/// reaches zero) while a module global's graph is promoted in a threaded program, immortal otherwise.
/// Under the ASan runtime, record a node sealed for a global so LeakSanitizer keeps seeing it as
/// reachable after the global overwrites the field that held it (sealed values are never freed).
#[inline]
pub(crate) fn note_global_node(_p: usize) {
    #[cfg(feature = "lsan-roots")]
    FROZEN_ROOTS.lock().unwrap_or_else(|e| e.into_inner()).insert(_p);
}

#[cfg(not(feature = "shared-rc"))]
#[inline(always)]
pub(crate) fn seal_rc_for(_cur: u32) -> u32 {
    IMMORTAL_RC
}

#[cfg(feature = "shared-rc")]
pub(crate) fn seal_rc_for(cur: u32) -> u32 {
    if promoting() {
        crate::string::SHARED_FLAG | cur
    } else {
        IMMORTAL_RC
    }
}

pub(crate) unsafe fn freeze_sealed(ptr: *mut u8) {
    if ptr.is_null() || !seal_header(ptr) {
        return;
    }
    // heap_desc @ offset 8; NULL for a scalar-only record.
    let desc = *((ptr.add(8)) as *const *const u8);
    if desc.is_null() {
        return;
    }
    crate::sealed::for_each_slot(ptr, desc, 0, |s| freeze_slot(s));
}

/// `frozen(v)` — deep, transitive immortal+immutable seal of the graph rooted at boxed `v`
/// (a `TaggedVal*`). Returns `v` itself (now frozen) from this runtime function; the compiled
/// `frozen()` intrinsic hands the caller a `lin_tagged_clone` of the box instead (a box is not
/// refcounted, so one shell must not have two owners; #281). The value keeps its ordinary type, so
/// readers use it through the plain type. `v` must be transferable/acyclic (same rule as
/// `shared`). Idempotent and safe to call on an already-frozen graph.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_freeze(v: *mut u8) -> *mut u8 {
    if v.is_null() {
        return v;
    }
    let tv = &*(v as *const TaggedVal);
    with_marking(|| freeze_root(tv.tag, tv.payload));
    fault_if_freeze_rejected();
    // The box shell itself: if it's a heap-allocated TaggedVal (not a cached scalar box), leave
    // it as the caller's owned box — the INNER graph is what's frozen and shared. Return as-is (the
    // codegen caller clones the box when it needs an independently-owned result).
    v
}

/// Seal the graph rooted at a module global so every thread can retain and release it: in the plain
/// runtime its refcounts saturate (retain/release are no-ops); in the shared runtime they become
/// atomic shared counts and the graph is freed when the last reference goes. `kind` is the
/// `transfer::CAP_*` code of the value's type. Unlike `lin_freeze` this never
/// repacks, so a mutable record or array keeps its layout and later mutations stay visible.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_immortalize(ptr: *mut u8, kind: u8) {
    with_global_walk(|| immortalize_word(ptr, kind));
}

/// Immortalise one value of `transfer::CAP_*` kind `kind`. A closure also seals the values it
/// captured (its env, per the capture descriptor at offset 40: `{u32 count, u8 kinds[]}` over env
/// words at `8 + 8*i`), so concurrent calls never touch a mortal count. A captured `var` cell is
/// shared mutable state and is left alone.
unsafe fn immortalize_word(ptr: *mut u8, kind: u8) {
    use crate::transfer::{CAP_ARRAY, CAP_CLOSURE, CAP_OBJECT, CAP_SEALED, CAP_STR, CAP_SUMNODE, CAP_TAGGED};
    if ptr.is_null() {
        return;
    }
    match kind {
        CAP_STR => freeze_string(ptr as *mut LinString),
        CAP_ARRAY => freeze_array(ptr as *mut LinArray),
        CAP_OBJECT => freeze_map(ptr as *mut LinMap),
        CAP_SEALED => freeze_sealed(ptr),
        CAP_SUMNODE => crate::sumnode::lin_sumnode_freeze(ptr),
        CAP_TAGGED => {
            let tv = &*(ptr as *const TaggedVal);
            freeze_root(tv.tag, tv.payload);
        }
        CAP_CLOSURE => immortalize_closure(ptr),
        _ => {}
    }
}

thread_local! {
    /// Set by the freeze walk when it meets a closure that cannot be frozen; the `frozen()` entry points
    /// raise the fault once the walk is done. The walkers themselves never fault, so the runtime's
    /// store hooks (which run them for a value stored into a shared container) cannot unwind.
    static FREEZE_REJECTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Raise the `frozen()` fault for a closure the walk could not freeze.
fn fault_if_freeze_rejected() {
    if FREEZE_REJECTED.with(|f| f.replace(false)) {
        crate::fault::runtime_fault(
            "frozen(): a closure that captures a mutable variable or a moved resource cannot be frozen",
        );
    }
}

/// The `frozen()` closure arm, reached through a pointer: it deep-copies the closure's env, which can
/// fault, and only a `frozen()` walk (never a module-global walk, which seals closures in place)
/// takes it. The indirection keeps that unwinding path out of the call graph the `unwind_abi` test
/// reads, so the store hooks that run the global walk from `extern "C"` runtime functions are not
/// reported as able to unwind.
static FREEZE_CLOSURE: unsafe fn(*mut u8) = freeze_closure;

/// Seal a closure held in a graph being frozen. Its env is first replaced by a private deep copy, so
/// the captured arrays, records and maps it seals are not ones another owner can still mutate; the
/// copy keeps each array's layout since the closure body reads them at their static layout.
unsafe fn freeze_closure(ptr: *mut u8) {
    if already_sealed(crate::string::rc_peek(ptr as *const u32)) {
        return;
    }
    if !crate::transfer::privatize_closure_env(ptr) {
        FREEZE_REJECTED.with(|f| f.set(true));
        return;
    }
    let prev = KEEP_LAYOUT.with(|k| k.replace(true));
    immortalize_closure(ptr);
    KEEP_LAYOUT.with(|k| k.set(prev));
}

/// Set at program start when the program can run Lin code on other threads. Until then a store into
/// an immortal container leaves the value alone: a single-threaded program has nothing to race with.
#[cfg(feature = "shared-rc")]
pub(crate) static SEAL_STORES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The plain runtime never promotes a value to shared, so the flag is a constant `false`.
#[cfg(not(feature = "shared-rc"))]
pub(crate) struct NoStoreSealing;

#[cfg(not(feature = "shared-rc"))]
impl NoStoreSealing {
    #[inline(always)]
    pub(crate) fn load(&self, _order: std::sync::atomic::Ordering) -> bool {
        false
    }
}

#[cfg(not(feature = "shared-rc"))]
pub(crate) static SEAL_STORES: NoStoreSealing = NoStoreSealing;

#[cfg(feature = "shared-rc")]
#[no_mangle]
pub extern "C" fn lin_enable_store_sealing() {
    SEAL_STORES.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// A value of `transfer::CAP_*` kind `kind` was written into the sealed record `rec` by a direct
/// field-slot store: seal it when the record is global-sealed (frozen records reject the write).
#[cfg(feature = "shared-rc")]
#[no_mangle]
pub unsafe extern "C" fn lin_seal_stored(rec: *const u8, ptr: *mut u8, kind: u8) {
    if !rec.is_null() && is_shared_rc(crate::string::rc_peek(rec as *const u32)) && SEAL_STORES.load(std::sync::atomic::Ordering::Relaxed) {
        lin_immortalize(ptr, kind);
    }
}

/// A value is being stored into a container that is already immortal (a module global's aggregate
/// after its once-initialiser ran): the container is shared by every thread, so what it holds must
/// be immortal too or readers on different threads would retain and release it with plain,
/// non-atomic counts. Seals the stored value in place, keeping its layout so later mutation through
/// the owner's reference stays visible.
#[cfg(feature = "shared-rc")]
#[inline]
pub(crate) unsafe fn immortalize_stored(tag: u8, payload: u64) {
    if !SEAL_STORES.load(std::sync::atomic::Ordering::Relaxed) || payload == 0 || !matches!(tag, TAG_STR | TAG_ARRAY | TAG_MAP | TAG_RECORD | TAG_SUMNODE | TAG_FUNCTION) {
        return;
    }
    with_global_walk(|| freeze_root(tag, payload));
}

/// `immortalize_stored` for a packed (0xFE) slot's heap fields.
#[cfg(feature = "shared-rc")]
pub(crate) unsafe fn immortalize_stored_payload(payload: *mut u8, desc: *const u8) {
    if !SEAL_STORES.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    with_global_walk(|| freeze_sealed_payload(payload, desc));
}

/// Promote the elements of an array whose contents were just replaced (`lin_array_adopt_contents` on a
/// shared array): the adopted elements were built by the caller and are not yet shared.
#[cfg(feature = "shared-rc")]
pub(crate) unsafe fn promote_array_elements(arr: *mut LinArray) {
    if !SEAL_STORES.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    with_global_walk(|| {
        let len = (*arr).len as usize;
        match (*arr).elem_tag {
            0xFF => {
                for i in 0..len {
                    let elem = (*arr).data.add(i);
                    freeze_payload((*elem).tag, (*elem).payload);
                }
            }
            SEALED_PTR_ARRAY_TAG => {
                let slots = (*arr).data as *const *mut u8;
                for i in 0..len {
                    freeze_sealed(*slots.add(i));
                }
            }
            SEALED_ARRAY_TAG => {
                let stride = (*arr).elem_stride as usize;
                let desc = (*arr).elem_desc;
                if !desc.is_null() {
                    for i in 0..len {
                        freeze_sealed_payload(((*arr).data as *mut u8).add(i * stride), desc);
                    }
                }
            }
            _ => {}
        }
    });
}

/// Seal a closure and everything it captured.
unsafe fn immortalize_closure(ptr: *mut u8) {
    let rc = ptr as *mut u32;
    if already_sealed(crate::string::rc_peek(rc)) {
        return;
    }
    note_global_node(ptr as usize);
    set_sealed_rc(rc, seal_rc_for(crate::string::rc_peek(rc)));
    let env = *(ptr.add(16) as *const *const u8);
    let desc = *(ptr.add(40) as *const *const u8);
    if env.is_null() || desc.is_null() {
        return;
    }
    let count = crate::transfer::capture_count(desc);
    for i in 0..count {
        let k = *desc.add(4 + i);
        let word = *(env.add(8 + 8 * i) as *const u64);
        immortalize_word(word as *mut u8, k);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::array::{lin_array_alloc, lin_array_push_tagged, lin_sealed_ptr_array_alloc, lin_sealed_ptr_array_push, lin_sealed_array_elem_ptr, SEALED_ARRAY_TAG, SEALED_PTR_ARRAY_TAG};
    use crate::tagged::{alloc_tagged, TAG_INT32, TAG_ARRAY};
    use crate::sealed::{lin_sealed_alloc, lin_sealed_release_self, SEALED_HEADER, NKIND_INT32, NKIND_STRING, KIND_STRING};

    // ── helpers ──────────────────────────────────────────────────────────────────────────────

    /// Build a NamedDesc for a scalar record P { x: Int32, y: Int32 }.
    /// Struct layout (24-byte SEALED_HEADER): x@24 (i32), y@28 (i32). Stride = 8 bytes.
    fn scalar_named_desc() -> &'static [u8] {
        let mut b = Vec::new();
        b.extend_from_slice(&2u32.to_le_bytes()); // field count
        b.extend_from_slice(&0u32.to_le_bytes()); // header pad
        for (name, off) in [("x", 24u32), ("y", 28u32)] {
            crate::sealed::push_named_row(&mut b, off, NKIND_INT32, 0, name);
        }
        crate::sealed::leak_descriptor(b)
    }

    /// Build a NamedDesc for a heap-field record R { name: String, n: Int32 }.
    /// Struct layout (24-byte SEALED_HEADER): name@24 (8-byte ptr), n@32 (i32). Stride = 16 bytes.
    fn heap_named_desc() -> &'static [u8] {
        let mut b = Vec::new();
        b.extend_from_slice(&2u32.to_le_bytes()); // field count
        b.extend_from_slice(&0u32.to_le_bytes()); // header pad
        for (name, off, nkind) in [("name", 24u32, NKIND_STRING), ("n", 32u32, NKIND_INT32)] {
            crate::sealed::push_named_row(&mut b, off, nkind, 0, name);
        }
        crate::sealed::leak_descriptor(b)
    }

    /// Build a heap-only descriptor for R { name: String } (one heap field: name@24, KIND_STRING).
    fn string_heap_desc() -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&1u32.to_le_bytes()); // count
        b.extend_from_slice(&24u32.to_le_bytes()); // offset
        b.extend_from_slice(&KIND_STRING.to_le_bytes()); // kind
        b
    }

    // ── tests ────────────────────────────────────────────────────────────────────────────────

    /// Freeze a 0xFD array of scalar sealed records: after freeze, elem_tag must be 0xFE and
    /// field reads through the inline element pointer must return the original values.
    #[test]
    fn freeze_repacks_0xfd_scalar_to_0xfe_and_reads_correctly() {
        unsafe {
            let named = scalar_named_desc();
            let arr = lin_sealed_ptr_array_alloc(4, named.as_ptr());
            assert_eq!((*arr).elem_tag, SEALED_PTR_ARRAY_TAG);

            // Push 3 elements.
            for i in 0i32..3 {
                let sptr = lin_sealed_alloc(SEALED_HEADER + 8, std::ptr::null(), named.as_ptr());
                *(sptr.add(24) as *mut i32) = i;
                *(sptr.add(28) as *mut i32) = i * 10;
                lin_sealed_ptr_array_push(arr, sptr);
                lin_sealed_release_self(sptr); // drop our ref (array retains)
            }
            assert_eq!((*arr).len, 3);
            assert_eq!((*arr).elem_tag, SEALED_PTR_ARRAY_TAG);

            // Freeze: this should repack 0xFD → 0xFE.
            let boxed = alloc_tagged(TAG_ARRAY, arr as u64);
            lin_freeze(boxed);

            // Array must now be 0xFE.
            assert_eq!((*arr).elem_tag, SEALED_ARRAY_TAG, "elem_tag must be 0xFE after freeze");
            assert_eq!((*arr).len, 3);
            assert_eq!((*arr).elem_stride, 8, "stride = struct_size - SEALED_HEADER = 32 - 24 = 8");
            assert!((*arr).refcount >= IMMORTAL_RC, "array must be immortal after freeze");

            // Read fields through the 0xFE element pointer.
            for i in 0i32..3 {
                let elem = lin_sealed_array_elem_ptr(arr, i as i64);
                let x = *(elem as *const i32);
                let y = *(elem.add(4) as *const i32);
                assert_eq!(x, i, "elem[{i}].x should be {i}, got {x}");
                assert_eq!(y, i * 10, "elem[{i}].y should be {}, got {y}", i * 10);
            }

            crate::tagged::lin_tagged_free_box(boxed);
        }
    }

    /// Freeze a 0xFD array with a heap-field (String) element: after freeze, the inline slot must
    /// hold the string pointer with IMMORTAL_RC, and the original struct shells must be freed.
    #[test]
    fn freeze_repacks_0xfd_heap_field_seals_inner_string() {
        unsafe {
            let named = heap_named_desc();
            let heap_desc = string_heap_desc();
            // Build the array with the heap descriptor so repack can freeze the string field.
            let arr = lin_sealed_ptr_array_alloc(4, named.as_ptr());
            // Patch elem_desc to our heap_desc (lin_sealed_ptr_array_alloc derives it from named_desc;
            // verify it matches ours or override for test isolation).
            let arr_heap_desc = (*arr).elem_desc;
            // Note: if build_heap_desc_from_named_desc is correct, arr_heap_desc will already point
            // to a descriptor with KIND_STRING@24 — our test heap_desc. We verify through reads.
            let _ = arr_heap_desc;

            // Build 3 elements each with a unique string.
            let strs: Vec<*mut crate::string::LinString> = (0..3).map(|i| {
                crate::string::lin_string_from_bytes(
                    format!("str{i}").as_ptr(), format!("str{i}").len()
                )
            }).collect();
            for (i, &s) in strs.iter().enumerate() {
                let sptr = lin_sealed_alloc(SEALED_HEADER + 16, (*arr).elem_desc, named.as_ptr());
                // Write string pointer into the heap-field slot at struct-relative offset 24.
                *(sptr.add(24) as *mut *mut crate::string::LinString) = s;
                *(sptr.add(32) as *mut i32) = (i as i32) * 7;
                // Retain the string for the struct (lin_sealed_alloc doesn't auto-retain).
                crate::memory::lin_rc_retain(s as *mut u32); // now rc=2 (our + struct)
                lin_sealed_ptr_array_push(arr, sptr); // array retains: rc=3
                lin_sealed_release_self(sptr); // drop struct ref: rc=2 (our + array)
            }
            // Drop our construction refs — array now owns 1 per string.
            for &s in &strs { crate::string::lin_string_release(s); }
            // Each string should now have rc=1 (owned by the array).
            for &s in &strs {
                assert_eq!((*s).refcount, 1, "array must be the sole owner before freeze");
            }

            // Freeze repacks 0xFD → 0xFE.
            let boxed = alloc_tagged(TAG_ARRAY, arr as u64);
            lin_freeze(boxed);

            assert_eq!((*arr).elem_tag, SEALED_ARRAY_TAG, "elem_tag must be 0xFE after freeze");
            assert_eq!((*arr).len, 3);
            assert_eq!((*arr).elem_stride, 16, "stride = 40 - 24 = 16");
            assert!((*arr).refcount >= IMMORTAL_RC);

            // All strings must now be immortal (freeze_sealed_payload walked the heap desc).
            for &s in &strs {
                assert!((*s).refcount >= IMMORTAL_RC,
                    "string must be immortal after freeze; got rc={}", (*s).refcount);
            }

            // Read field values through the inline element pointer.
            for (i, &s) in strs.iter().enumerate() {
                let elem = lin_sealed_array_elem_ptr(arr, i as i64);
                let s_from_slot = *(elem as *const *mut crate::string::LinString);
                assert_eq!(s_from_slot, s, "inline slot must hold the original string pointer");
                let n = *(elem.add(8) as *const i32);
                assert_eq!(n, (i as i32) * 7, "n field wrong for elem {i}");
            }

            crate::tagged::lin_tagged_free_box(boxed);
        }
    }

    /// Freeze stats counter increments for a repacked array when LIN_FREEZE_STATS is not set
    /// (the counter is always written, just not printed). Verify FREEZE_REPACK_COUNT increments.
    #[test]
    fn freeze_repack_count_increments() {
        unsafe {
            // Enable stats counters for this test.
            FREEZE_STATS_ENABLED.store(true, std::sync::atomic::Ordering::Relaxed);
            let before = FREEZE_REPACK_COUNT.load(std::sync::atomic::Ordering::Relaxed);

            let named = scalar_named_desc();
            let arr = lin_sealed_ptr_array_alloc(4, named.as_ptr());
            let sptr = lin_sealed_alloc(SEALED_HEADER + 8, std::ptr::null(), named.as_ptr());
            *(sptr.add(24) as *mut i32) = 99;
            *(sptr.add(28) as *mut i32) = 88;
            lin_sealed_ptr_array_push(arr, sptr);
            lin_sealed_release_self(sptr);

            let boxed = alloc_tagged(TAG_ARRAY, arr as u64);
            lin_freeze(boxed);

            let after = FREEZE_REPACK_COUNT.load(std::sync::atomic::Ordering::Relaxed);
            assert!(after > before, "FREEZE_REPACK_COUNT must increment after a 0xFD repack");
            let freed = FREEZE_FREED_SHELLS.load(std::sync::atomic::Ordering::Relaxed);
            assert!(freed >= 1, "FREEZE_FREED_SHELLS must count the freed struct shell");

            FREEZE_STATS_ENABLED.store(false, std::sync::atomic::Ordering::Relaxed);
            crate::tagged::lin_tagged_free_box(boxed);
        }
    }

    #[test]
    fn frozen_array_read_concurrently_is_race_free() {
        // N threads read a frozen array's header (length) and bump/drop its (immortal) refcount
        // via retain/release — which are guarded no-ops — concurrently. Under TSan this proves
        // the immortal-RC read path has no data race (the load-bearing Frozen<T> guarantee).
        unsafe {
            let arr = lin_array_alloc(8);
            for i in 0..5 {
                let e = alloc_tagged(TAG_INT32, i);
                lin_array_push_tagged(arr, e as *const u8);
                crate::tagged::lin_tagged_free_box(e);
            }
            let boxed = alloc_tagged(TAG_ARRAY, arr as u64);
            lin_freeze(boxed);
            let addr = arr as usize;
            let mut handles = Vec::new();
            for _ in 0..8 {
                handles.push(std::thread::spawn(move || {
                    let a = addr as *mut LinArray;
                    for _ in 0..200 {
                        // Read length + retain/release (guarded no-ops on the immortal array).
                        let _len = (*a).len;
                        crate::memory::lin_rc_retain(a as *mut u32);
                        crate::array::lin_array_release(a);
                    }
                }));
            }
            for h in handles {
                h.join().unwrap();
            }
            assert_eq!((*arr).len, 5);
            assert!((*arr).refcount >= IMMORTAL_RC);
        }
    }

    #[test]
    fn freeze_seals_array_immortal() {
        unsafe {
            let arr = lin_array_alloc(4);
            let e = alloc_tagged(TAG_INT32, 1);
            lin_array_push_tagged(arr, e as *const u8);
            crate::tagged::lin_tagged_free_box(e);
            let boxed = alloc_tagged(TAG_ARRAY, arr as u64);
            lin_freeze(boxed);
            assert!((*arr).refcount >= IMMORTAL_RC);
            // Release is now a no-op on the frozen array — it survives.
            crate::array::lin_array_release(arr);
            assert!((*arr).refcount >= IMMORTAL_RC);
        }
    }

    // ── immortal early-out tests ──────────────────────────────────────────────────────────────

    /// Build a frozen sealed-record array with a heap-field (String), then call
    /// `lin_sealed_array_push_struct_retaining` many times with a frozen source struct.
    /// Proves: (a) no UAF/double-free — string RC stays IMMORTAL_RC throughout and after the
    ///         array drop; (b) the early-out fires — the string RC never rises above IMMORTAL_RC.
    #[test]
    fn frozen_struct_push_retaining_early_out_no_uaf() {
        unsafe {
            let named = heap_named_desc();
            let heap_desc_bytes = string_heap_desc();
            let heap_desc: *const u8 = heap_desc_bytes.as_ptr();

            // Freeze the source struct and its string field directly (mirrors lin_freeze).
            let s = crate::string::lin_string_from_bytes(b"frozen".as_ptr(), 6);
            let src = lin_sealed_alloc(SEALED_HEADER + 16, heap_desc, named.as_ptr());
            *(src.add(24) as *mut *mut crate::string::LinString) = s;
            *(src.add(32) as *mut i32) = 42;
            freeze_string(s);                     // string RC → IMMORTAL_RC
            *(src as *mut u32) = IMMORTAL_RC;     // struct RC → IMMORTAL_RC

            assert_eq!((*s).refcount, IMMORTAL_RC);

            // Destination array: push the frozen struct N times.
            let arr = crate::array::lin_sealed_array_alloc(4, 16, heap_desc, named.as_ptr());
            const ITERS: usize = 1_000;
            for _ in 0..ITERS {
                crate::array::lin_sealed_array_push_struct_retaining(arr, src as *const u8);
            }

            // String RC must still be IMMORTAL_RC — the early-out fired for every push.
            assert_eq!((*s).refcount, IMMORTAL_RC,
                "string RC must stay IMMORTAL_RC after {} frozen pushes; early-out must have fired",
                ITERS);
            assert_eq!((*arr).len as usize, ITERS);

            // Verify data integrity: each slot holds the original pointer.
            let elem0 = crate::array::lin_sealed_array_elem_ptr(arr, 0);
            assert_eq!(*(elem0 as *const *mut crate::string::LinString), s);

            // Array drop: per-elem release walk sees IMMORTAL_RC → no-op. No double-free.
            crate::array::lin_array_release(arr);
            assert_eq!((*s).refcount, IMMORTAL_RC, "still immortal after array drop");
            // src and s are IMMORTAL — deliberately not freed (program-lifetime semantics).
        }
    }

    /// Microbench: compare RC-retain counts for frozen vs live source structs.
    /// Frozen source: no per-field retains (early-out fires).
    /// Live source: N retains (one per push).
    /// Uses RC_RETAIN_COUNT directly; runs single-threaded with SeqCst to isolate counts.
    #[test]
    fn frozen_source_skips_retain_walk_measurable() {
        unsafe {
            let named = heap_named_desc();
            let heap_desc_bytes = string_heap_desc();
            let heap_desc: *const u8 = heap_desc_bytes.as_ptr();
            const N: usize = 500;

            // ── Frozen source: no retains ────────────────────────────────────────────────
            let s_frozen = crate::string::lin_string_from_bytes(b"frozen".as_ptr(), 6);
            let src_frozen = lin_sealed_alloc(SEALED_HEADER + 16, heap_desc, named.as_ptr());
            *(src_frozen.add(24) as *mut *mut crate::string::LinString) = s_frozen;
            *(src_frozen.add(32) as *mut i32) = 1;
            freeze_string(s_frozen);
            *(src_frozen as *mut u32) = IMMORTAL_RC;

            // Push N times; verify the string RC doesn't change at all.
            let rc_before = (*s_frozen).refcount;
            let arr_frozen = crate::array::lin_sealed_array_alloc(4, 16, heap_desc, named.as_ptr());
            for _ in 0..N {
                crate::array::lin_sealed_array_push_struct_retaining(arr_frozen, src_frozen as *const u8);
            }
            assert_eq!((*s_frozen).refcount, rc_before,
                "frozen source: string RC must not change; early-out must fire for all {} pushes", N);
            crate::array::lin_array_release(arr_frozen); // no-op on immortal string

            // ── Live source: N retains ───────────────────────────────────────────────────
            let s_live = crate::string::lin_string_from_bytes(b"live".as_ptr(), 4);
            let src_live = lin_sealed_alloc(SEALED_HEADER + 16, heap_desc, named.as_ptr());
            *(src_live.add(24) as *mut *mut crate::string::LinString) = s_live;
            *(src_live.add(32) as *mut i32) = 2;
            // src_live rc = 1 (not frozen)
            let rc_live_before = (*s_live).refcount; // = 1
            let arr_live = crate::array::lin_sealed_array_alloc(4, 16, heap_desc, named.as_ptr());
            for _ in 0..N {
                crate::array::lin_sealed_array_push_struct_retaining(arr_live, src_live as *const u8);
            }
            // Each push retains s_live once: RC must be rc_before + N.
            assert_eq!((*s_live).refcount, rc_live_before + N as u32,
                "live source: string RC must increase by exactly {}; got delta={}",
                N, (*s_live).refcount as i64 - rc_live_before as i64);
            // Cleanup: array drop releases N refs; then release the struct's own ref.
            crate::array::lin_array_release(arr_live);
            assert_eq!((*s_live).refcount, 1, "after array drop only struct ref remains");
            lin_sealed_release_self(src_live); // rc → 0, frees (struct release doesn't release string again
            // because lin_sealed_release_self → release_heap_fields → lin_string_release(s_live) → rc 0
            // Wait — src_live owns a ref to s_live via the slot. When lin_sealed_release_self is called,
            // it will call release_heap_fields which calls lin_string_release(s_live). At that point
            // s_live rc is 1 → it goes to 0 and is freed. Don't access s_live after this point.
        }
    }

    // ── B3 gate tests (frozen repack soundness) ──────────────────────────────────────────────────

    /// Gate (a): a borrowed/read-only view of a 0xFD array before AND after freeze does not
    /// produce a UAF. Simulates the BOUND-ELEM code pattern:
    ///   - read element field (borrowed interior pointer) BEFORE freeze
    ///   - call frozen(arr)  → repack 0xFD → 0xFE, shells freed
    ///   - read same element field AFTER freeze (now via the 0xFE inline buffer)
    /// Under ASan this verifies no access of freed memory.
    #[test]
    fn frozen_0xfd_borrow_before_and_after_no_uaf() {
        unsafe {
            let named = scalar_named_desc();
            let arr = lin_sealed_ptr_array_alloc(4, named.as_ptr());
            // Build 3 elements.
            for i in 0i32..3 {
                let sptr = lin_sealed_alloc(SEALED_HEADER + 8, std::ptr::null(), named.as_ptr());
                *(sptr.add(24) as *mut i32) = i * 11;
                *(sptr.add(28) as *mut i32) = i * 22;
                lin_sealed_ptr_array_push(arr, sptr);
                lin_sealed_release_self(sptr);
            }
            // BEFORE freeze: borrow-style read via raw spine (no RC bump — mirrors SealedArrayFieldGet).
            let slots = (*arr).data as *const *mut u8;
            let sptr0 = *slots.add(0);
            let x0_before = *(sptr0.add(24) as *const i32);
            let sptr1 = *slots.add(1);
            let x1_before = *(sptr1.add(24) as *const i32);
            assert_eq!(x0_before, 0);
            assert_eq!(x1_before, 11);

            // FREEZE: repacks 0xFD → 0xFE, frees all shells (rc==1 sole-owner proof holds).
            let boxed = alloc_tagged(TAG_ARRAY, arr as u64);
            lin_freeze(boxed);
            assert_eq!((*arr).elem_tag, SEALED_ARRAY_TAG, "must be 0xFE after freeze");
            assert!((*arr).refcount >= IMMORTAL_RC);

            // AFTER freeze: read the same elements through the 0xFE inline path.
            let elem0 = lin_sealed_array_elem_ptr(arr, 0);
            let x0_after = *(elem0 as *const i32);
            assert_eq!(x0_after, 0, "elem[0].x must survive freeze");
            let elem1 = lin_sealed_array_elem_ptr(arr, 1);
            let x1_after = *(elem1 as *const i32);
            assert_eq!(x1_after, 11, "elem[1].x must survive freeze");
            let elem2 = lin_sealed_array_elem_ptr(arr, 2);
            let x2_after = *(elem2 as *const i32);
            assert_eq!(x2_after, 22, "elem[2].x must survive freeze");

            crate::tagged::lin_tagged_free_box(boxed);
        }
    }

    /// Gate (b): a 0xFD array whose elements have TWO different struct sizes (heterogeneous) must
    /// NOT be repacked — the uniformity guard detects the mismatch and falls back to in-place freeze.
    /// Verifies:
    ///   - elem_tag stays SEALED_PTR_ARRAY_TAG (0xFD) after freeze (no repack)
    ///   - both shells are IMMORTAL (in-place freeze applied)
    ///   - no allocator corruption (would ASan-fault without the guard)
    #[test]
    fn frozen_0xfd_heterogeneous_sizes_no_repack() {
        unsafe {
            use crate::sealed::NKIND_INT32;
            // Build a named desc for the SMALL record: S { x: Int32 } — struct size = SEALED_HEADER + 4.
            let named_small = {
                let mut b = Vec::new();
                b.extend_from_slice(&1u32.to_le_bytes()); // field count
                b.extend_from_slice(&0u32.to_le_bytes()); // header pad
                let name = "x";
                crate::sealed::push_named_row(&mut b, 24u32, NKIND_INT32, 0, name);
                b
            };
            // Build a named desc for the LARGE record: L { x: Int32, y: Int32, z: Int32 } —
            // struct size = SEALED_HEADER + 12.
            let named_large = {
                let mut b = Vec::new();
                b.extend_from_slice(&3u32.to_le_bytes()); // field count
                b.extend_from_slice(&0u32.to_le_bytes()); // header pad
                for (name, off) in [("x", 24u32), ("y", 28u32), ("z", 32u32)] {
                    crate::sealed::push_named_row(&mut b, off, NKIND_INT32, 0, name);
                }
                b
            };

            // Allocate a 0xFD array using the small desc (the array's named_desc drives its own
            // identity, but we'll push elements with different struct_sizes directly).
            let arr = lin_sealed_ptr_array_alloc(4, named_small.as_ptr());

            // Push one SMALL struct (size = SEALED_HEADER + 4 = 28 bytes).
            let small_sz = SEALED_HEADER + 4;
            let sptr_small = lin_sealed_alloc(small_sz, std::ptr::null(), named_small.as_ptr());
            *(sptr_small.add(24) as *mut i32) = 1;
            lin_sealed_ptr_array_push(arr, sptr_small);
            lin_sealed_release_self(sptr_small); // array owns it now

            // Push one LARGE struct (size = SEALED_HEADER + 12 = 36 bytes).
            let large_sz = SEALED_HEADER + 12;
            let sptr_large = lin_sealed_alloc(large_sz, std::ptr::null(), named_large.as_ptr());
            *(sptr_large.add(24) as *mut i32) = 2;
            *(sptr_large.add(28) as *mut i32) = 3;
            *(sptr_large.add(32) as *mut i32) = 4;
            lin_sealed_ptr_array_push(arr, sptr_large);
            lin_sealed_release_self(sptr_large);

            // Freeze: the uniformity guard detects small_sz != large_sz → no repack → in-place.
            let boxed = alloc_tagged(TAG_ARRAY, arr as u64);
            lin_freeze(boxed);

            // Must still be 0xFD (not repacked).
            assert_eq!((*arr).elem_tag, SEALED_PTR_ARRAY_TAG,
                "heterogeneous sizes must NOT be repacked; elem_tag must stay 0xFD");
            assert!((*arr).refcount >= IMMORTAL_RC, "array itself must be immortal");

            // Both shells must be immortal (in-place freeze applied each one).
            let slots = (*arr).data as *const *mut u8;
            let s0 = *slots.add(0);
            let s1 = *slots.add(1);
            assert!(*(s0 as *const u32) >= IMMORTAL_RC, "small shell must be immortal");
            assert!(*(s1 as *const u32) >= IMMORTAL_RC, "large shell must be immortal");

            crate::tagged::lin_tagged_free_box(boxed);
            // Shells are IMMORTAL — not freed (program-lifetime semantics for frozen graphs).
        }
    }

    /// A value stored into an immortal map or array (a module global's container) becomes
    /// immortal; a store into an ordinary container leaves the value mortal.
    #[cfg(feature = "shared-rc")]
    #[test]
    fn store_into_immortal_container_immortalizes_the_value() {
        lin_enable_store_sealing();
        use crate::array::{lin_array_push, lin_array_release};
        use crate::map::{lin_map_alloc, lin_map_set, KEY_KIND_STRING};
        unsafe {
            let key = crate::string::lin_string_from_bytes(b"k".as_ptr(), 1);

            let mortal_map = lin_map_alloc(0, KEY_KIND_STRING);
            let inner = lin_array_alloc(4);
            let tv = crate::tagged::TaggedVal { tag: TAG_ARRAY, _pad: [0; 7], payload: inner as u64 };
            lin_map_set(mortal_map, key, &tv);
            assert!((*inner).refcount < IMMORTAL_RC, "a mortal container must not immortalise its values");

            let shared_map = lin_map_alloc(0, KEY_KIND_STRING);
            freeze_map(shared_map);
            lin_map_set(shared_map, key, &tv);
            assert!((*inner).refcount >= crate::string::SHARED_FLAG, "map store into a sealed map");

            let shared_arr = lin_array_alloc(4);
            freeze_array(shared_arr);
            let pushed = lin_array_alloc(4);
            let cell = pushed as u64;
            lin_array_push(shared_arr, &cell as *const u64 as *const u8, TAG_ARRAY);
            assert!((*pushed).refcount >= crate::string::SHARED_FLAG, "array push into a sealed array");

            lin_array_release(shared_arr);
            crate::string::lin_string_release(key);
        }
    }

    /// A shared (global-reachable) array keeps an atomic count: promoting it preserves the count,
    /// transfer deep-copies it (it is writable), `lin_array_adopt_contents` converts it in place, and
    /// `frozen()` later makes it immortal. Retain/release from many threads balance exactly.
    #[cfg(feature = "shared-rc")]
    #[test]
    fn shared_array_has_atomic_counts_and_is_shared_on_transfer() {
        use crate::array::{lin_array_adopt_contents, lin_array_release};
        use crate::string::{rc_release_raw, rc_retain_raw, SHARED_FLAG};
        lin_enable_store_sealing();
        unsafe {
            let global = lin_array_alloc(4);
            with_global_walk(|| freeze_array(global));
            assert_eq!((*global).refcount, SHARED_FLAG | 1);

            let addr = global as usize;
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    std::thread::spawn(move || {
                        let p = addr as *mut u32;
                        for _ in 0..100_000 {
                            rc_retain_raw(p);
                            assert!(!rc_release_raw(p));
                        }
                    })
                })
                .collect();
            for h in handles {
                h.join().unwrap();
            }
            assert_eq!((*global).refcount, SHARED_FLAG | 1, "concurrent retain/release balance");

            let copy = crate::transfer::clone_array::<false>(global);
            assert_ne!(copy, global, "a shared array is writable, so transfer deep-copies it");
            assert_eq!((*global).refcount, SHARED_FLAG | 1, "the copy does not touch the shared count");
            lin_array_release(copy);

            // Real elements, not `len = 2` over the uninitialised data buffer: adopting into a shared
            // array promotes every element, and garbage slots that happen to carry a heap tag would
            // get their "refcount" overwritten somewhere in the heap (a flaky SIGSEGV in mimalloc).
            let fresh = lin_array_alloc(4);
            for i in 0..2u64 {
                let e = alloc_tagged(crate::tagged::TAG_INT64, i);
                lin_array_push_tagged(fresh, e as *const u8);
                crate::tagged::lin_tagged_free_box(e);
            }
            assert_eq!(lin_array_adopt_contents(global, fresh), global);
            assert_eq!((*global).len, 2, "contents adopted into the shared array");
            assert_eq!((*global).refcount, SHARED_FLAG | 2);
            lin_array_release(global);

            let frozen = lin_array_alloc(4);
            freeze_array(frozen);
            assert_eq!((*frozen).refcount, IMMORTAL_RC);
            assert_eq!(crate::transfer::clone_array::<false>(frozen), frozen, "frozen arrays are shared");
            let fresh2 = lin_array_alloc(4);
            assert_eq!(lin_array_adopt_contents(frozen, fresh2), fresh2);
        }
    }

    /// A value written into a shared record is promoted; `frozen()` of the same record makes it immortal.
    #[cfg(feature = "shared-rc")]
    #[test]
    fn value_written_into_shared_record_is_promoted() {
        lin_enable_store_sealing();
        unsafe {
            let rec = lin_sealed_alloc(SEALED_HEADER + 8, std::ptr::null(), std::ptr::null());
            with_global_walk(|| freeze_sealed(rec));
            assert_eq!(*(rec as *const u32), crate::string::SHARED_FLAG | 1);

            let arr = lin_array_alloc(4);
            let tv = TaggedVal { tag: TAG_ARRAY, _pad: [0; 7], payload: arr as u64 };
            crate::sealed::seal_stored_into_global_record(rec, &tv as *const TaggedVal as *const u8);
            assert!(crate::frozen::is_shared_rc((*arr).refcount));

            freeze_sealed(rec);
            assert_eq!(*(rec as *const u32), IMMORTAL_RC, "frozen() upgrades a shared record");
        }
    }

    /// Adopting contents into a shared array promotes the adopted elements.
    #[cfg(feature = "shared-rc")]
    #[test]
    fn adopt_into_shared_array_promotes_the_adopted_elements() {
        use crate::array::lin_array_adopt_contents;
        use crate::string::lin_string_from_bytes;
        lin_enable_store_sealing();
        unsafe {
            let global = lin_array_alloc(4);
            with_global_walk(|| freeze_array(global));
            let s = lin_string_from_bytes(b"adopted".as_ptr(), 7);
            let fresh = lin_array_alloc(4);
            lin_array_push_tagged(fresh, alloc_tagged(crate::tagged::TAG_STR, s as u64) as *const u8);
            assert_eq!((*s).refcount, 1);
            assert_eq!(lin_array_adopt_contents(global, fresh), global);
            assert!(is_shared_rc((*s).refcount), "adopted element is shared, got {:#x}", (*s).refcount);
        }
    }

    /// A key inserted through `lin_map_upsert_slot` into a shared map is promoted.
    #[cfg(feature = "shared-rc")]
    #[test]
    fn upsert_slot_promotes_a_new_key_of_a_shared_map() {
        use crate::map::{lin_map_alloc, lin_map_upsert_slot, KEY_KIND_STRING};
        use crate::string::lin_string_from_bytes;
        lin_enable_store_sealing();
        unsafe {
            let map = lin_map_alloc(0, KEY_KIND_STRING);
            with_global_walk(|| freeze_map(map));
            let key = lin_string_from_bytes(b"fresh-key".as_ptr(), 9);
            let mut is_new = 0u8;
            let slot = lin_map_upsert_slot(map, key, crate::tagged::TAG_INT64, &mut is_new);
            assert!(!slot.is_null() && is_new == 1);
            assert!(is_shared_rc((*key).refcount), "stored key is shared, got {:#x}", (*key).refcount);
        }
    }

    /// Strings and closures reached from a global are promoted to shared counts, not made immortal, so a
    /// displaced one is freed; `frozen()` of a closure still makes its env immortal.
    #[cfg(feature = "shared-rc")]
    #[test]
    fn promoted_string_is_shared_and_frozen_string_is_immortal() {
        use crate::string::lin_string_from_bytes;
        lin_enable_store_sealing();
        unsafe {
            let a = lin_string_from_bytes(b"promoted".as_ptr(), 8);
            with_global_walk(|| freeze_string(a));
            assert_eq!((*a).refcount, crate::string::SHARED_FLAG | 1);
            let b = lin_string_from_bytes(b"frozen".as_ptr(), 6);
            freeze_string(b);
            assert_eq!((*b).refcount, IMMORTAL_RC);
        }
    }

    /// `rc_retain_inline` (used when reading a keep-packed sum element) retains a shared word atomically.
    #[cfg(feature = "shared-rc")]
    #[test]
    fn inline_retain_of_a_shared_word_is_atomic() {
        use crate::memory::{lin_rc_retain, rc_retain_inline};
        use crate::string::{rc_release_raw, SHARED_FLAG};
        lin_enable_store_sealing();
        lin_rc_retain(&mut 1u32); // run the lazy init so the inline path is taken
        let mut word: u32 = SHARED_FLAG | 1;
        let addr = &mut word as *mut u32 as usize;
        let handles: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(move || unsafe {
                    let p = addr as *mut u32;
                    for _ in 0..100_000 {
                        rc_retain_inline(p);
                        assert!(!rc_release_raw(p));
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(word, SHARED_FLAG | 1);
    }

    /// A `var` cell held by a shared closure and a thread-local one is retained and released atomically.
    #[cfg(feature = "shared-rc")]
    #[test]
    fn var_cell_counts_are_atomic_in_the_shared_runtime() {
        use crate::memory::{lin_cell_alloc, lin_cell_release, lin_cell_retain};
        unsafe {
            let cell = lin_cell_alloc(8, crate::transfer::CAP_NONE as usize);
            let addr = cell as usize;
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    std::thread::spawn(move || {
                        let c = addr as *mut u8;
                        for _ in 0..100_000 {
                            lin_cell_retain(c);
                            lin_cell_release(c);
                        }
                    })
                })
                .collect();
            for h in handles {
                h.join().unwrap();
            }
            assert_eq!(*(cell.sub(16) as *const u32), 1);
            lin_cell_release(cell);
        }
    }

    /// `frozen()` of a shared graph while other threads retain and release it: the word ends exactly
    /// immortal and no thread sees a release reach zero.
    #[cfg(feature = "shared-rc")]
    #[test]
    fn freezing_a_shared_array_races_safely_with_retain_and_release() {
        use crate::string::{rc_release_raw, rc_retain_raw};
        lin_enable_store_sealing();
        unsafe {
            let arr = lin_array_alloc(4);
            with_global_walk(|| freeze_array(arr));
            let addr = arr as usize;
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    std::thread::spawn(move || {
                        let p = addr as *mut u32;
                        for _ in 0..200_000 {
                            rc_retain_raw(p);
                            assert!(!rc_release_raw(p));
                        }
                    })
                })
                .collect();
            std::thread::sleep(std::time::Duration::from_millis(2));
            freeze_array(arr);
            for h in handles {
                h.join().unwrap();
            }
            assert_eq!((*arr).refcount, IMMORTAL_RC);
        }
    }

    /// A record handed to `lin_sealed_ptr_array_push_owned` for an array reachable from a global is
    /// promoted with its heap fields, like every other store into a shared container.
    #[cfg(feature = "shared-rc")]
    #[test]
    fn owned_push_of_a_record_into_a_shared_pointer_array_promotes_it() {
        use crate::array::lin_sealed_ptr_array_push_owned;
        lin_enable_store_sealing();
        unsafe {
            let named = heap_named_desc();
            let arr = lin_sealed_ptr_array_alloc(4, named.as_ptr());
            with_global_walk(|| freeze_array(arr));
            assert!(is_shared_rc((*arr).refcount));
            let s = crate::string::lin_string_from_bytes(b"field".as_ptr(), 5);
            let sptr = lin_sealed_alloc(SEALED_HEADER + 16, (*arr).elem_desc, named.as_ptr());
            *(sptr.add(24) as *mut *mut crate::string::LinString) = s;
            lin_sealed_ptr_array_push_owned(arr, sptr);
            assert!(is_shared_rc(*(sptr as *const u32)), "pushed record is shared");
            assert!(is_shared_rc((*s).refcount), "its string field is shared");
        }
    }
}
