//! Sealed-record runtime support (sealed-records design, Stages 1–2).
//!
//! A *sealed record* is a named record type (`type T = { ... }`) whose fields are ALL either
//! unboxed scalars (Int8/16/32/64, UInt8/16/32/64, Float32/64, Bool) — Stage 1 — and/or a small
//! set of HEAP-pointer field kinds (String, Array, nested sealed record) — Stage 2. Such a value
//! is laid out by codegen as a packed heap struct:
//!
//! ```text
//! [ u32 refcount | u32 size | u64 desc_ptr | field 0 | field 1 | ... ]
//! ```
//!
//! The 16-byte header keeps i64/f64/ptr fields naturally aligned. Layout invariants:
//!   - offset 0:  u32 refcount — so the existing `lin_rc_retain` (which bumps the u32 at offset 0)
//!     works UNCHANGED on a sealed struct.
//!   - offset 4:  u32 size — total byte size, so the struct can be freed WITHOUT the caller passing
//!     the size (`lin_sealed_release_self`), needed by the closure-capture-release walk and the
//!     thread-transfer release, which only have a one-byte kind per capture.
//!   - offset 8:  u64 desc_ptr — pointer to a static, codegen-emitted FIELD DESCRIPTOR (see below),
//!     or NULL when the record has no heap fields (a Stage-1 scalar-only record). The descriptor
//!     reaching EVERY drop site through the header is the entire soundness mechanism for Stage 2:
//!     release/capture-release/transfer all read it from the struct without needing the static
//!     type.
//!   - offset 16: field payload begins. Scalar fields store the scalar; HEAP fields store an
//!     owned (+1) POINTER (a `*LinString` / `*LinArray` / `*sealed-struct`), exactly like a boxed
//!     object's heap payload.
//!
//! ## Field descriptor (`SealedDesc`)
//! A static read-only blob emitted once per sealed type by codegen (mirrors the closure capture
//! descriptor and the fromJson schema descriptor). Layout:
//!
//! ```text
//! [ u32 count | { u32 byte_offset, u32 kind } * count ]
//! ```
//!
//! It lists ONLY the HEAP fields (scalars need no per-field RC, so they are omitted). `kind` is one
//! of the `KIND_*` constants below. A scalar-only record's descriptor pointer is NULL (count == 0).
//!
//! ## Per-field RC contract (the Stage-2 obligation)
//!   - Construct: each heap field is retained exactly once (the struct owns a +1 reference). Codegen
//!     emits the retain (mirrors the boxed-object inline construction `lin_rc_retain` per heap field).
//!   - Projection-copy: the fresh sealed struct retains its copied heap fields; the source is
//!     untouched (it keeps its own ownership). Codegen emits the retain.
//!   - Drop at rc==0: `lin_sealed_release` walks the descriptor and releases each heap field FIRST
//!     (by kind), THEN frees the struct. Nested sealed fields recurse, releasing THEIR heap fields.
//!   - Thread transfer: `clone_sealed` (in transfer.rs) deep-copies each heap field per the
//!     descriptor (share-nothing); release frees them via the same descriptor walk.

use std::alloc::{alloc, alloc_zeroed, dealloc, Layout};
use std::collections::HashMap;
use std::sync::Mutex;

// One heap descriptor is built per distinct sealed type, memoised keyed on the named-desc pointer.
//
// The named-desc pointer alone is NOT a sound key: it is only stable+unique for compiler-emitted
// static globals. Any caller passing an ephemeral buffer (unit tests build descriptors on the heap;
// a future dynamic-descriptor feature would too) can present a REUSED address for a DIFFERENT record
// shape after the original buffer is freed. Returning the prior shape's heap descriptor then makes a
// scalar field look like a heap field, so a scalar `(x,y)` pair gets dereferenced as a `LinString*`
// (a tagged immediate → "misaligned pointer" / UAF under ASan). The heap descriptor is a pure
// function of the named-desc CONTENT, so we store the content bytes alongside each entry and verify
// them on lookup; a content mismatch rebuilds instead of returning the stale descriptor.
static HEAP_DESC_MEMO: Mutex<Option<HashMap<usize, (Vec<u8>, usize)>>> = Mutex::new(None);

/// Header size in bytes: `u32 refcount` + `u32 size` + `u64 heap_desc_ptr` + `u64 named_desc_ptr`.
/// Field payload begins at offset 24. Kept in lockstep with `Codegen::SEALED_HEADER`.
/// Stage 6a: extended from 16 to 24 bytes to carry BOTH the heap descriptor (at offset 8, for
/// RC/drop/transfer field walks) AND the named descriptor (at offset 16, for dynamic field access
/// by name — used by TAG_RECORD/lin_record_get_field). The named descriptor is the same static
/// global emitted by `Codegen::sealed_named_descriptor`; storing its pointer in the header makes
/// it recoverable from any sealed struct pointer without a side table.
pub const SEALED_HEADER: usize = 24;
/// The refcount codegen gives a record on the stack: immortal, so retain and release leave it alone.
const STACK_RECORD_RC: u32 = crate::string::IMMORTAL_RC + 1;
const _: () = assert!(crate::string::IMMORTAL_RC < STACK_RECORD_RC && STACK_RECORD_RC < crate::string::SHARED_FLAG);

/// The allocation of a record whose size word is `size`.
#[inline]
pub(crate) unsafe fn record_layout(size: usize) -> Layout {
    let size = size & !(HEADER_FLAGS as usize);
    Layout::from_size_align_unchecked(size.max(SEALED_HEADER), 8)
}

/// Set in the header's size word of a copy that must not be written.
pub const READ_ONLY_BIT: u32 = 1 << 31;
/// Set in the header's size word of parsed data whose reads as a union value are read-only copies.
pub const UNION_COPIES_BIT: u32 = 1 << 30;
/// Set with `READ_ONLY_BIT` on a copy made for a call through a function value, whose fault names the
/// fields lost (`view.rs`).
pub const CALL_COPY_BIT: u32 = 1 << 29;
/// Set with `READ_ONLY_BIT` on every record and sum node `frozen()` has sealed.
pub const FROZEN_BIT: u32 = 1 << 28;
pub const HEADER_FLAGS: u32 = READ_ONLY_BIT | UNION_COPIES_BIT | CALL_COPY_BIT | FROZEN_BIT;

#[inline]
pub(crate) unsafe fn header_flags(ptr: *const u8) -> u32 {
    *((ptr as *const u32).add(1)) & HEADER_FLAGS
}

#[inline]
pub(crate) unsafe fn header_size(ptr: *const u8) -> usize {
    (*((ptr as *const u32).add(1)) & !HEADER_FLAGS) as usize
}

// Field-descriptor kind codes. MUST stay in lockstep with `Codegen::sealed_field_kind`.
/// A scalar field — NEVER appears in a descriptor (scalars need no per-field RC). Reserved.
pub const KIND_SCALAR: u32 = 0;
/// `*LinString` heap field → `lin_string_release` on drop, deep-copied on transfer.
pub const KIND_STRING: u32 = 1;
/// `*LinArray` heap field → `lin_array_release` on drop, deep-copied on transfer.
pub const KIND_ARRAY: u32 = 2;
/// Nested sealed-record `*struct` heap field → `lin_sealed_release_self` on drop (which recurses
/// via the nested struct's OWN descriptor), deep-copied on transfer via `clone_sealed`.
pub const KIND_SEALED: u32 = 3;
/// `*LinMap` (a `{ String: T }` index-signature map) heap field → `lin_map_release` on drop,
/// deep-copied on transfer via `clone_map`. A Map field lives inline in the packed struct as an
/// owned (+1) `*LinMap` pointer slot, exactly like a String/Array heap field.
///
/// NOTE on the numeric value: this collides with `sumnode::KIND_SUMNODE = 4`, but the two live in
/// SEPARATE descriptor namespaces — a SEALED-record field descriptor (walked by `sealed::release_field`)
/// never carries `KIND_SUMNODE`, and a SUM-NODE variant descriptor (walked by `sumnode::release_field`)
/// never carries `KIND_MAP` (a sum-node variant cannot have a Map field today). A Map field nested
/// inside a sealed record reached from a sum node is released through THAT sealed record's own
/// descriptor via `sealed::release_field`, so the value `4` is always interpreted in the right walk.
pub const KIND_MAP: u32 = 4;
/// Unboxed sum-type (`*SumNode`) field stored in a sealed record. Runtime value is an owned `*SumNode`
/// pointer. Drop → `lin_sumnode_release_self`. Transfer → `clone_sumnode`. Freeze → `lin_sumnode_freeze`.
/// Materialize (NKIND_SUMNODE path) → `lin_sumnode_materialize` → TAG_MAP.
pub const KIND_SUMNODE_FIELD: u32 = 5;
/// A TAGGED field (stage 7 / D2): a 16-byte INLINE `TaggedVal { tag, pad, payload }` slot, NOT a
/// pointer. The descriptor offset is the slot's start; the heap payload (if the tag has one) is
/// released / retained / frozen / transferred BY TAG. A zeroed slot is `TAG_NULL` (a valid Null).
pub const KIND_TAGGED: u32 = 6;

/// A pointer slot's kind in a SEALED descriptor (the decoded `KIND_STRING..KIND_SUMNODE_FIELD`).
/// Every walker (release, retain, freeze, transfer) matches on this EXHAUSTIVELY, so a new kind is a
/// compile error in each of them instead of a silently ignored `_ => {}`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PtrKind {
    Str,
    Array,
    Sealed,
    Map,
    SumNode,
}

/// One decoded descriptor entry: the address of the field slot and what it holds.
#[derive(Clone, Copy)]
pub enum Slot {
    /// An 8-byte owned pointer slot (possibly null).
    Ptr(PtrKind, *mut *mut u8),
    /// A 16-byte inline `TaggedVal` (its payload is owned BY TAG).
    Tagged(*mut crate::tagged::TaggedVal),
}

/// Decode a descriptor `kind` code. `None` = `KIND_SCALAR` / unknown: never recorded in a descriptor,
/// defensively skipped by every walk.
#[inline]
pub fn decode_kind(kind: u32, slot: *mut u8) -> Option<Slot> {
    Some(match kind {
        KIND_STRING => Slot::Ptr(PtrKind::Str, slot as *mut *mut u8),
        KIND_ARRAY => Slot::Ptr(PtrKind::Array, slot as *mut *mut u8),
        KIND_SEALED => Slot::Ptr(PtrKind::Sealed, slot as *mut *mut u8),
        KIND_MAP => Slot::Ptr(PtrKind::Map, slot as *mut *mut u8),
        KIND_SUMNODE_FIELD => Slot::Ptr(PtrKind::SumNode, slot as *mut *mut u8),
        KIND_TAGGED => Slot::Tagged(slot as *mut crate::tagged::TaggedVal),
        _ => return None,
    })
}

/// THE descriptor walk. `desc` is `{ u32 count, { u32 offset, u32 kind } * count }` (null = no heap
/// fields); each entry's STRUCT-relative `offset` is rebased by `rebase` (0 for a standalone struct,
/// `SEALED_HEADER` for a header-less array element payload) and added to `base`. Calls `f` once per
/// heap slot, in descriptor order. Every walker over a record's heap fields goes through here, so the
/// descriptor format and the tagged-vs-pointer split are decoded in exactly one place.
#[inline]
pub unsafe fn for_each_slot(base: *mut u8, desc: *const u8, rebase: usize, mut f: impl FnMut(Slot)) {
    if base.is_null() || desc.is_null() {
        return;
    }
    let count = *(desc as *const u32);
    let entries = desc.add(4);
    for i in 0..count as usize {
        let ent = entries.add(i * 8);
        let offset = *(ent as *const u32) as usize;
        let kind = *((ent.add(4)) as *const u32);
        if let Some(slot) = decode_kind(kind, base.add(offset - rebase)) {
            f(slot);
        }
    }
}

/// A decoded NAMED-descriptor field kind (`NKIND_*`): every scalar width plus the pointer kinds and the
/// tagged slot. Every named-descriptor walker (pack a slot from a box, box a slot, read a scalar or a
/// pointer by name, check a runtime-key write) matches on this EXHAUSTIVELY, so a new slot kind is a
/// compile error in each instead of a silently ignored `_ =>`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NKind {
    Int32, Int64, UInt64, Float64, Float32, Bool, Str, Array, Sealed, Map, SumNode,
    UInt32, UInt16, UInt8, Int16, Int8, Tagged,
}

impl NKind {
    /// `None` = an unknown code (a corrupt descriptor); callers keep their old defensive fallback.
    #[inline]
    pub fn from_u32(k: u32) -> Option<NKind> {
        Some(match k {
            NKIND_INT32 => NKind::Int32,
            NKIND_INT64 => NKind::Int64,
            NKIND_UINT64 => NKind::UInt64,
            NKIND_FLOAT64 => NKind::Float64,
            NKIND_FLOAT32 => NKind::Float32,
            NKIND_BOOL => NKind::Bool,
            NKIND_STRING => NKind::Str,
            NKIND_ARRAY => NKind::Array,
            NKIND_SEALED => NKind::Sealed,
            NKIND_MAP => NKind::Map,
            NKIND_SUMNODE => NKind::SumNode,
            NKIND_UINT32 => NKind::UInt32,
            NKIND_UINT16 => NKind::UInt16,
            NKIND_UINT8 => NKind::UInt8,
            NKIND_INT16 => NKind::Int16,
            NKIND_INT8 => NKind::Int8,
            NKIND_TAGGED => NKind::Tagged,
            _ => return None,
        })
    }
}

/// Read the HEAP descriptor pointer from a sealed struct's header (offset 8). Null = no heap fields.
#[inline]
unsafe fn desc_of(ptr: *const u8) -> *const u8 {
    *((ptr.add(8)) as *const *const u8)
}

/// Allocate a sealed-record struct of `size` total bytes (header + packed fields), zero-initialised,
/// with refcount 1, the byte `size` at offset 4, the heap-field descriptor `heap_desc` at offset 8,
/// and the named-field descriptor `named_desc` at offset 16. Either descriptor may be NULL.
/// `size` is computed by codegen as `SEALED_HEADER + payload`. Aborts on allocation failure.
/// Always 8-aligned. Heap field slots start NULL (a valid, releasable state) until stored.
///
/// Stage 6a: extended to store BOTH descriptors in the header. The heap descriptor (offset 8) is
/// used by drop/transfer; the named descriptor (offset 16) is used by lin_record_get_field for
/// dynamic key lookup on a TAG_RECORD value.
#[no_mangle]
pub extern "C" fn lin_sealed_alloc(size: usize, heap_desc: *const u8, named_desc: *const u8) -> *mut u8 {
    let size = size.max(SEALED_HEADER);
    unsafe {
        let layout = Layout::from_size_align_unchecked(size, 8);
        // Zeroed so any unwritten padding/field/payload bytes (incl. heap-field ptr slots that codegen
        // has not yet stored) are deterministic NULL; the allocator zeroes small blocks inline and skips
        // fresh pages, which beats a separate out-of-line memset call.
        let ptr = crate::alloc_object_zeroed(layout);
        if ptr.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        let words = ptr as *mut u32;
        *words = 1; // refcount @ 0
        *words.add(1) = size as u32; // size @ 4
        *((ptr.add(8)) as *mut *const u8) = heap_desc; // heap_desc @ 8
        *((ptr.add(16)) as *mut *const u8) = named_desc; // named_desc @ 16
        ptr
    }
}

/// The +1 a function hands back for a record it may have built on its own stack: a heap copy of a
/// stack record (refcount [`STACK_RECORD_RC`]), otherwise the same record, retained.
///
/// # Safety
/// `ptr` is a sealed record whose fields are all scalars.
#[no_mangle]
pub unsafe extern "C" fn lin_sealed_return(ptr: *mut u8) -> *mut u8 {
    if *(ptr as *const u32) != STACK_RECORD_RC {
        crate::memory::lin_rc_retain(ptr as *mut u32);
        return ptr;
    }
    let size = *(ptr as *const u32).add(1) as usize;
    let copy = lin_obj_alloc(size);
    std::ptr::copy_nonoverlapping(ptr, copy, size);
    *(copy as *mut u32) = 1;
    copy
}

/// Raw UNINITIALISED, 8-aligned block for a sealed record or sum node: the caller initialises every
/// byte inline (header, fields, and zero for anything not stored). Same allocator as
/// `lin_sealed_alloc`, so the block is freed by `lin_sealed_free` / `lin_sumnode_free` (an LLVM
/// allocation family: a block whose only uses are stores and that free is deleted). Debug builds
/// fill the block with 0xA5 so a read of an unwritten slot yields a wild pointer immediately.
/// Aborts on allocation failure.
#[no_mangle]
pub extern "C" fn lin_obj_alloc(size: usize) -> *mut u8 {
    unsafe {
        let layout = record_layout(size);
        let ptr = crate::alloc_object(layout);
        if ptr.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        #[cfg(debug_assertions)]
        std::ptr::write_bytes(ptr, poison_byte(), layout.size());
        ptr
    }
}

/// The debug fill byte of `lin_obj_alloc`: 0xA5 (a wild pointer when read as one), or the byte in
/// `LIN_POISON_BYTE` so a test can make unwritten memory look like a live tagged value.
#[cfg(debug_assertions)]
fn poison_byte() -> u8 {
    static BYTE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *BYTE.get_or_init(|| match std::env::var_os("LIN_POISON_BYTE") {
        Some(v) => v.as_encoded_bytes().iter().filter(|b| b.is_ascii_digit()).fold(0u32, |n, b| n * 10 + (*b - b'0') as u32) as u8,
        None => 0xA5,
    })
}

/// Release one owned pointer slot's payload. A NULL payload is a no-op (an unwritten/cleared slot).
#[inline(always)]
unsafe fn release_ptr_slot(kind: PtrKind, payload: *mut u8) {
    if payload.is_null() {
        return;
    }
    match kind {
        PtrKind::Str => crate::string::lin_string_release(payload as *mut crate::string::LinString),
        PtrKind::Array => crate::array::lin_array_release(payload as *mut crate::array::LinArray),
        PtrKind::Sealed => lin_sealed_release_self(payload),
        PtrKind::Map => crate::map::lin_map_release(payload as *mut crate::map::LinMap),
        PtrKind::SumNode => crate::sumnode::lin_sumnode_release_self(payload),
    }
}

/// Walk a sealed struct's field descriptor and release every heap field. Called by
/// `lin_sealed_release` exactly once, when the refcount reaches zero, BEFORE freeing the block.
/// No-op when the descriptor pointer is NULL (a scalar-only record).
///
/// A nested sealed child (`KIND_SEALED`, e.g. a recursive `T | Null` record's child) is handed to
/// `on_child` (an owned reference): the shallow path recurses (`release_rec`, bounded by
/// `MAX_DROP_DEPTH`), the deep path pushes it on a `DropStack` (`drop_pending`), so a deep chain of
/// records drops in bounded native stack.
#[inline]
pub(crate) unsafe fn release_heap_fields(ptr: *mut u8, mut on_child: impl FnMut(crate::sumnode::DropChild)) {
    for_each_slot(ptr, desc_of(ptr), 0, |slot| match slot {
        Slot::Tagged(tv) => crate::tagged::release_tagged_payload_pub(&*tv),
        Slot::Ptr(PtrKind::Sealed, p) if !(*p).is_null() => on_child(crate::sumnode::DropChild::Sealed(*p)),
        Slot::Ptr(PtrKind::SumNode, p) if !(*p).is_null() => on_child(crate::sumnode::DropChild::Sum(*p)),
        Slot::Ptr(kind, p) => release_ptr_slot(kind, *p),
    });
}

/// Shallow path of a sealed drop: the block's rc just reached zero. Release its heap fields,
/// recursing into nested sealed children up to `MAX_DROP_DEPTH` (no work-stack), then free it.
/// A child at the bound is finished by the cold iterative `release_deep`.
#[inline(never)]
unsafe fn drop_rec(ptr: *mut u8, size: usize, depth: u32) {
    release_heap_fields(ptr, |child| match child {
        crate::sumnode::DropChild::Sum(c) => crate::sumnode::lin_sumnode_release_depth(c, depth + 1),
        crate::sumnode::DropChild::Sealed(c) => {
            if crate::memory::RC_COUNT_ENABLED.load(std::sync::atomic::Ordering::Relaxed) {
                crate::memory::SEALED_RELEASE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            let rc = c as *mut u32;
            crate::string::rc_release_zero_safe_then!(rc, {
                let csize = *((c as *const u32).add(1)) as usize;
                if depth < crate::sumnode::MAX_DROP_DEPTH {
                    drop_rec(c, csize, depth + 1);
                } else {
                    release_deep(c, csize);
                }
            });
        }
    });
    let layout = record_layout(size);
    dealloc(ptr, layout);
}

/// Deep path: drop a block whose rc just reached zero, and its whole subtree, iteratively.
#[cold]
#[inline(never)]
unsafe fn release_deep(ptr: *mut u8, size: usize) {
    let mut pending = crate::sumnode::DropStack::new();
    release_heap_fields(ptr, |c| pending.push(c));
    let layout = record_layout(size);
    dealloc(ptr, layout);
    crate::sumnode::drain_pending(&mut pending);
}

/// Release a sealed-record struct: decrement its refcount and, on reaching zero, release each heap
/// field (per the descriptor) THEN free the allocation. `size` is the same total byte size passed to
/// `lin_sealed_alloc` (codegen knows it statically per type). Null- and (degenerate)
/// zero-refcount-safe. For a scalar-only record the descriptor is NULL and this is just a refcount
/// decrement + free, identical to Stage 1.
#[no_mangle]
pub unsafe extern "C" fn lin_sealed_release(ptr: *mut u8, size: usize) {
    if crate::memory::RC_COUNT_ENABLED.load(std::sync::atomic::Ordering::Relaxed) {
        if !ptr.is_null() { crate::memory::SEALED_RELEASE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }
    }
    if ptr.is_null() {
        return;
    }
    let rc = ptr as *mut u32;
    if *rc == 0 {
        return;
    }
    // Immortal / stack-allocated sealed records (sealed-records Stage 4) carry a saturated refcount
    // (>= IMMORTAL_RC). They live on the stack (an entry-block alloca reused across a TCO loop) and
    // are NEVER heap-freed — a `dealloc` of a stack pointer is memory corruption. Mirror of the
    // sentinel guard in `lin_rc_retain` / `lin_string_release`: an immortal record is inert to RC,
    // so any Retain/Release the codegen owning model emits on it (RC suppression should remove these
    // in the hot path, but this is defense-in-depth) is a safe no-op. The escape analysis (lin-ir
    // `escape.rs`) is what guarantees such a value never outlives its frame.
    crate::string::rc_release_zero_safe_then!(rc, {
        drop_rec(ptr, size, 0);
    });
}

/// Walk a field descriptor over an element PAYLOAD (header-less: a sealed-record array element,
/// which stores only the packed fields, no 16-byte header) and release each heap field. The
/// descriptor records STRUCT-relative offsets (from the standalone struct base, including the
/// header), so each is rebased to the payload by subtracting `SEALED_HEADER`. NULL descriptor (a
/// scalar-only record) → no heap fields → no-op. Used on sealed-record array drop (Stage 3b).
#[inline]
unsafe fn release_payload_fields(payload: *mut u8, desc: *const u8) {
    for_each_slot(payload, desc, SEALED_HEADER, |slot| match slot {
        Slot::Tagged(tv) => crate::tagged::release_tagged_payload_pub(&*tv),
        Slot::Ptr(kind, p) => release_ptr_slot(kind, *p),
    });
}

/// Public wrapper: release the heap fields of one element payload (for the overwrite-old path in
/// `lin_sealed_array_set`). NULL desc → no-op.
#[no_mangle]
pub unsafe extern "C" fn release_payload_fields_pub(payload: *mut u8, desc: *const u8) {
    release_payload_fields(payload, desc);
}

/// Release every heap field of every element of a sealed-record array on array drop. `data` is the
/// element buffer, `len` the element count, `stride` the per-element byte size, `desc` the field
/// descriptor (NULL for a scalar-only record → no-op). Called by `lin_array_release` for the
/// `SEALED_ARRAY_TAG` case BEFORE the buffer is freed.
pub unsafe fn release_sealed_array_elems(data: *mut u8, len: u64, stride: u64, desc: *const u8) {
    if data.is_null() || desc.is_null() {
        return; // scalar-only record (or empty): nothing per-field to release.
    }
    for i in 0..len {
        let payload = data.add((i * stride) as usize);
        release_payload_fields(payload, desc);
    }
}

/// Retain each heap field of a sealed-record array element PAYLOAD per the descriptor. Used by the
/// BORROWED-source push (`lin_sealed_array_push_struct_retaining`): the array slot becomes an
/// independent +1 owner of each heap field while the source struct keeps its own. NULL descriptor
/// (scalar-only) → no-op.
#[no_mangle]
pub unsafe extern "C" fn retain_sealed_payload_fields(payload: *mut u8, desc: *const u8) {
    for_each_slot(payload, desc, SEALED_HEADER, |slot| match slot {
        Slot::Tagged(tv) => crate::tagged::retain_tagged_payload_pub(&*tv),
        // Every pointer kind (String/Array/Map/nested record/SumNode) carries a u32 refcount at
        // offset 0, so the uniform retain (bump the u32) is correct for each.
        Slot::Ptr(PtrKind::Str | PtrKind::Array | PtrKind::Sealed | PtrKind::Map | PtrKind::SumNode, p) => {
            if !(*p).is_null() {
                crate::memory::lin_rc_retain(*p as *mut u32);
            }
        }
    });
}

/// Cold path for the inline sealed-release: walks heap fields and frees the allocation. Called
/// ONLY after the inline LLVM code has already decremented the refcount to exactly zero. The IMMORTAL
/// guard and the null/zero-rc guards all fire in the inline path BEFORE the decrement, so this
/// cold path is only reached for live heap allocations with no immortal flag. NOT null-safe.
#[no_mangle]
pub unsafe extern "C" fn lin_sealed_drop_at_zero(ptr: *mut u8, size: usize) {
    drop_rec(ptr, size, 0);
}

/// Out-of-line half of an inline sealed-record release for a count at or above `SHARED_FLAG`.
#[cfg(feature = "shared-rc")]
#[no_mangle]
pub unsafe extern "C" fn lin_sealed_shared_release(ptr: *mut u8, depth: u32) {
    lin_sealed_release_depth(ptr, depth)
}

/// Release one reference to a sealed record that sits at drop depth `depth` inside a generated drop
/// walk, continuing the depth count so a chain alternating records and sum nodes stays bounded.
#[no_mangle]
pub unsafe extern "C" fn lin_sealed_release_depth(ptr: *mut u8, depth: u32) {
    if ptr.is_null() {
        return;
    }
    if crate::memory::RC_COUNT_ENABLED.load(std::sync::atomic::Ordering::Relaxed) {
        crate::memory::SEALED_RELEASE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let rc = ptr as *mut u32;
    crate::string::rc_release_zero_safe_then!(rc, {
        let size = header_size(ptr);
        if depth <= crate::sumnode::MAX_DROP_DEPTH {
            drop_rec(ptr, size, depth);
        } else {
            release_deep(ptr, size);
        }
    });
}

/// `lin_sealed_drop_at_zero` for a block found at drop `depth` inside a generated drop walk: the
/// walk continues at that depth and hands over to the iterative path past `MAX_DROP_DEPTH`.
#[no_mangle]
pub unsafe extern "C" fn lin_sealed_drop_at_zero_depth(ptr: *mut u8, size: usize, depth: u32) {
    if depth <= crate::sumnode::MAX_DROP_DEPTH {
        drop_rec(ptr, size, depth);
    } else {
        release_deep(ptr, size);
    }
}

/// Free a sealed block whose rc is already zero and whose heap fields are already released
/// (generated per-type drop functions; the all-scalar at-zero path).
#[no_mangle]
pub unsafe extern "C" fn lin_sealed_free(ptr: *mut u8, size: usize) {
    let layout = record_layout(size);
    dealloc(ptr, layout);
}

/// Finish, iteratively, a nested sealed child whose rc just reached zero. Called by generated drop
/// functions once they reach `MAX_DROP_DEPTH`, so a deep chain drops in bounded native stack.
#[no_mangle]
pub unsafe extern "C" fn lin_sealed_release_deep(ptr: *mut u8) {
    let size = header_size(ptr);
    release_deep(ptr, size);
}

/// Release the payload of one inline `TaggedVal` slot (the slot itself is part of its record).
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_slot_release(slot: *mut u8) {
    crate::tagged::release_tagged_payload_pub(&*(slot as *const crate::tagged::TaggedVal));
}

/// Release a sealed-record struct, reading its byte `size` from the header (offset 4) instead of
/// taking it as an argument. Used where the caller does NOT have the size available — the
/// closure-capture-release walk (`release_captures`) and the thread-transfer release
/// (`release_env_copy`), which have only a one-byte kind per capture, AND the descriptor walk for a
/// nested sealed field (which knows neither the size nor the type). Equivalent to
/// `lin_sealed_release(ptr, *(u32*)(ptr+4))`. Null/zero-rc-safe.
#[no_mangle]
pub unsafe extern "C" fn lin_sealed_release_self(ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    let size = header_size(ptr);
    lin_sealed_release(ptr, size);
}

// ── Named full-field descriptor + materialize-on-read (PERFORMANCE.md § Representation is determined by the type) ───────────
//
// The heap-only `SealedDesc` above lists only HEAP fields by (offset, kind) — enough for the RC
// drop/retain walks, but NAMELESS and missing scalars. To present a packed HEADER-LESS sealed-record
// element as a keyed `AnyVal` `LinObject` (the boxed reader path — `lin_array_get_tagged` over a 0xFE
// array, or any generic boxed `for`), we need EVERY field's NAME, byte offset and kind. That is the
// NAMED full-field descriptor: a SEPARATE static blob emitted once per sealed type by codegen
// (`Codegen::sealed_named_descriptor`), reached at runtime via `LinArray::elem_named_desc`. The
// heap-only descriptor is left BYTE-IDENTICAL so the existing release/retain walks never regress.
//
// ```text
// NamedDesc  = [ u32 field_count | NamedField * field_count ]   (little-endian, byte-addressed)
// NamedField = [ u32 byte_offset | u32 nkind | u64 nested_named_desc_ptr |
//                LinString{ u32 rc=IMMORTAL | u32 len | u64 hash | name_bytes(len) } | pad-to-8 ]
//                                                                (variable length; walked, not strided)
// ```
//
// `byte_offset` is STRUCT-relative (from the standalone struct base, including the 16-byte header),
// matching the heap-only descriptor; the element payload is header-less so it is rebased by
// subtracting `SEALED_HEADER`. `nested_named_desc_ptr` is non-NULL only for `NKIND_SEALED` (it points
// at the nested record's own NamedDesc, so materialize recurses). `nkind` is one of the `NKIND_*`
// codes below — they cover SCALARS too (unlike the heap-only `KIND_*`), and their boxing matches
// `Codegen::type_tag` / `box_value` exactly (UInt8/16/32 → INT64-positive; Float32 → FLOAT64).

/// Named-descriptor field kinds — re-exported from `lin_common::tags` (the single source of truth).
/// Both the runtime and codegen reference `lin_common::tags::NKIND_*` directly; these re-exports
/// keep existing call-sites in this file working without qualification changes.
pub use lin_common::tags::{
    NKIND_INT32, NKIND_INT64, NKIND_UINT64, NKIND_FLOAT64, NKIND_FLOAT32, NKIND_BOOL,
    NKIND_STRING, NKIND_ARRAY, NKIND_SEALED, NKIND_MAP, NKIND_SUMNODE,
    NKIND_UINT32, NKIND_UINT16, NKIND_UINT8, NKIND_INT16, NKIND_INT8, NKIND_TAGGED,
};

/// Read a NamedField row at byte offset `cur` in the blob. Returns the parsed fields and the offset
/// of the NEXT row (so the caller can walk to the next field).
///
/// Layout per row (matches `Codegen::sealed_named_descriptor`):
///   [ u32 offset | u32 nkind | u64 nested_ptr | LinString{ u32 rc | u32 len | u64 hash | name_bytes } | pad-to-8 ]
/// The name is an immortal, hash-precomputed `LinString` embedded in the row at `cur + 16`, usable
/// directly as a map key (see [`field_name_key`]).
/// Each row is padded to a multiple of 8 bytes (and the blob header is an 8-byte `[u32 count | u32
/// pad]`) so that every `nested_ptr` lands on an 8-byte boundary — macOS ld64 rejects misaligned
/// pointer relocations. Hence the returned next-offset is rounded UP to the next multiple of 8.
#[inline]
pub(crate) unsafe fn read_named_field(base: *const u8, cur: usize) -> (u32, u32, *const u8, &'static str, usize) {
    #[cfg(test)]
    ROWS_READ.with(|n| n.set(n.get() + 1));
    let offset = (base.add(cur) as *const u32).read_unaligned();
    let flags = lin_common::tags::NKIND_NOT_NULL | lin_common::tags::NKIND_PLAIN_NAME;
    let nkind = (base.add(cur + 4) as *const u32).read_unaligned() & !flags;
    let nested = (base.add(cur + 8) as *const usize).read_unaligned() as *const u8;
    let name_len = (base.add(cur + 20) as *const u32).read_unaligned() as usize;
    let name_off = cur + 32;
    let name = std::str::from_utf8_unchecked(std::slice::from_raw_parts(base.add(name_off), name_len));
    let next = (name_off + name_len + 7) & !7; // round the row stride up to a multiple of 8
    (offset, nkind, nested, name, next)
}

#[cfg(test)]
thread_local! {
    /// Descriptor rows this thread has read: what a lookup costs, independent of the clock.
    static ROWS_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether the type of the field `key` of a record laid out as `desc` has no `null`.
pub(crate) unsafe fn row_refuses_null(desc: *const u8, key: &[u8]) -> bool {
    let count = (desc as *const u32).read_unaligned();
    let mut cur = 8usize;
    (0..count).any(|_| {
        let word = (desc.add(cur + 4) as *const u32).read_unaligned();
        let (_, _, _, name, next) = read_named_field(desc, cur);
        cur = next;
        word & lin_common::tags::NKIND_NOT_NULL != 0 && name.as_bytes() == key
    })
}

/// Whether the row holding `name` says it needs no JSON escape. `name` MUST be a name slice handed
/// out by [`read_named_field`] / [`record_walk_fields`].
#[inline]
pub(crate) unsafe fn field_name_is_plain(name: &[u8]) -> bool {
    // The kind word is 28 bytes before the name: kind, nested pointer and the string's header.
    (name.as_ptr().sub(28) as *const u32).read_unaligned() & lin_common::tags::NKIND_PLAIN_NAME != 0
}

/// The immortal `LinString` embedded in the descriptor row whose name bytes are `name`. `name` MUST
/// be a name slice handed out by [`read_named_field`] / [`record_walk_fields`] (it is the tail of the
/// row's `LinString`); retaining or releasing the result is a no-op.
#[inline]
pub(crate) unsafe fn field_name_key(name: &[u8]) -> *mut crate::string::LinString {
    name.as_ptr().sub(crate::string::HEADER_SIZE) as *mut crate::string::LinString
}

/// Append one NamedField row in the descriptor layout (see [`read_named_field`]) to `b`. Used by
/// runtime-built descriptors (JSON decode, tests); codegen emits the same bytes as a rodata global.
pub(crate) fn push_named_row(b: &mut Vec<u8>, offset: u32, nkind: u32, nested: u64, name: &str) {
    b.extend_from_slice(&offset.to_le_bytes());
    b.extend_from_slice(&nkind.to_le_bytes());
    b.extend_from_slice(&nested.to_le_bytes());
    b.extend_from_slice(&crate::string::IMMORTAL_RC.to_le_bytes());
    b.extend_from_slice(&(name.len() as u32).to_le_bytes());
    b.extend_from_slice(&lin_common::hash::hash_word(name.as_bytes()).to_le_bytes());
    b.extend_from_slice(name.as_bytes());
    let pad_len = (8 - ((32 + name.len()) % 8)) % 8;
    b.extend(std::iter::repeat(0u8).take(pad_len));
}

/// Leak a descriptor blob into 8-byte-aligned storage (the embedded name strings hold an atomic
/// hash word), matching the lifetime of codegen's rodata descriptors.
pub(crate) fn leak_descriptor(b: Vec<u8>) -> &'static [u8] {
    let words: Vec<u64> = b
        .chunks(8)
        .map(|c| {
            let mut w = [0u8; 8];
            w[..c.len()].copy_from_slice(c);
            u64::from_ne_bytes(w)
        })
        .collect();
    let leaked: &'static mut [u64] = Box::leak(words.into_boxed_slice());
    unsafe { std::slice::from_raw_parts(leaked.as_ptr() as *const u8, b.len()) }
}

/// Allocate a fresh standalone sealed struct from a 0xFE inline payload, copy the payload bytes
/// in, retain each heap field (+1 for the struct's ownership), and return it boxed as TAG_RECORD.
///
/// RC contract: `lin_sealed_alloc` gives rc=1; `retain_sealed_payload_fields` retains each heap
/// field (+1 per field); `alloc_tagged(TAG_RECORD, …)` stores the pointer WITHOUT an additional
/// retain — the struct's sole rc=1 reference is transferred into the box. The box owns exactly
/// +1 on the struct; the struct owns exactly +1 on each heap field.
///
/// This mirrors `Codegen::sealed_array_materialize_elem` 0xFE branch exactly (alloc + memcpy +
/// retain_sealed_payload_fields), but at runtime (no static type info — heap desc is derived
/// from the named desc via the memoised `build_heap_desc_from_named_desc`).
pub unsafe fn sealed_elem_payload_to_record_box(
    payload: *const u8,
    named_desc: *const u8,
    stride: u32,
) -> *mut crate::tagged::TaggedVal {
    use crate::tagged::{TAG_RECORD, alloc_tagged};
    let heap_desc = build_heap_desc_from_named_desc(named_desc);
    let sptr = lin_sealed_alloc(SEALED_HEADER + stride as usize, heap_desc, named_desc);
    let dst_payload = sptr.add(SEALED_HEADER);
    std::ptr::copy_nonoverlapping(payload, dst_payload, stride as usize);
    retain_sealed_payload_fields(dst_payload, heap_desc);
    // alloc_tagged does NOT retain — struct stays at rc=1, box is the sole owner.
    alloc_tagged(TAG_RECORD, sptr as u64) as *mut crate::tagged::TaggedVal
}

const NO_FIELD: crate::tagged::TaggedVal =
    crate::tagged::TaggedVal { tag: crate::tagged::TAG_NULL, _pad: [0; 7], payload: 0 };

/// WRITE-direction inverse of `materialize_named_payload` (PERFORMANCE.md § Representation is determined by the type mechanism (i), the fail-safe
/// boxed view): pack a keyed `LinObject`'s fields into the HEADER-LESS packed element `slot` of a
/// 0xFE sealed-record array, via the array's NAMED descriptor.
///
/// Why this exists: the `sealed` bit is deliberately NOT part of type identity
/// (`Object{sealed:true} == Object{sealed:false}`, lin-check types.rs), so a statically
/// record-typed array can be EITHER representation at runtime — e.g. a packed `Pt[]` stored as a
/// `{ String: Pt[] }` map value and fetched back through the generic `get<T, D>` seam loses the
/// seal bit, and `push`/`set` lower to the TAGGED write path. The READ side already dispatches on
/// `elem_tag == 0xFE` at the sink (`lin_array_get_tagged` → `sealed_elem_payload_to_record_box`); this
/// is the matching WRITE-side adapter. Without it the tagged sinks blind-wrote 16-byte TaggedVal
/// slots into the stride-sized packed buffer (heap-buffer overflow → `double free or corruption`
/// at drop), and `lin_push_dyn` silently DROPPED the element (`_ => {}`).
///
/// Field semantics mirror `materialize_named_payload` exactly, inverted:
/// - scalar kinds are numerically coerced from the boxed field's runtime tag (the object may carry
///   `TAG_INT64`-boxed values after an AnyVal round-trip), matching `lin_push_dyn`'s flat coercions;
/// - a missing field / `TAG_NULL` writes a zero scalar / NULL heap pointer (defensive, mirroring
///   the read direction's null handling);
/// - heap kinds (String/Array/Map) RETAIN the field pointer into the slot — `obj` keeps its own
///   reference, so the CALLER decides whether to consume `obj`'s ownership afterwards (the move
///   sinks `lin_array_push`/`lin_array_push_tagged`/`lin_array_set` release `obj` once; the
///   retaining sink `lin_push_dyn` leaves it to the caller);
/// - `NKIND_SEALED` (a nested sealed-struct field, including a nullable `R | Null` slot and a
///   self-recursive `T | Null` slot) is rebuilt from the boxed field via the row's NESTED named
///   descriptor (`nested`): a TAG_MAP source allocates a fresh struct (`alloc_sealed_struct_from_map`),
///   a TAG_RECORD source is retained, anything else (TAG_NULL) stores NULL. The codegen's
///   `sealed_named_descriptor` therefore MUST emit a non-NULL nested descriptor for every
///   NKIND_SEALED row (the gate `Type::is_sealed_array_field_packable` admits nullable-record fields;
///   a self-recursive row points back at its own descriptor).
/// Shared implementation: pack one field per descriptor entry using a caller-supplied lookup
/// function `get_tv(key) -> TaggedVal`, borrowed, null-tagged when the source has no such key.
/// A nested record row filled from a `TAG_RECORD` source: SAME layout aliases it (retain, the slot owns a
/// +1); a different layout (a reordered or wider record) is projected by name into a fresh struct.
#[inline(never)]
unsafe fn pack_nested_record(p: *mut u8, tv: *const crate::tagged::TaggedVal, nested: *const u8) -> *mut u8 {
    let src_desc = *((p.add(16)) as *const *const u8);
    if !nested.is_null() && !src_desc.is_null() && !named_desc_same(src_desc, nested) {
        let m = crate::map::dynamic_to_map(tv);
        let heap_desc = build_heap_desc_from_named_desc(nested);
        let q = alloc_sealed_struct_from_map(m, nested, heap_desc);
        crate::map::lin_map_release(m);
        q
    } else {
        crate::memory::lin_rc_retain(p as *mut u32);
        p
    }
}

unsafe fn pack_named_payload_impl(
    slot: *mut u8,
    named_desc: *const u8,
    get_tv: impl Fn(&'static str) -> crate::tagged::TaggedVal,
) {
    if named_desc.is_null() {
        crate::fault::runtime_fault(
            "Runtime error: internal — sealed-record array without a named descriptor cannot accept a boxed element",
        );
    }
    let field_count = u32::from_le_bytes([*named_desc, *named_desc.add(1), *named_desc.add(2), *named_desc.add(3)]) as usize;
    let mut cur = 8usize; // skip the 8-byte header [u32 field_count | u32 pad]
    for _ in 0..field_count {
        let (offset, nkind, nested, name, next) = read_named_field(named_desc, cur);
        cur = next;
        pack_named_field(slot.add(offset as usize - SEALED_HEADER), nkind, nested, &get_tv(name));
    }
}

/// Write the value `tv` into the field slot `dst` of kind `nkind`. The slot takes its own reference.
pub(crate) unsafe fn pack_named_field(dst: *mut u8, nkind: u32, nested: *const u8, tv: *const crate::tagged::TaggedVal) {
    use crate::tagged::{
        TAG_NULL, TAG_INT32, TAG_INT64, TAG_UINT64, TAG_FLOAT32, TAG_FLOAT64, TAG_BOOL,
        TAG_STR, TAG_ARRAY, TAG_MAP, TAG_RECORD,
    };
    let (tag, payload) = if tv.is_null() { (TAG_NULL, 0u64) } else { ((*tv).tag, (*tv).payload) };
    match NKind::from_u32(nkind) {
        Some(NKind::Int32) => {
            let v: i32 = match tag {
                TAG_INT32 => payload as i32,
                TAG_INT64 | TAG_UINT64 => payload as i64 as i32,
                TAG_FLOAT64 => f64::from_bits(payload) as i32,
                TAG_FLOAT32 => f32::from_bits(payload as u32) as i32,
                _ => 0,
            };
            *(dst as *mut i32) = v;
        }
        // Narrow signed ints — sign-truncate from i32 to i16/i8.
        Some(NKind::Int16) => {
            let v: i16 = match tag {
                TAG_INT32 => payload as i32 as i16,
                TAG_INT64 | TAG_UINT64 => payload as i64 as i16,
                TAG_FLOAT64 => f64::from_bits(payload) as i16,
                TAG_FLOAT32 => f32::from_bits(payload as u32) as i16,
                _ => 0,
            };
            *(dst as *mut i16) = v;
        }
        Some(NKind::Int8) => {
            let v: i8 = match tag {
                TAG_INT32 => payload as i32 as i8,
                TAG_INT64 | TAG_UINT64 => payload as i64 as i8,
                TAG_FLOAT64 => f64::from_bits(payload) as i8,
                TAG_FLOAT32 => f32::from_bits(payload as u32) as i8,
                _ => 0,
            };
            *(dst as *mut i8) = v;
        }
        Some(NKind::Int64) => {
            let v: i64 = match tag {
                TAG_INT32 => payload as i32 as i64,
                TAG_INT64 | TAG_UINT64 => payload as i64,
                TAG_FLOAT64 => f64::from_bits(payload) as i64,
                TAG_FLOAT32 => f32::from_bits(payload as u32) as i64,
                _ => 0,
            };
            *(dst as *mut i64) = v;
        }
        // Narrow unsigned ints — zero-truncate from u64 to u32/u16/u8.
        Some(NKind::UInt32) => {
            let v: u32 = match tag {
                TAG_INT32 => payload as i32 as u32,
                TAG_INT64 | TAG_UINT64 => payload as u32,
                TAG_FLOAT64 => f64::from_bits(payload) as u32,
                TAG_FLOAT32 => f32::from_bits(payload as u32) as u32,
                _ => 0,
            };
            *(dst as *mut u32) = v;
        }
        Some(NKind::UInt16) => {
            let v: u16 = match tag {
                TAG_INT32 => payload as i32 as u16,
                TAG_INT64 | TAG_UINT64 => payload as u16,
                TAG_FLOAT64 => f64::from_bits(payload) as u16,
                TAG_FLOAT32 => f32::from_bits(payload as u32) as u16,
                _ => 0,
            };
            *(dst as *mut u16) = v;
        }
        Some(NKind::UInt8) => {
            let v: u8 = match tag {
                TAG_INT32 => payload as i32 as u8,
                TAG_INT64 | TAG_UINT64 => payload as u8,
                TAG_FLOAT64 => f64::from_bits(payload) as u8,
                TAG_FLOAT32 => f32::from_bits(payload as u32) as u8,
                _ => 0,
            };
            *dst = v;
        }
        Some(NKind::UInt64) => {
            let v: u64 = match tag {
                TAG_INT32 => payload as i32 as i64 as u64,
                TAG_INT64 | TAG_UINT64 => payload,
                TAG_FLOAT64 => f64::from_bits(payload) as u64,
                TAG_FLOAT32 => f32::from_bits(payload as u32) as u64,
                _ => 0,
            };
            *(dst as *mut u64) = v;
        }
        Some(NKind::Float64) => {
            let v: f64 = match tag {
                TAG_FLOAT64 => f64::from_bits(payload),
                TAG_FLOAT32 => f32::from_bits(payload as u32) as f64,
                TAG_INT32 => payload as i32 as f64,
                TAG_INT64 => payload as i64 as f64,
                TAG_UINT64 => payload as f64,
                _ => 0.0,
            };
            *(dst as *mut f64) = v;
        }
        Some(NKind::Float32) => {
            // Physical slot is 4-byte f32; coerce from the boxed f64/f32 representation.
            let v: f32 = match tag {
                TAG_FLOAT64 => f64::from_bits(payload) as f32,
                TAG_FLOAT32 => f32::from_bits(payload as u32),
                TAG_INT32 => payload as i32 as f32,
                TAG_INT64 => payload as i64 as f32,
                TAG_UINT64 => payload as f32,
                _ => 0.0,
            };
            *(dst as *mut f32) = v;
        }
        Some(NKind::Bool) => {
            *dst = (tag == TAG_BOOL && payload != 0) as u8;
        }
        Some(NKind::Str | NKind::Array | NKind::Map) => {
            let expect = match nkind {
                NKIND_STRING => TAG_STR,
                NKIND_ARRAY => TAG_ARRAY,
                _ => TAG_MAP,
            };
            let p = if tag == expect { payload as *mut u8 } else { std::ptr::null_mut() };
            if !p.is_null() {
                // The slot takes its OWN reference; `obj` keeps its field reference untouched.
                crate::memory::lin_rc_retain(p as *mut u32);
            }
            *(dst as *mut *mut u8) = p;
        }
        Some(NKind::Sealed) => {
            // Nested sealed record: the source field is either a TAG_MAP (materialized
            // via the boxed round-trip) or a TAG_RECORD (a direct sealed-struct pointer).
            // Either way we produce a fresh +1-owned sealed struct and store its pointer.
            let nested_ptr: *mut u8 = if tag == TAG_MAP {
                let src_map = payload as *const crate::map::LinMap;
                let heap_desc = build_heap_desc_from_named_desc(nested);
                alloc_sealed_struct_from_map(src_map, nested, heap_desc)
            } else if tag == TAG_RECORD {
                // Source is already a sealed struct. SAME layout: alias it (retain, the slot owns a
                // +1); a different layout is projected by name into a fresh struct.
                pack_nested_record(payload as *mut u8, tv, nested)
            } else {
                std::ptr::null_mut()
            };
            *(dst as *mut *mut u8) = nested_ptr;
        }
        Some(NKind::Tagged) => {
            // Inline tagged slot: copy the source box's tag+payload and retain the payload
            // (`obj` keeps its own reference). A missing field / null source is Null.
            // INITIALISE the slot: it holds no live value here (a fresh, possibly uninitialised
            // 0xFE push slot, or one whose old payload `lin_array_set` already released), so it
            // must not be released again.
            lin_tagged_slot_init(dst, tv as *const u8);
        }
        Some(NKind::SumNode) => {
            // A `*SumNode` slot packed from a boxed source: a keep-packed node box is shared
            // (retained), a record / map is projected by the sum's own projector (carried in the
            // row's nested slot), Null clears the slot.
            use crate::tagged::{TAG_SUMNODE, TAG_RECORD};
            let node: *mut u8 = if tv.is_null() || tag == TAG_NULL {
                std::ptr::null_mut()
            } else if tag == TAG_SUMNODE
                && (nested.is_null() || crate::sumnode::is_projected_by(payload as *const u8, nested))
            {
                crate::memory::lin_rc_retain(payload as *mut u32);
                payload as *mut u8
            } else if matches!(tag, TAG_MAP | TAG_RECORD | TAG_SUMNODE) && !nested.is_null() {
                let proj: unsafe extern "C-unwind" fn(*mut crate::map::LinMap) -> *mut u8 = std::mem::transmute(nested);
                let map = if tag == TAG_SUMNODE {
                    crate::sumnode::lin_sumnode_materialize(payload as *mut u8) as *mut crate::map::LinMap
                } else {
                    crate::map::lin_union_force_to_map(tv as *const u8)
                };
                let n = proj(map);
                crate::map::lin_map_release(map);
                n
            } else {
                crate::fault::runtime_fault(
                    "Runtime error: the value written to a sum-typed record field is not a record of that sum",
                );
            };
            *(dst as *mut *mut u8) = node;
        }
        None => {
            crate::fault::runtime_fault(
                "Runtime error: internal — unknown sealed named-descriptor field kind",
            );
        }
    }
}

/// Pack sealed-record payload from a `LinMap` (TAG_MAP) source — Phase 2 open objects.
pub unsafe fn pack_named_payload_from_map(
    slot: *mut u8,
    map: *const crate::map::LinMap,
    named_desc: *const u8,
) {
    pack_named_payload_impl(slot, named_desc, |name| {
        crate::map::map_value(map, field_name_key(name.as_bytes())).unwrap_or(NO_FIELD)
    });
}

/// Compute the total struct size (header + payload) from a named descriptor, for dynamic alloc
/// paths that don't have the size statically. Walks the named descriptor to find the maximum
/// `byte_offset + field_byte_size` across all fields, pads to 8-byte alignment. Returns
/// `SEALED_HEADER` (16) minimum (an empty record). NULL descriptor → 16.
unsafe fn struct_size_from_named_desc(named_desc: *const u8) -> usize {
    if named_desc.is_null() {
        return SEALED_HEADER;
    }
    let field_count = u32::from_le_bytes([*named_desc, *named_desc.add(1), *named_desc.add(2), *named_desc.add(3)]) as usize;
    let mut max_end: usize = SEALED_HEADER;
    let mut cur = 8usize; // skip the 8-byte header [u32 field_count | u32 pad]
    for _ in 0..field_count {
        let (offset, nkind, _nested, _name, next) = read_named_field(named_desc, cur);
        cur = next;
        let field_size: usize = lin_common::tags::nkind_size_align(nkind).0 as usize;
        let end = offset as usize + field_size;
        if end > max_end { max_end = end; }
    }
    // Pad to 8-byte alignment.
    (max_end + 7) & !7
}

/// Build a heap-only field descriptor from a named descriptor, for the dynamic alloc path on
/// 0xFD pointer-backed arrays (Stage 2a: heap fields like String/Array/Map). The returned
/// pointer is valid for the lifetime of the process (allocated once per distinct named_desc
/// type, memoised in HEAP_DESC_MEMO keyed on the stable static named_desc pointer). Returns
/// NULL if there are no heap fields (scalar-only type → no descriptor needed).
pub unsafe fn build_heap_desc_from_named_desc(named_desc: *const u8) -> *const u8 {
    if named_desc.is_null() {
        return std::ptr::null();
    }
    let key = named_desc as usize;
    let field_count = u32::from_le_bytes([
        *named_desc, *named_desc.add(1), *named_desc.add(2), *named_desc.add(3),
    ]) as usize;
    // Collect heap fields: (offset, kind) pairs, tracking the blob's total byte length so we can
    // snapshot the named-desc CONTENT for the memo key-verification (see HEAP_DESC_MEMO comment).
    let mut heap_fields: Vec<(u32, u32)> = Vec::new();
    let mut cur = 8usize; // skip the 8-byte header [u32 field_count | u32 pad]
    for _ in 0..field_count {
        let (offset, nkind, _nested, _name, next) = read_named_field(named_desc, cur);
        cur = next;
        let kind = match NKind::from_u32(nkind) {
            Some(NKind::Str) => KIND_STRING,
            Some(NKind::Array) => KIND_ARRAY,
            Some(NKind::Map) => KIND_MAP,
            Some(NKind::Sealed) => KIND_SEALED,
            Some(NKind::Tagged) => KIND_TAGGED,
            // scalars need no heap descriptor entry; a sum-typed field is not recorded here (a runtime
            // pack of one faults, see `pack_named_payload_impl`)
            Some(NKind::Int32 | NKind::Int64 | NKind::UInt64 | NKind::Float64 | NKind::Float32 | NKind::Bool | NKind::UInt32 | NKind::UInt16 | NKind::UInt8 | NKind::Int16 | NKind::Int8 | NKind::SumNode) | None => continue,
        };
        heap_fields.push((offset, kind));
    }
    // `cur` now points one past the last field row = the full named-desc byte length. Borrow the
    // content as a slice — no allocation on the hot cache-hit path; we only snapshot to an owned
    // Vec when actually inserting a new memo entry below.
    let live_bytes = std::slice::from_raw_parts(named_desc, cur);
    // Fast path: return the cached descriptor only if the content at this address still matches the
    // shape we cached it for. A raw-address match with a content mismatch means the address was
    // reused for a different record shape (freed test buffer / dynamic descriptor) — rebuild.
    {
        let guard = HEAP_DESC_MEMO.lock().unwrap();
        if let Some(ref map) = *guard {
            if let Some((cached_bytes, cached_ptr)) = map.get(&key) {
                if cached_bytes.as_slice() == live_bytes {
                    return *cached_ptr as *const u8;
                }
            }
        }
    }
    let result_ptr: *const u8 = if heap_fields.is_empty() {
        std::ptr::null()
    } else {
        // Build the heap descriptor blob: [ u32 count | { u32 offset, u32 kind } * count ]
        let byte_len = 4 + heap_fields.len() * 8;
        let layout = std::alloc::Layout::from_size_align_unchecked(byte_len, 4);
        let ptr = std::alloc::alloc(layout);
        if ptr.is_null() { std::alloc::handle_alloc_error(layout); }
        *(ptr as *mut u32) = heap_fields.len() as u32;
        for (i, (off, kind)) in heap_fields.iter().enumerate() {
            let ent = ptr.add(4 + i * 8) as *mut u32;
            *ent = *off;
            *ent.add(1) = *kind;
        }
        ptr as *const u8
    };
    // Store in the memo (initialising the map on first use).
    let mut guard = HEAP_DESC_MEMO.lock().unwrap();
    let map = guard.get_or_insert_with(HashMap::new);
    // Another thread may have raced and inserted while we built. If the existing entry is for the
    // SAME shape (content matches), prefer the winner's allocation to avoid a double-free: free the
    // blob we just built and return theirs. If it's a STALE entry (address reused for a different
    // shape), free the stale blob and replace it with ours.
    if let Some((existing_bytes, existing_ptr)) = map.get(&key) {
        if existing_bytes.as_slice() == live_bytes {
            if !result_ptr.is_null() {
                let byte_len = 4 + heap_fields.len() * 8;
                let layout = std::alloc::Layout::from_size_align_unchecked(byte_len, 4);
                std::alloc::dealloc(result_ptr as *mut u8, layout);
            }
            return *existing_ptr as *const u8;
        }
        // Stale entry: the address was reused for a different record shape. We do NOT free the old
        // blob — heap descriptors are process-lifetime by contract (see the module doc), and a live
        // array built from the previous shape may still reference it via `elem_desc`. Overwrite the
        // memo so future lookups get the correct descriptor for the current shape.
    }
    map.insert(key, (live_bytes.to_vec(), result_ptr as usize));
    result_ptr
}


/// Allocate a fresh sealed struct from a `LinMap` (Phase 2 open objects) using the named
/// descriptor. For the dynamic push/set path when the source is a TAG_MAP.
pub unsafe fn alloc_sealed_struct_from_map(
    map: *const crate::map::LinMap,
    named_desc: *const u8,
    heap_desc: *const u8,
) -> *mut u8 {
    let Some(_open) = crate::deep::open(map as usize, named_desc as usize) else {
        crate::fault::runtime_fault(crate::deep::CYCLIC_COPY)
    };
    let size = struct_size_from_named_desc(named_desc);
    let sptr = lin_sealed_alloc(size, heap_desc, named_desc);
    // Verify that our dynamically-reconstructed size matches what lin_sealed_alloc stored in the
    // header (offset 4). A mismatch means nkind_size_align diverged from codegen's sealed_slot_size.
    debug_assert_eq!(
        *((sptr.add(4)) as *const u32) as usize,
        size,
        "sealed alloc size mismatch: nkind_size_align reconstruction ({size}) != header stored size"
    );
    let partial = Partial(sptr);
    crate::deep::walk(|| pack_named_payload_from_map(sptr.add(SEALED_HEADER), map, named_desc));
    std::mem::forget(partial);
    sptr
}

/// A record being built, released with the fields it has so far if a fault unwinds past it.
pub(crate) struct Partial(pub(crate) *mut u8);

impl Drop for Partial {
    fn drop(&mut self) {
        unsafe { lin_sealed_release_self(self.0) }
    }
}

/// The sealed record a `lin-runtime` FFI decl returns (PERFORMANCE.md § Runtime-built records), packed straight from its field
/// values (no intermediate map). `named_desc`/`heap_desc` are the caller's static descriptors,
/// passed as the call's hidden trailing arguments, so the struct has exactly the layout the caller's
/// codegen reads. Each field is written with the same per-kind conversion as a map-sourced pack.
/// `fields` must supply EXACTLY the record's declared fields (`check_runtime_fields` faults on a
/// missing, extra or wrongly-typed one, so a renamed Lin field or a drifted Rust builder fails
/// loudly at the first call instead of storing a silent null / zero). A numeric field accepts any
/// numeric tag (an `Int64` count into an `Int32` field, ...); every other kind needs its own tag.
/// CONSUMES each field value's payload reference and returns the struct at rc 1.
pub unsafe fn record_from_fields(
    fields: &[(&str, crate::tagged::TaggedVal)],
    named_desc: *const u8,
    heap_desc: *const u8,
) -> *mut u8 {
    check_runtime_fields(fields, named_desc);
    let size = struct_size_from_named_desc(named_desc);
    let sptr = lin_sealed_alloc(size, heap_desc, named_desc);
    // The pack takes its own reference to every heap payload it stores.
    let position = std::cell::Cell::new(0);
    pack_named_payload_impl(sptr.add(SEALED_HEADER), named_desc, |name| {
        let i = position.replace(position.get() + 1);
        fields
            .get(i)
            .filter(|(k, _)| *k == name)
            .or_else(|| fields.iter().find(|(k, _)| *k == name))
            .map_or(NO_FIELD, |(_, tv)| *tv)
    });
    for (_, tv) in fields {
        crate::tagged::release_tagged_payload_pub(tv);
    }
    sptr
}

/// An `R | Error` (or `R | Null | Error`) FFI success value (PERFORMANCE.md § Runtime-built records): the record built as by
/// `record_from_fields`, boxed as `TaggedVal(TAG_RECORD)` (the box takes the struct's only reference).
pub unsafe fn boxed_record_from_fields(
    fields: &[(&str, crate::tagged::TaggedVal)],
    named_desc: *const u8,
    heap_desc: *const u8,
) -> *mut u8 {
    let rec = record_from_fields(fields, named_desc, heap_desc);
    crate::tagged::alloc_tagged(crate::tagged::TAG_RECORD, rec as u64)
}

/// Field-value constructors for `record_from_fields`. A heap value holds one fresh reference,
/// which the record takes over.
pub mod fv {
    use crate::tagged::{TaggedVal, TAG_BOOL, TAG_INT32, TAG_INT64, TAG_MAP, TAG_NULL, TAG_STR};

    fn tv(tag: u8, payload: u64) -> TaggedVal {
        TaggedVal { tag, _pad: [0; 7], payload }
    }
    pub fn int32(v: i32) -> TaggedVal {
        tv(TAG_INT32, v as i64 as u64)
    }
    pub fn int64(v: i64) -> TaggedVal {
        tv(TAG_INT64, v as u64)
    }
    pub fn bool(v: bool) -> TaggedVal {
        tv(TAG_BOOL, v as u64)
    }
    pub fn null() -> TaggedVal {
        tv(TAG_NULL, 0)
    }
    /// A fresh string.
    pub unsafe fn str(s: &str) -> TaggedVal {
        tv(TAG_STR, crate::fs::make_string(s) as u64)
    }
    /// A fresh string, or null.
    pub unsafe fn opt_str(s: Option<&str>) -> TaggedVal {
        s.map_or(null(), |s| str(s))
    }
    /// A `{ String: T }` map; takes over the caller's reference.
    pub fn map(m: *mut crate::map::LinMap) -> TaggedVal {
        tv(TAG_MAP, m as u64)
    }
}

/// Fault unless `fields` fills exactly the fields of `named_desc` (no missing, extra or duplicate
/// names) with tags `pack_named_payload_impl` converts for each field's kind. The runtime builders
/// and the Lin record decls are written separately (PERFORMANCE.md § Runtime-built records), so this is what catches drift between
/// them. One descriptor walk plus a name scan per field: the same work as the pack itself.
#[inline(never)]
unsafe fn check_runtime_fields(fields: &[(&str, crate::tagged::TaggedVal)], named_desc: *const u8) {
    use crate::tagged::{
        TAG_NULL, TAG_INT32, TAG_INT64, TAG_UINT64, TAG_FLOAT32, TAG_FLOAT64, TAG_BOOL, TAG_STR,
        TAG_ARRAY, TAG_MAP, TAG_RECORD, TAG_SUMNODE,
    };
    if named_desc.is_null() {
        crate::fault::runtime_fault("Runtime error: internal — runtime-built record without a named descriptor");
    }
    let field_count = u32::from_le_bytes([*named_desc, *named_desc.add(1), *named_desc.add(2), *named_desc.add(3)]) as usize;
    let mut cur = 8usize;
    for i in 0..field_count {
        let (_, nkind, _, name, next) = read_named_field(named_desc, cur);
        cur = next;
        // Builders list the fields in declaration order; anything else is searched for.
        // With the counts equal, a name supplied twice leaves another one missing below.
        let tv = match fields.get(i) {
            Some((k, tv)) if fields.len() == field_count && *k == name => tv,
            _ => {
                let mut hits = fields.iter().filter(|(k, _)| *k == name);
                let Some((_, tv)) = hits.next() else {
                    crate::fault::runtime_fault(&format!(
                        "Runtime error: internal — the runtime did not supply field `{name}` of the record its stdlib declaration returns"
                    ));
                };
                if hits.next().is_some() {
                    crate::fault::runtime_fault(&format!(
                        "Runtime error: internal — the runtime supplied field `{name}` twice for a runtime-built record"
                    ));
                }
                tv
            }
        };
        let tag = tv.tag;
        let numeric = matches!(tag, TAG_INT32 | TAG_INT64 | TAG_UINT64 | TAG_FLOAT64 | TAG_FLOAT32);
        let ok = match NKind::from_u32(nkind) {
            Some(
                NKind::Int32 | NKind::Int16 | NKind::Int8 | NKind::Int64 | NKind::UInt64 | NKind::UInt32
                | NKind::UInt16 | NKind::UInt8 | NKind::Float64 | NKind::Float32,
            ) => numeric,
            Some(NKind::Bool) => tag == TAG_BOOL,
            Some(NKind::Str) => tag == TAG_STR,
            Some(NKind::Array) => tag == TAG_ARRAY,
            Some(NKind::Map) => tag == TAG_MAP,
            // A nested record slot may be nullable (`R | Null`).
            Some(NKind::Sealed) => matches!(tag, TAG_MAP | TAG_RECORD | TAG_NULL),
            Some(NKind::SumNode) => matches!(tag, TAG_SUMNODE | TAG_MAP | TAG_RECORD | TAG_NULL),
            // An inline tagged slot holds a union: any value (the checker typed the decl).
            Some(NKind::Tagged) => true,
            None => false,
        };
        if !ok {
            crate::fault::runtime_fault(&format!(
                "Runtime error: internal — the runtime supplied field `{name}` with value tag {tag}, which does not match its declared type (descriptor kind {nkind})"
            ));
        }
    }
    if fields.len() != field_count {
        let mut declared = Vec::with_capacity(field_count);
        let mut cur = 8usize;
        for _ in 0..field_count {
            let (_, _, _, name, next) = read_named_field(named_desc, cur);
            cur = next;
            declared.push(name);
        }
        let extra = fields.iter().map(|(k, _)| *k).find(|k| !declared.contains(k)).unwrap_or("?");
        crate::fault::runtime_fault(&format!(
            "Runtime error: internal — the runtime supplied field `{extra}`, which the record its stdlib declaration returns does not have"
        ));
    }
}

/// An `R[]` FFI result (PERFORMANCE.md § Runtime-built records): a pointer-backed (0xFD) sealed array of `records`, each built as
/// by `record_from_fields`. Returns the raw array at rc 1.
pub unsafe fn record_array_from_fields<'a>(
    records: impl Iterator<Item = impl AsRef<[(&'a str, crate::tagged::TaggedVal)]>>,
    named_desc: *const u8,
    heap_desc: *const u8,
) -> *mut crate::array::LinArray {
    let arr = crate::array::lin_sealed_ptr_array_alloc_with(4, named_desc, heap_desc);
    for fields in records {
        let sptr = record_from_fields(fields.as_ref(), named_desc, heap_desc);
        // The push retains the struct; drop the local +1 so the array holds the only reference.
        crate::array::lin_sealed_ptr_array_push(arr, sptr);
        lin_sealed_release_self(sptr);
    }
    arr
}

/// The boxed value of a list or map field, carrying the shape its row has.
#[inline]
unsafe fn stamp_field(shape: *const u8, boxed: *mut u8) -> *mut u8 {
    if !shape.is_null() {
        crate::shape::lin_shape_stamp(boxed as *const crate::tagged::TaggedVal, shape as *const _);
    }
    boxed
}

/// Box one field of a sealed struct (identified by its struct-relative `offset`, `nkind`, and
/// `nested` named-desc pointer) into a fresh +1-owned TaggedVal*. The caller OWNS the returned
/// box and must `lin_tagged_release` it.
///
/// `sealed` is the struct base pointer (WITH header, struct-relative offsets).
/// This is the same per-nkind boxing that was previously inlined in `lin_record_get_field`, now
/// extracted so both the field-lookup and the descriptor-walk view paths can share it.
///
/// RC contract:
///  - Scalars: value copied into a fresh box; no inner heap payload.
///  - String/Array/Map: slot pointer RETAINED before boxing (+1 for the caller; struct keeps its +1).
///  - Sealed (nested struct): `lin_box_record` retains (+1); Stage-3 lazy (no intermediate LinMap).
///  - SumNode: materialized → fresh LinMap → TAG_MAP.
///  - Null slot (heap kinds): returns null_mut() (caller treats as absent/null field).
pub(crate) unsafe fn box_field_value(
    sealed: *const u8,
    offset: u32,
    nkind: u32,
    nested: *const u8,
) -> *mut u8 {
    use crate::tagged::{TAG_INT32, TAG_INT64, TAG_UINT64, TAG_FLOAT64, TAG_BOOL, TAG_MAP, alloc_tagged};
    let slot = sealed.add(offset as usize);
    // A list, map or union field's nested slot is its shape; NKIND_SEALED reads the descriptor from
    // the struct header.
    match NKind::from_u32(nkind) {
        Some(NKind::Int32) => {
            let v = *(slot as *const i32);
            alloc_tagged(TAG_INT32, v as i64 as u64)
        }
        Some(NKind::Int16) => {
            let v = *(slot as *const i16) as i32;
            alloc_tagged(TAG_INT32, v as i64 as u64)
        }
        Some(NKind::Int8) => {
            let v = *(slot as *const i8) as i32;
            alloc_tagged(TAG_INT32, v as i64 as u64)
        }
        Some(NKind::Int64) => {
            let v = *(slot as *const i64);
            alloc_tagged(TAG_INT64, v as u64)
        }
        Some(NKind::UInt32) => {
            let v = *(slot as *const u32) as u64;
            alloc_tagged(TAG_INT64, v)
        }
        Some(NKind::UInt16) => {
            let v = *(slot as *const u16) as u64;
            alloc_tagged(TAG_INT64, v)
        }
        Some(NKind::UInt8) => {
            let v = *(slot as *const u8) as u64;
            alloc_tagged(TAG_INT64, v)
        }
        Some(NKind::UInt64) => {
            let v = *(slot as *const u64);
            alloc_tagged(TAG_UINT64, v)
        }
        Some(NKind::Float64) => {
            let v = *(slot as *const f64);
            alloc_tagged(TAG_FLOAT64, v.to_bits())
        }
        Some(NKind::Float32) => {
            let v = *(slot as *const f32);
            alloc_tagged(crate::tagged::TAG_FLOAT32, v.to_bits() as u64)
        }
        Some(NKind::Bool) => {
            let v = *(slot as *const u8);
            alloc_tagged(TAG_BOOL, (v != 0) as u64)
        }
        Some(NKind::Str) => {
            let p = *(slot as *const *mut u8);
            if p.is_null() { return std::ptr::null_mut(); }
            crate::memory::lin_rc_retain(p as *mut u32);
            crate::tagged::lin_box_str(p)
        }
        Some(NKind::Array) => {
            let p = *(slot as *const *mut u8);
            if p.is_null() { return std::ptr::null_mut(); }
            crate::memory::lin_rc_retain(p as *mut u32);
            stamp_field(nested, crate::tagged::lin_box_array(p))
        }
        Some(NKind::Map) => {
            let p = *(slot as *const *mut u8);
            if p.is_null() { return std::ptr::null_mut(); }
            crate::memory::lin_rc_retain(p as *mut u32);
            stamp_field(nested, crate::tagged::lin_box_map(p))
        }
        Some(NKind::Sealed) => {
            let p = *(slot as *const *mut u8);
            if p.is_null() { return std::ptr::null_mut(); }
            crate::tagged::lin_box_record(p)
        }
        Some(NKind::SumNode) => {
            // Shared, not copied: a write through the returned child reaches the child node itself.
            let p = *(slot as *const *mut u8);
            if p.is_null() { return std::ptr::null_mut(); }
            crate::memory::lin_rc_retain(p as *mut u32);
            crate::tagged::lin_box_sumnode(p)
        }
        Some(NKind::Tagged) => lin_tagged_slot_read(slot),
        None => std::ptr::null_mut(),
    }
}

/// Read an inline TAGGED slot (`KIND_TAGGED` / `NKIND_TAGGED`, a 16-byte `TaggedVal` stored in a
/// sealed record) as a FRESH +1-owned `TaggedVal*` box (null for Null). The heap payload is
/// retained for the new owner; the slot keeps its own reference. Hot path of every typed read of a
/// nullable / function / `AnyVal` record field.
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_slot_read(slot: *const u8) -> *mut u8 {
    use crate::tagged::{
        alloc_tagged, lin_box_bool, lin_box_int32, lin_box_int64, retain_tagged_payload_pub, TaggedVal,
        TAG_BOOL, TAG_INT32, TAG_INT64, TAG_NULL,
    };
    let tv = &*(slot as *const TaggedVal);
    match tv.tag {
        TAG_NULL => std::ptr::null_mut(),
        // Scalars carry no heap payload and the small-int / bool boxes are cached statics: no alloc.
        TAG_INT32 => lin_box_int32(tv.payload as i32),
        TAG_INT64 => lin_box_int64(tv.payload as i64),
        TAG_BOOL => lin_box_bool((tv.payload != 0) as u8),
        tag => {
            retain_tagged_payload_pub(tv);
            alloc_tagged(tag, tv.payload)
        }
    }
}

/// Write `src` (a BORROWED `TaggedVal*`, null = Null) into a tagged slot that holds NO live value (an
/// uninitialised or already-released slot): copy the 16 bytes and retain the payload, release nothing.
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_slot_init(slot: *mut u8, src: *const u8) {
    use crate::tagged::{retain_tagged_payload_pub, TaggedVal, TAG_NULL};
    let dst = slot as *mut TaggedVal;
    if src.is_null() || (*(src as *const TaggedVal)).tag == TAG_NULL {
        std::ptr::write(dst, TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 });
    } else {
        let new = *(src as *const TaggedVal);
        retain_tagged_payload_pub(&new);
        std::ptr::write(dst, TaggedVal { tag: new.tag, _pad: [0; 7], payload: new.payload });
    }
}

/// Store `src` (a BORROWED `TaggedVal*`, null = Null) into the inline tagged slot `slot`: the slot
/// takes its own reference to the payload (retain) and releases whatever it held before. Used for
/// both initialisation (the slot is zeroed = Null, so the release is a no-op) and later writes.
/// `src` may alias the slot's own current value: the new payload is retained BEFORE the old one is
/// released.
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_slot_set(slot: *mut u8, src: *const u8) {
    use crate::tagged::{release_tagged_payload_pub, retain_tagged_payload_pub, TaggedVal, TAG_NULL};
    let dst = slot as *mut TaggedVal;
    let old = *dst;
    if src.is_null() || (*(src as *const TaggedVal)).tag == TAG_NULL {
        *dst = TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 };
    } else {
        let new = *(src as *const TaggedVal);
        retain_tagged_payload_pub(&new);
        *dst = TaggedVal { tag: new.tag, _pad: [0; 7], payload: new.payload };
    }
    release_tagged_payload_pub(&old);
}

/// Release the heap payload a tagged slot held before an inline store overwrote it: the slot's old
/// `tag` and `payload`, read before the write. Scalar tags are a no-op.
#[no_mangle]
pub unsafe extern "C" fn lin_tagged_payload_release(tag: u64, payload: u64) {
    use crate::tagged::{release_tagged_payload_pub, TaggedVal};
    release_tagged_payload_pub(&TaggedVal { tag: tag as u8, _pad: [0; 7], payload });
}

/// True when two NAMED descriptors describe the SAME layout: same field count and, per name, the same
/// struct-relative offset and kind, with nested descriptors the same in turn, in whatever order the
/// rows are listed. Pointer equality
/// is the fast path (a compiler-emitted descriptor is one global per layout); the content walk covers
/// a descriptor built at run time or emitted by another module. Used to decide that a boxed record
/// IS already a value of the target type, so it is aliased (retained), not projected into a copy.
pub unsafe fn named_desc_same(a: *const u8, b: *const u8) -> bool {
    if a == b {
        return true;
    }
    // A loop over the records of another module asks about one pair again and again. Named
    // descriptors are never freed, so a pair that once compared equal stays so.
    LAST_SAME.with(|last| {
        if last.get() == (a, b) {
            return true;
        }
        let same = same_slots(a, b, false);
        if same {
            last.set((a, b));
        }
        same
    })
}

thread_local! {
    static LAST_SAME: std::cell::Cell<(*const u8, *const u8)> =
        const { std::cell::Cell::new((std::ptr::null(), std::ptr::null())) };
}

/// [`named_desc_same`]; with `typed`, the caller's static types already relate the two records, so
/// only where the fields are matters and a tagged slot, which describes itself, always agrees.
unsafe fn same_slots(a: *const u8, b: *const u8, typed: bool) -> bool {
    same_slots_assuming(a, b, typed, &mut Vec::new())
}

/// `assumed` holds the pairs already met: the descriptors of a recursive record form a cycle, which
/// one spelling may close sooner than another, and a pair met again agrees unless some other row
/// differs. Every row has to agree, so a pair is never taken back.
unsafe fn same_slots_assuming(
    a: *const u8,
    b: *const u8,
    typed: bool,
    assumed: &mut Vec<(*const u8, *const u8)>,
) -> bool {
    if a == b || assumed.contains(&(a, b)) {
        return true;
    }
    if a.is_null() || b.is_null() {
        return false;
    }
    let count = |d: *const u8| u32::from_le_bytes([*d, *d.add(1), *d.add(2), *d.add(3)]) as usize;
    let n = count(a);
    if n != count(b) {
        return false;
    }
    let (mut ca, mut cb) = (8usize, 8usize);
    for _ in 0..n {
        let (oa, ka, na, name_a, next_a) = read_named_field(a, ca);
        let mut row = read_named_field(b, cb);
        cb = row.4;
        if row.3 != name_a {
            let mut at = 8usize;
            for _ in 0..n {
                row = read_named_field(b, at);
                at = row.4;
                if row.3 == name_a {
                    break;
                }
            }
        }
        let (ob, kb, nb, name_b, _) = row;
        ca = next_a;
        if oa != ob || ka != kb || name_a != name_b {
            return false;
        }
        // Every tagged field shares one NKIND, whatever its static type (`Int32 | Null`, `AnyVal`,
        // `String | Null`, a function). A union row states its shape, and one type may have several,
        // one per spelling; without a shape the descriptor cannot tell them apart, so the records are
        // not proven the same type here (they are copied, not aliased).
        if ka == NKIND_TAGGED {
            if !typed && !crate::view::shapes_of_one_type(na.cast(), nb.cast()) {
                return false;
            }
            continue;
        }
        // A list or map row's nested slot is the field's shape, which is no part of the layout: a
        // parsed record states none.
        if ka == lin_common::tags::NKIND_ARRAY || ka == lin_common::tags::NKIND_MAP {
            continue;
        }
        // A sum-typed row's nested slot is the sum's projector FUNCTION (not a descriptor): same type
        // iff the same function. Never walk it as a descriptor.
        if ka == NKIND_SUMNODE {
            if na != nb {
                return false;
            }
            continue;
        }
        // Only a record row's nested slot is a descriptor: a literal type's row holds its shape. The
        // pair is recorded only once there is one to follow, so comparing two flat records allocates
        // nothing.
        if ka == lin_common::tags::NKIND_SEALED && na != nb {
            if !assumed.contains(&(a, b)) {
                assumed.push((a, b));
            }
            if !same_slots_assuming(na, nb, typed, assumed) {
                return false;
            }
        }
    }
    true
}

/// Whether `arr` is a sealed-record array that generated code may index as one of `expected`
/// records, without rebuilding it. `typed` is set when the static types of the two relate the
/// records, so that only where the fields are remains to be checked.
///
/// # Safety
/// `arr` is null or a `LinArray`, `expected` a named descriptor.
#[no_mangle]
pub unsafe extern "C" fn lin_packed_array_holds(arr: *const crate::array::LinArray, expected: *const u8, typed: u8) -> u8 {
    let packed = !arr.is_null() && matches!((*arr).elem_tag, crate::array::SEALED_ARRAY_TAG | crate::array::SEALED_PTR_ARRAY_TAG);
    if !packed {
        return 0;
    }
    let actual = (*arr).elem_named_desc;
    ((typed != 0 && actual.is_null()) || same_slots(actual, expected, typed != 0)) as u8
}

/// Whether two NAMED descriptors of one layout list their fields in the same order, and so print and
/// serialise a record alike.
pub(crate) unsafe fn named_desc_same_order(a: *const u8, b: *const u8) -> bool {
    if a == b {
        return true;
    }
    if a.is_null() || b.is_null() {
        return false;
    }
    let count = |d: *const u8| (d as *const u32).read_unaligned();
    let n = count(a);
    if n != count(b) {
        return false;
    }
    let (mut ca, mut cb) = (8usize, 8usize);
    (0..n).all(|_| {
        let (_, _, _, name_a, next_a) = read_named_field(a, ca);
        let (_, _, _, name_b, next_b) = read_named_field(b, cb);
        (ca, cb) = (next_a, next_b);
        name_a == name_b
    })
}

/// The first field of `expected` that `actual` does not hold at the same offset and kind.
unsafe fn misplaced_field(actual: *const u8, expected: *const u8) -> Option<&'static str> {
    let count = |d: *const u8| (d as *const u32).read_unaligned();
    let mut want = 8usize;
    (0..count(expected)).find_map(|_| {
        let (offset, nkind, _, name, next) = read_named_field(expected, want);
        want = next;
        let mut at = 8usize;
        let found = (0..count(actual)).any(|_| {
            let row = read_named_field(actual, at);
            at = row.4;
            row.3 == name && row.0 == offset && row.1 == nkind
        });
        (!found).then_some(name)
    })
}

/// `LIN_VERIFY_LAYOUT` (see `docs/COMPILER.md`): generated code is about to use a record at the
/// offsets of `expected`.
///
/// # Safety
/// `rec` is null or a sealed record, `expected` a named descriptor.
#[no_mangle]
pub unsafe extern "C" fn lin_verify_record_layout(rec: *const u8, expected: *const u8) {
    if rec.is_null() {
        return;
    }
    let actual = *(rec.add(16) as *const *const u8);
    if actual.is_null() {
        return;
    }
    if let Some(field) = misplaced_field(actual, expected) {
        eprintln!("LAYOUT VIOLATION: `{field}` of a record is not where the code reading it expects");
        std::process::abort();
    }
}

/// [`lin_verify_record_layout`] for the elements of a sealed-record array.
///
/// # Safety
/// `arr` is null or a `LinArray`, `expected` a named descriptor.
#[no_mangle]
pub unsafe extern "C" fn lin_verify_array_layout(arr: *const crate::array::LinArray, expected: *const u8) {
    if arr.is_null() || !matches!((*arr).elem_tag, crate::array::SEALED_ARRAY_TAG | crate::array::SEALED_PTR_ARRAY_TAG) {
        return;
    }
    let actual = (*arr).elem_named_desc;
    if actual.is_null() {
        return;
    }
    if let Some(field) = misplaced_field(actual, expected) {
        eprintln!("LAYOUT VIOLATION: `{field}` of a list element is not where the code reading it expects");
        std::process::abort();
    }
}

/// C entry point of `named_desc_same` for generated code (non-zero = same layout).
#[no_mangle]
pub unsafe extern "C" fn lin_named_desc_same(a: *const u8, b: *const u8) -> u8 {
    named_desc_same(a, b) as u8
}

/// Structural equality of two packed records that carry the same named descriptor, read straight off the
/// slots (no map, no boxes). `None` when the pair cannot be decided this way (different layouts, or a slot kind
/// that needs the dynamic compare: an array, map, sum node or tagged slot), so the caller falls back to the
/// materialising path. Every slot kind is compared exactly as the boxed path does: integers by value (the same
/// descriptor means the same width on both sides), floats with `==` (so NaN is unequal to itself), strings by
/// content, nested records recursively, a null heap slot equal only to a null heap slot.
#[inline(always)]
pub(crate) unsafe fn records_eq_same_layout(a: *const u8, b: *const u8) -> Option<bool> {
    if a.is_null() || b.is_null() {
        return None;
    }
    let da = *((a.add(16)) as *const *const u8);
    let db = *((b.add(16)) as *const *const u8);
    if da.is_null() || db.is_null() || (da != db && !named_desc_same(da, db)) {
        return None;
    }
    fields_eq_with_desc(da, a, b)
}

/// [`records_eq_same_layout`] for two structs already known to share `desc`. `a` and `b` are
/// struct-relative base pointers (an inline array element passes its payload minus `SEALED_HEADER`).
pub(crate) unsafe fn fields_eq_with_desc(da: *const u8, a: *const u8, b: *const u8) -> Option<bool> {
    let mut verdict = Some(true);
    record_walk_fields(da, |_, offset, nkind, _| {
        if verdict != Some(true) {
            return;
        }
        let sa = a.add(offset as usize);
        let sb = b.add(offset as usize);
        let eq = match NKind::from_u32(nkind) {
            Some(NKind::Int32) | Some(NKind::UInt32) => Some(*(sa as *const u32) == *(sb as *const u32)),
            Some(NKind::Int64) | Some(NKind::UInt64) => Some(*(sa as *const u64) == *(sb as *const u64)),
            Some(NKind::Int16) | Some(NKind::UInt16) => Some(*(sa as *const u16) == *(sb as *const u16)),
            Some(NKind::Int8) | Some(NKind::UInt8) => Some(*sa == *sb),
            Some(NKind::Bool) => Some((*sa != 0) == (*sb != 0)),
            Some(NKind::Float64) => Some(*(sa as *const f64) == *(sb as *const f64)),
            Some(NKind::Float32) => Some(*(sa as *const f32) == *(sb as *const f32)),
            Some(NKind::Str) => {
                let pa = *(sa as *const *const crate::string::LinString);
                let pb = *(sb as *const *const crate::string::LinString);
                if pa.is_null() || pb.is_null() {
                    Some(pa.is_null() && pb.is_null())
                } else {
                    Some(crate::string::lin_string_eq(pa, pb))
                }
            }
            Some(NKind::Sealed) => {
                let pa = *(sa as *const *const u8);
                let pb = *(sb as *const *const u8);
                if pa.is_null() || pb.is_null() {
                    Some(pa.is_null() && pb.is_null())
                } else {
                    nested_records_eq(pa, pb)
                }
            }
            _ => None,
        };
        verdict = eq;
    });
    verdict
}

#[inline]
fn hash_mix(h: u64, x: u64) -> u64 {
    (h ^ x).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29)
}

// Out of line, to keep what the guard needs out of the comparison and hash of flat records.
#[inline(never)]
unsafe fn nested_records_eq(a: *const u8, b: *const u8) -> Option<bool> {
    crate::deep::walk_into_if(crate::deep::record_nests(a), a as usize, b as usize, || records_eq_same_layout(a, b))
}

#[inline(never)]
unsafe fn nested_record_hash(record: *const u8) -> Option<u64> {
    let nests = crate::deep::record_nests(record);
    crate::deep::walk_into_if(nests, record as usize, crate::deep::HASH, || record_hash_same_layout(record))
}

/// Structural hash of a headed record, consistent with [`records_eq_same_layout`]: records that
/// compare equal hash equal (`-0.0` hashes as `0.0`; a `NaN` record never compares equal so its
/// hash is irrelevant). `None` for a slot kind the typed equality cannot decide (array, map, sum
/// node, tagged), so the caller keeps its dynamic path.
pub(crate) unsafe fn record_hash_same_layout(rec: *const u8) -> Option<u64> {
    if rec.is_null() {
        return None;
    }
    let desc = *((rec.add(16)) as *const *const u8);
    if desc.is_null() {
        return None;
    }
    fields_hash_with_desc(desc, rec)
}

/// [`record_hash_same_layout`] for a struct whose descriptor is already known (`rec` is the
/// struct-relative base pointer).
#[inline(never)]
pub(crate) unsafe fn fields_hash_with_desc(desc: *const u8, rec: *const u8) -> Option<u64> {
    let mut h: Option<u64> = Some(0x2545_F491_4F6C_DD1D);
    record_walk_fields(desc, |_, offset, nkind, _| {
        let Some(acc) = h else { return };
        let slot = rec.add(offset as usize);
        h = match NKind::from_u32(nkind) {
            Some(NKind::Int32) | Some(NKind::UInt32) => Some(hash_mix(acc, *(slot as *const u32) as u64)),
            Some(NKind::Int64) | Some(NKind::UInt64) => Some(hash_mix(acc, *(slot as *const u64))),
            Some(NKind::Int16) | Some(NKind::UInt16) => Some(hash_mix(acc, *(slot as *const u16) as u64)),
            Some(NKind::Int8) | Some(NKind::UInt8) => Some(hash_mix(acc, *slot as u64)),
            Some(NKind::Bool) => Some(hash_mix(acc, (*slot != 0) as u64)),
            Some(NKind::Float64) => {
                let f = *(slot as *const f64);
                Some(hash_mix(acc, if f == 0.0 { 0 } else { f.to_bits() }))
            }
            Some(NKind::Float32) => {
                let f = *(slot as *const f32);
                Some(hash_mix(acc, if f == 0.0 { 0 } else { f.to_bits() as u64 }))
            }
            Some(NKind::Str) => {
                let p = *(slot as *const *const crate::string::LinString);
                if p.is_null() {
                    Some(hash_mix(acc, 0x5bd1_e995))
                } else {
                    Some(hash_mix(acc, crate::string::LinString::get_or_init_hash(p)))
                }
            }
            Some(NKind::Sealed) => {
                let p = *(slot as *const *const u8);
                if p.is_null() {
                    Some(hash_mix(acc, 0x27d4_eb2f))
                } else {
                    nested_record_hash(p).map(|n| hash_mix(acc, n))
                }
            }
            _ => None,
        };
    });
    h
}

/// Walk every field in a named descriptor, invoking `f(name_bytes, offset, nkind, nested_desc)`
/// once per field in descriptor order. `named_desc` may be NULL (→ no iterations).
///
/// The descriptor blob layout (see SEALED_HEADER docs):
///   `[u32 count | u32 pad | {u32 offset, u32 nkind, u64 nested_ptr, u16 name_len, name_bytes,
///     pad-to-8} * count]`
///
/// `offset` is struct-relative (includes the SEALED_HEADER), matching the convention of
/// `lin_record_get_field` and `sealed_elem_payload_to_record_box`.
#[inline(always)]
pub(crate) unsafe fn record_walk_fields(
    named_desc: *const u8,
    mut f: impl FnMut(&[u8], u32, u32, *const u8),
) {
    if named_desc.is_null() {
        return;
    }
    let field_count = u32::from_le_bytes([
        *named_desc, *named_desc.add(1), *named_desc.add(2), *named_desc.add(3),
    ]) as usize;
    let mut cur = 8usize;
    for _ in 0..field_count {
        let (offset, nkind, nested, name, next) = read_named_field(named_desc, cur);
        cur = next;
        f(name.as_bytes(), offset, nkind, nested);
    }
}

/// A record with more fields than this gets a hashed index of its names (see [`index_named_rows`]).
const UNINDEXED_FIELDS: usize = 16;

/// Append a hashed index of the field names to a NamedDesc blob of more than [`UNINDEXED_FIELDS`]
/// rows, and record its offset in the header pad word, whose low bit is codegen's immutability mark.
/// Layout: `[u32 mask | u32 row_offset * (mask + 1)]`, open addressing on the name hash, 0 = empty.
/// Offsets are relative to the blob, which stays position independent and is never written again, so
/// threads can share it.
pub(crate) fn index_named_rows(b: &mut Vec<u8>) {
    let word = |b: &[u8], at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    let count = word(b, 0) as usize;
    if count <= UNINDEXED_FIELDS {
        return;
    }
    let mask = (count * 2).next_power_of_two() - 1;
    let mut slots = vec![0u32; mask + 1];
    let mut row = 8usize;
    for _ in 0..count {
        let len = word(b, row + 20) as usize;
        let mut at = lin_common::hash::hash_word(&b[row + 32..row + 32 + len]) as usize & mask;
        while slots[at] != 0 {
            at = (at + 1) & mask;
        }
        slots[at] = row as u32;
        row = (row + 32 + len + 7) & !7;
    }
    debug_assert_eq!(row, b.len());
    b[4..8].copy_from_slice(&(row as u32).to_le_bytes());
    b.extend_from_slice(&(mask as u32).to_le_bytes());
    for s in slots {
        b.extend_from_slice(&s.to_le_bytes());
    }
}

/// The record's field names, as a fault message lists them.
pub(crate) unsafe fn record_field_names(record: *const u8) -> String {
    let named_desc = *((record.add(16)) as *const *const u8);
    if named_desc.is_null() {
        return String::new();
    }
    let count = (named_desc as *const u32).read_unaligned() as usize;
    let mut cur = 8usize;
    let mut names = String::new();
    for _ in 0..count {
        let (_, _, _, name, next) = read_named_field(named_desc, cur);
        if !names.is_empty() {
            names.push_str(", ");
        }
        names.push('`');
        names.push_str(name);
        names.push('`');
        cur = next;
    }
    names
}

/// The `(offset, nkind, nested)` row of the field named `key` in a NamedDesc.
#[inline(always)]
pub(crate) unsafe fn record_find_field(named_desc: *const u8, key: &[u8]) -> Option<(u32, u32, *const u8)> {
    if named_desc.is_null() {
        return None;
    }
    let index = (named_desc.add(4) as *const u32).read_unaligned() & !(1 | LAYOUT_WRITTEN);
    if index != 0 {
        return find_indexed_field(named_desc, named_desc.add(index as usize), key);
    }
    let field_count = u32::from_le_bytes([
        *named_desc, *named_desc.add(1), *named_desc.add(2), *named_desc.add(3),
    ]) as usize;
    let mut cur = 8usize;
    for _ in 0..field_count {
        let (offset, nkind, nested, name, next) = read_named_field(named_desc, cur);
        if name.as_bytes() == key {
            return Some((offset, nkind, nested));
        }
        cur = next;
    }
    None
}

#[inline(never)]
unsafe fn find_indexed_field(named_desc: *const u8, index: *const u8, key: &[u8]) -> Option<(u32, u32, *const u8)> {
    let mask = (index as *const u32).read_unaligned() as usize;
    let mut at = lin_common::hash::hash_word(key) as usize & mask;
    loop {
        let row = (index.add(4 + at * 4) as *const u32).read_unaligned() as usize;
        if row == 0 {
            return None;
        }
        let (offset, nkind, nested, name, _) = read_named_field(named_desc, row);
        if name.as_bytes() == key {
            return Some((offset, nkind, nested));
        }
        at = (at + 1) & mask;
    }
}

/// A scalar field's value, as its slot holds it.
enum Scalar {
    Int(i64),
    UInt64(u64),
    Float(f64),
}

/// The scalar field `key` of the TAG_RECORD struct `sealed`, or `None` when it is missing or holds
/// no scalar.
unsafe fn record_scalar(sealed: *const u8, key: *const crate::string::LinString) -> Option<Scalar> {
    use crate::tagged::{TaggedVal, TAG_BOOL, TAG_FLOAT32, TAG_FLOAT64, TAG_INT32, TAG_NULL, TAG_UINT64};
    if sealed.is_null() || key.is_null() {
        return None;
    }
    let named_desc = *((sealed.add(16)) as *const *const u8);
    if named_desc.is_null() {
        return None;
    }
    let key_bytes = std::slice::from_raw_parts((*key).data.as_ptr(), (*key).len as usize);
    let (offset, nkind, _nested) = record_find_field(named_desc, key_bytes)?;
    let slot = sealed.add(offset as usize);
    if nkind == NKIND_TAGGED {
        let tv = &*(slot as *const TaggedVal);
        return Some(match tv.tag {
            TAG_NULL => return None,
            TAG_INT32 => Scalar::Int(tv.payload as i32 as i64),
            TAG_BOOL => Scalar::Int((tv.payload != 0) as i64),
            TAG_FLOAT64 => Scalar::Float(f64::from_bits(tv.payload)),
            TAG_FLOAT32 => Scalar::Float(f32::from_bits(tv.payload as u32) as f64),
            TAG_UINT64 => Scalar::UInt64(tv.payload),
            _ => Scalar::Int(tv.payload as i64),
        });
    }
    Some(match NKind::from_u32(nkind)? {
        NKind::Int32 => Scalar::Int(*(slot as *const i32) as i64),
        NKind::Int64 => Scalar::Int(*(slot as *const i64)),
        NKind::UInt64 => Scalar::UInt64(*(slot as *const u64)),
        NKind::UInt32 => Scalar::Int(*(slot as *const u32) as i64),
        NKind::UInt16 => Scalar::Int(*(slot as *const u16) as i64),
        NKind::UInt8 => Scalar::Int(*(slot as *const u8) as i64),
        NKind::Int16 => Scalar::Int(*(slot as *const i16) as i64),
        NKind::Int8 => Scalar::Int(*(slot as *const i8) as i64),
        NKind::Float64 => Scalar::Float(*(slot as *const f64)),
        NKind::Float32 => Scalar::Float(*(slot as *const f32) as f64),
        NKind::Bool => Scalar::Int(*(slot as *const u8) as i64),
        NKind::Str | NKind::Array | NKind::Sealed | NKind::Map | NKind::SumNode | NKind::Tagged => return None,
    })
}

/// Look up one field by name in a TAG_RECORD struct and return it as an integer, or 0 when it is
/// missing or null. A float is converted.
#[no_mangle]
pub unsafe extern "C" fn lin_record_read_i64(
    sealed: *const u8,
    key: *const crate::string::LinString,
) -> i64 {
    match record_scalar(sealed, key) {
        Some(Scalar::Int(n)) => n,
        Some(Scalar::UInt64(n)) => n as i64,
        Some(Scalar::Float(f)) if f < 0.0 => f as i64,
        Some(Scalar::Float(f)) => f as u64 as i64,
        None => 0,
    }
}

/// Look up one field by name in a TAG_RECORD struct and return it as a float, or 0 when it is
/// missing or null. An integer is converted.
#[no_mangle]
pub unsafe extern "C" fn lin_record_read_f64(
    sealed: *const u8,
    key: *const crate::string::LinString,
) -> f64 {
    match record_scalar(sealed, key) {
        Some(Scalar::Int(n)) => n as f64,
        Some(Scalar::UInt64(n)) => n as f64,
        Some(Scalar::Float(f)) => f,
        None => 0.0,
    }
}

/// Unboxed pointer read: look up one heap-pointer field by name in a TAG_RECORD sealed struct,
/// RETAIN the inner pointer (+1 rc), and return the raw pointer. Returns null for missing/null
/// fields. No TaggedVal box is allocated — faster than `lin_record_get_field` + `lin_unbox_ptr`
/// + `lin_rc_retain` + `lin_tagged_release` for String/Array/Map/Sealed fields.
#[no_mangle]
pub unsafe extern "C" fn lin_record_read_ptr_retain(
    sealed: *const u8,
    key: *const crate::string::LinString,
) -> *mut u8 {
    if sealed.is_null() || key.is_null() {
        return std::ptr::null_mut();
    }
    let named_desc = *((sealed.add(16)) as *const *const u8);
    if named_desc.is_null() {
        return std::ptr::null_mut();
    }
    let key_bytes = std::slice::from_raw_parts((*key).data.as_ptr(), (*key).len as usize);
    let Some((offset, nkind, _nested)) = record_find_field(named_desc, key_bytes) else {
        return std::ptr::null_mut();
    };
    let mut result: *mut u8 = std::ptr::null_mut();
    'read: {
    let slot = sealed.add(offset as usize);
    if nkind == NKIND_TAGGED {
        // A tagged source field read into a pointer target: the payload pointer, retained by tag.
        use crate::tagged::{TaggedVal, TAG_ARRAY, TAG_FUNCTION, TAG_MAP, TAG_RECORD, TAG_STR};
        let tv = &*(slot as *const TaggedVal);
        if matches!(tv.tag, TAG_STR | TAG_ARRAY | TAG_MAP | TAG_RECORD | TAG_FUNCTION) && tv.payload != 0 {
            crate::tagged::retain_tagged_payload_pub(tv);
            result = tv.payload as *mut u8;
        }
        break 'read;
    }
    let p = *(slot as *const *mut u8);
    if p.is_null() {
        break 'read;
    }
    match NKind::from_u32(nkind) {
        Some(NKind::Str | NKind::Array | NKind::Map | NKind::Sealed) => {
            crate::memory::lin_rc_retain(p as *mut u32);
            result = p;
        }
        Some(NKind::SumNode) => {
            // SumNode: materialize to a LinMap* for the caller (same as box_field_value).
            let sum_map = crate::sumnode::lin_sumnode_materialize(p);
            result = sum_map;
        }
        Some(NKind::Int32 | NKind::Int64 | NKind::UInt64 | NKind::Float64 | NKind::Float32 | NKind::Bool | NKind::UInt32 | NKind::UInt16 | NKind::UInt8 | NKind::Int16 | NKind::Int8 | NKind::Tagged) | None => {}
    }
    }
    result
}

/// Stage 6a: look up one field by name in a TAG_RECORD sealed struct and return an OWNED +1
/// TaggedVal* for that field (or null for a missing/null field).
#[no_mangle]
pub unsafe extern "C" fn lin_record_get_field(sealed: *const u8, key: *const crate::string::LinString) -> *mut u8 {
    if sealed.is_null() || key.is_null() {
        return std::ptr::null_mut();
    }
    let named_desc = *((sealed.add(16)) as *const *const u8);
    if named_desc.is_null() {
        return std::ptr::null_mut();
    }
    let key_bytes = std::slice::from_raw_parts((*key).data.as_ptr(), (*key).len as usize);
    record_get_field_bytes(sealed, key_bytes)
}

/// [`lin_record_get_field`] keyed by raw bytes (no `LinString` needed): an OWNED +1 box, or null.
pub unsafe fn record_get_field_bytes(sealed: *const u8, key_bytes: &[u8]) -> *mut u8 {
    record_get_field_found(sealed, key_bytes).1
}

/// [`record_get_field_bytes`] that also reports whether the key is a declared field of the record
/// (a null result is then the field's `null` value; otherwise the key is absent).
pub unsafe fn record_get_field_found(sealed: *const u8, key_bytes: &[u8]) -> (bool, *mut u8) {
    if sealed.is_null() {
        return (false, std::ptr::null_mut());
    }
    let named_desc = *((sealed.add(16)) as *const *const u8);
    record_get_field_found_desc(sealed, named_desc, key_bytes)
}

/// [`record_get_field_found`] over an explicit NamedDesc, for a base pointer that does not carry its
/// descriptor at offset 16 (a sum node, whose variant descriptor is found through its `SumDesc`).
pub unsafe fn record_get_field_found_desc(sealed: *const u8, named_desc: *const u8, key_bytes: &[u8]) -> (bool, *mut u8) {
    if sealed.is_null() || named_desc.is_null() {
        return (false, std::ptr::null_mut());
    }
    match record_find_field(named_desc, key_bytes) {
        Some((offset, nkind, nested)) => (true, box_field_value(sealed, offset, nkind, nested)),
        None => (false, std::ptr::null_mut()),
    }
}

/// Dynamic-key WRITE into a packed record: `rec[k] = v` where `k` is not a compile-time literal.
/// Finds the field named `key` and stores `val` (a borrowed `TaggedVal*`) converted to the field's
/// slot kind: the old heap value is released, the new one retained (the box keeps its own
/// reference). An unknown key is a no-op (a record can never gain a field).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_record_set_field(
    sealed: *mut u8,
    key: *const crate::string::LinString,
    val: *const u8,
    loc: *const crate::string::LinString,
) {
    if sealed.is_null() || key.is_null() {
        return;
    }
    let named_desc = *((sealed.add(16)) as *const *const u8);
    if named_desc.is_null() {
        return;
    }
    let key_bytes = std::slice::from_raw_parts((*key).data.as_ptr(), (*key).len as usize);
    record_set_field_desc(sealed, named_desc, key_bytes, val, loc);
}

/// A value written into a record sealed because a global holds it is sealed too: every thread can
/// reach the record, so the value must not carry a plain refcount.
#[cfg(feature = "shared-rc")]
pub(crate) unsafe fn seal_stored_into_global_record(rec: *const u8, val: *const u8) {
    if crate::frozen::is_shared_rc(crate::string::rc_peek(rec as *const u32)) && !val.is_null() {
        let tv = val as *const crate::tagged::TaggedVal;
        crate::frozen::immortalize_stored((*tv).tag, (*tv).payload);
    }
}

/// [`lin_record_set_field`] over an explicit NamedDesc (see [`record_get_field_found_desc`]).
pub unsafe fn record_set_field_desc(
    sealed: *mut u8,
    named_desc: *const u8,
    key_bytes: &[u8],
    val: *const u8,
    loc: *const crate::string::LinString,
) {
    immut_check_desc(named_desc);
    if *((sealed as *const u32).add(1)) & READ_ONLY_BIT != 0 {
        crate::view::fault_read_only_record_at(sealed);
    }
    #[cfg(feature = "shared-rc")]
    seal_stored_into_global_record(sealed, val);
    // The kind of the target row (and its slot offset) decides how to store.
    let Some((offset, nkind, nested)) = record_find_field(named_desc, key_bytes) else {
        let mut m = String::from("Runtime error: cannot add the field `");
        m.push_str(&String::from_utf8_lossy(key_bytes));
        m.push_str("` to a record: a record has a fixed set of fields. Declare the field in a type and, for parsed data, decode into it with `T.fromJson(value)`");
        crate::fault::runtime_fault_at(loc, &m);
    };
    let slot = sealed.add(offset as usize);
    let null = crate::tagged::TaggedVal { tag: crate::tagged::TAG_NULL, _pad: [0; 7], payload: 0 };
    let given = if val.is_null() { &null } else { &*(val as *const crate::tagged::TaggedVal) };
    let end = crate::decode::EndConversion;
    let converted = crate::shape::conform_row(named_desc, key_bytes, nkind, nested, given);
    drop(end);
    let converted = match converted {
        Ok(converted) => converted,
        Err(crate::shape::Misfit::Value(detail) | crate::shape::Misfit::Field(_, detail)) => {
            crate::shape::Misfit::Field(String::from_utf8_lossy(key_bytes).into_owned(), detail).fault_at("record", loc)
        }
    };
    let val = converted.as_ref().map_or(val, |c| &c.0 as *const crate::tagged::TaggedVal as *const u8);
    if nkind == lin_common::tags::NKIND_SUMNODE && given.tag == crate::tagged::TAG_NULL {
        let mut m = String::from("Runtime error: cannot write null to the sum-typed record field `");
        m.push_str(&String::from_utf8_lossy(key_bytes));
        m.push('`');
        crate::fault::runtime_fault_at(loc, &m);
    }
    if nkind == NKIND_TAGGED {
        lin_tagged_slot_set(slot, val);
        return;
    }
    // Pack into scratch (no slot is wider than 8 bytes), then swap it in after releasing the old value.
    let mut scratch = 0u64;
    let new_row = std::ptr::addr_of_mut!(scratch) as *mut u8;
    pack_named_field(new_row, nkind, nested, val as *const crate::tagged::TaggedVal);
    let (size, _align) = lin_common::tags::nkind_size_align(nkind);
    match NKind::from_u32(nkind) {
        Some(NKind::Str) => crate::string::lin_string_release(*(slot as *const *mut crate::string::LinString)),
        Some(NKind::Array) => crate::array::lin_array_release(*(slot as *const *mut crate::array::LinArray)),
        Some(NKind::Map) => crate::map::lin_map_release(*(slot as *const *mut crate::map::LinMap)),
        Some(NKind::Sealed) => {
            let p = *(slot as *const *mut u8);
            if !p.is_null() { lin_sealed_release_self(p) }
        }
        Some(NKind::SumNode) => {
            let p = *(slot as *const *mut u8);
            if !p.is_null() { crate::sumnode::lin_sumnode_release_self(p) }
            // A node built by the pack is new to the record.
            #[cfg(feature = "shared-rc")]
            if crate::frozen::is_shared_rc(crate::string::rc_peek(sealed as *const u32)) {
                crate::frozen::immortalize_stored(crate::tagged::TAG_SUMNODE, scratch);
            }
        }
        // scalars hold nothing; a tagged slot was handled above
        Some(NKind::Int32 | NKind::Int64 | NKind::UInt64 | NKind::Float64 | NKind::Float32 | NKind::Bool | NKind::UInt32 | NKind::UInt16 | NKind::UInt8 | NKind::Int16 | NKind::Int8 | NKind::Tagged) | None => {}
    }
    std::ptr::copy_nonoverlapping(new_row, slot, size as usize);
}



#[cfg(test)]
mod named_desc_tests {
    //! PERFORMANCE.md § Representation is determined by the type: exercise `lin_array_get_tagged`'s 0xFE materialize-on-read
    //! branch. The gate is scalar-only, so no corpus `.lin` program drives a 0xFE array through the
    //! DYNAMIC boxed reader yet — these tests hand-build a 0xFE `LinArray` + a NAMED descriptor (the
    //! exact byte layout `Codegen::sealed_named_descriptor` emits) and assert get_tagged returns a
    //! correct keyed object that is RC-balanced (run under ASan to judge UAF/leak).

    use super::*;
    use crate::tagged::{TAG_MAP, TAG_INT32, TAG_STR, TAG_FLOAT64, TAG_RECORD};

    fn named_desc(names: &[String]) -> &'static [u8] {
        let mut b = Vec::new();
        b.extend_from_slice(&(names.len() as u32).to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        for (i, name) in names.iter().enumerate() {
            push_named_row(&mut b, (SEALED_HEADER + 4 * i) as u32, NKIND_INT32, 0, name);
        }
        index_named_rows(&mut b);
        leak_descriptor(b)
    }

    /// Looking up every field of a large record reads a bounded number of rows per lookup.
    #[test]
    fn large_records_are_looked_up_through_an_index() {
        for count in [UNINDEXED_FIELDS, UNINDEXED_FIELDS + 1, 1000, 20_000] {
            let names: Vec<String> = (0..count).map(|i| format!("k{i}")).collect();
            let desc = named_desc(&names).as_ptr();
            let pad = unsafe { (desc.add(4) as *const u32).read_unaligned() };
            assert_eq!(pad != 0, count > UNINDEXED_FIELDS);
            ROWS_READ.with(|n| n.set(0));
            for (i, name) in names.iter().enumerate() {
                let found = unsafe { record_find_field(desc, name.as_bytes()) };
                assert_eq!(found.map(|f| f.0 as usize), Some(SEALED_HEADER + 4 * i));
            }
            for miss in ["", "k", "k-1", "zz"] {
                assert!(unsafe { record_find_field(desc, miss.as_bytes()) }.is_none());
            }
            if count > UNINDEXED_FIELDS {
                let read = ROWS_READ.with(|n| n.get());
                assert!(read < 3 * count, "{read} rows read for {count} lookups");
            }
        }
    }

    /// Build a NamedDesc byte blob matching `Codegen::sealed_named_descriptor`
    /// (`[u32 count | u32 pad | NamedField * count]`, see [`read_named_field`] for the row layout).
    /// Leaked into 8-aligned storage, like production descriptors (codegen rodata globals,
    /// `json.rs`'s leaked runtime blobs).
    pub(super) fn build_named_desc(fields: &[(&str, u32, u32, *const u8)]) -> &'static [u8] {
        super::leak_descriptor(build_named_desc_vec(fields))
    }

    /// Owned (freeable) variant of [`build_named_desc`].
    pub(super) fn build_named_desc_vec(fields: &[(&str, u32, u32, *const u8)]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&(fields.len() as u32).to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes()); // header pad → 8-byte header
        for (name, offset, nkind, nested) in fields {
            super::push_named_row(&mut b, *offset, *nkind, *nested as u64, name);
        }
        b
    }

    // SCALAR record P { x: Int32, y: Int32 }. Header 24, x@24, y@28, stride = 8.
    #[test]
    fn get_tagged_materializes_scalar_record() {
        unsafe {
            let named = build_named_desc(&[
                ("x", 24, NKIND_INT32, std::ptr::null()),
                ("y", 28, NKIND_INT32, std::ptr::null()),
            ]);
            let stride = 8u64;
            // Heap-only descriptor is NULL for a scalar-only record.
            let arr = crate::array::lin_sealed_array_alloc(4, stride, std::ptr::null(), named.as_ptr());
            // Push two elements by writing standalone structs and copying their payloads.
            for (xv, yv) in [(11i32, 22i32), (-3i32, 7i32)] {
                let st = lin_sealed_alloc(SEALED_HEADER + stride as usize, std::ptr::null(), std::ptr::null());
                *((st.add(24)) as *mut i32) = xv;
                *((st.add(28)) as *mut i32) = yv;
                crate::array::lin_sealed_array_push_struct(arr, st);
                lin_sealed_release_self(st);
            }
            // Read element 1 via the DYNAMIC boxed reader (the new 0xFE branch).
            let tv = crate::array::lin_array_get_tagged(arr, 1);
            assert!(!tv.is_null());
            // Stage 4c: 0xFE elements are now TAG_RECORD (lazy sealed struct), not TAG_MAP.
            assert_eq!((*tv).tag, TAG_RECORD);
            let sealed = (*tv).payload as *const u8;
            let kx = crate::string::lin_string_from_bytes(b"x".as_ptr(), 1);
            let ky = crate::string::lin_string_from_bytes(b"y".as_ptr(), 1);
            // lin_record_get_field returns an owned +1 TaggedVal* — must be released.
            let fx = lin_record_get_field(sealed, kx) as *const crate::tagged::TaggedVal;
            let fy = lin_record_get_field(sealed, ky) as *const crate::tagged::TaggedVal;
            assert!(!fx.is_null());
            assert!(!fy.is_null());
            assert_eq!((*fx).tag, TAG_INT32);
            assert_eq!((*fx).payload as i32, -3);
            assert_eq!((*fy).tag, TAG_INT32);
            assert_eq!((*fy).payload as i32, 7);
            crate::tagged::lin_tagged_release(fx as *mut u8);
            crate::tagged::lin_tagged_release(fy as *mut u8);
            crate::string::lin_string_release(kx);
            crate::string::lin_string_release(ky);
            // Caller owns the box: release it (frees the sealed struct — scalar, no heap fields).
            crate::tagged::lin_tagged_release(tv as *mut u8);
            // Array drop (scalar-only: just frees the buffer).
            crate::array::lin_array_release(arr);
        }
    }

    // HEAP-FIELD record R { name: String, n: Int32 }. Header 24, name@24 (8-byte ptr), n@32, stride 16.
    // Proves the materialized object takes its OWN +1 on the shared String (RC balance), and that
    // releasing both the box and the array frees the string exactly once.
    #[test]
    fn get_tagged_materializes_heap_field_record_rc_balanced() {
        unsafe {
            let named = build_named_desc(&[
                ("name", 24, NKIND_STRING, std::ptr::null()),
                ("n", 32, NKIND_INT32, std::ptr::null()),
            ]);
            // Heap-only descriptor: one heap field (name @ offset 24, KIND_STRING).
            let mut heap_desc = Vec::new();
            heap_desc.extend_from_slice(&1u32.to_le_bytes()); // count
            heap_desc.extend_from_slice(&24u32.to_le_bytes()); // offset
            heap_desc.extend_from_slice(&KIND_STRING.to_le_bytes()); // kind
            let stride = 16u64;
            let arr = crate::array::lin_sealed_array_alloc(4, stride, heap_desc.as_ptr(), named.as_ptr());
            // Construct one element: a standalone struct owning a +1 String.
            let s = crate::string::lin_string_from_bytes(b"hello".as_ptr(), 5);
            assert_eq!((*s).refcount, 1);
            let st = lin_sealed_alloc(SEALED_HEADER + stride as usize, heap_desc.as_ptr(), std::ptr::null());
            *((st.add(24)) as *mut *mut u8) = s as *mut u8; // struct owns the +1
            *((st.add(32)) as *mut i32) = 42;
            // BORROWED-source push: array retains each heap field (string rc -> 2).
            crate::array::lin_sealed_array_push_struct_retaining(arr, st);
            assert_eq!((*s).refcount, 2); // struct + array
            // Drop the standalone struct (releases its +1; string rc -> 1, owned only by the array).
            lin_sealed_release_self(st);
            assert_eq!((*s).refcount, 1);

            // DYNAMIC boxed read: Stage 4c returns TAG_RECORD (lazy sealed struct). The struct
            // takes its OWN +1 on the string (rc -> 2) so the packed buffer's reference is independent.
            let tv = crate::array::lin_array_get_tagged(arr, 0);
            // Stage 4c: 0xFE elements are now TAG_RECORD, not TAG_MAP.
            assert_eq!((*tv).tag, TAG_RECORD);
            assert_eq!((*s).refcount, 2); // array + materialized struct
            let sealed = (*tv).payload as *const u8;
            let kname = crate::string::lin_string_from_bytes(b"name".as_ptr(), 4);
            let kn = crate::string::lin_string_from_bytes(b"n".as_ptr(), 1);
            // lin_record_get_field returns owned +1 — retains the string (rc -> 3).
            let fname = lin_record_get_field(sealed, kname) as *const crate::tagged::TaggedVal;
            let fn_ = lin_record_get_field(sealed, kn) as *const crate::tagged::TaggedVal;
            assert!(!fname.is_null());
            assert!(!fn_.is_null());
            assert_eq!((*fname).tag, TAG_STR);
            let sptr = (*fname).payload as *const crate::string::LinString;
            assert_eq!((*sptr).as_str(), "hello");
            assert_eq!((*fn_).tag, TAG_INT32);
            assert_eq!((*fn_).payload as i32, 42);
            // Release field boxes: string rc -> 2.
            crate::tagged::lin_tagged_release(fname as *mut u8);
            crate::tagged::lin_tagged_release(fn_ as *mut u8);
            crate::string::lin_string_release(kname);
            crate::string::lin_string_release(kn);

            // Release the TAG_RECORD box -> frees the struct -> releases its string +1 (rc -> 1).
            crate::tagged::lin_tagged_release(tv as *mut u8);
            assert_eq!((*s).refcount, 1); // only the array now
            // Array drop -> release_sealed_array_elems walks the heap desc -> string rc -> 0, freed.
            crate::array::lin_array_release(arr);
            // (s is now freed; ASan verifies no leak/double-free.)
        }
    }

    // ----- WRITE direction: `pack_named_payload_from_map` through the dynamic/tagged sinks -----
    // Guards the map-value-fetch/push corruption fix — before it, lin_array_push blind-wrote
    // 16-byte TaggedVal slots into the stride-sized packed buffer (heap overflow at the 3rd
    // element) and lin_push_dyn silently dropped the element.

    /// Build a fresh LinMap `{ x: Int32(xv), y: Int32(yv) }` (rc = 1).
    unsafe fn make_map_xy(xv: i32, yv: i32) -> *mut crate::map::LinMap {
        use crate::tagged::TaggedVal;
        let map = crate::map::lin_map_alloc(2, crate::map::KEY_KIND_STRING);
        for (name, v) in [("x", xv), ("y", yv)] {
            let key = crate::string::lin_string_from_bytes(name.as_ptr(), name.len());
            let tv = TaggedVal { tag: TAG_INT32, _pad: [0; 7], payload: v as i64 as u64 };
            crate::map::map_store(map, key, &tv);
            crate::string::lin_string_release(key);
        }
        map
    }

    // Scalar record P { x: Int32, y: Int32 } pushed through BOTH dynamic write sinks, crossing the
    // initial-capacity growth boundary (the original crash fired on push #3 of a cap-4/stride-8
    // buffer because tagged 16-byte writes filled it after 2). Reads back via the packed elem ptr
    // AND the materializing boxed reader.
    #[test]
    fn dynamic_push_packs_into_sealed_array() {
        unsafe {
            use crate::tagged::TaggedVal;
            // Struct-relative offsets (24-byte SEALED_HEADER): x@payload0 → 24, y@payload4 → 28.
            let named = build_named_desc(&[
                ("x", 24, NKIND_INT32, std::ptr::null()),
                ("y", 28, NKIND_INT32, std::ptr::null()),
            ]);
            let arr = crate::array::lin_sealed_array_alloc(4, 8, std::ptr::null(), named.as_ptr());
            // 5 pushes via lin_push_dyn (RETAINING contract: the caller keeps its map ref).
            for i in 0..5i32 {
                let map = make_map_xy(i, i * 10);
                let tv = TaggedVal { tag: TAG_MAP, _pad: [0; 7], payload: map as u64 };
                crate::array::lin_push_dyn(arr, &tv);
                assert_eq!((*map).refcount, 1, "lin_push_dyn must not consume the caller's ref");
                crate::map::lin_map_release(map);
            }
            assert_eq!((*arr).len, 5);
            // Packed bytes are real field values at the element stride (not TaggedVal slots).
            let p = crate::array::lin_sealed_array_elem_ptr(arr, 4);
            assert_eq!(*(p as *const i32), 4);
            assert_eq!(*(p.add(4) as *const i32), 40);
            // lin_array_push (MOVE contract: consumes one transferred map ref).
            let map = make_map_xy(7, 8);
            crate::memory::lin_rc_retain(map as *mut u32); // the codegen-transferred +1 (rc -> 2)
            let cell: *mut crate::map::LinMap = map;
            crate::array::lin_array_push(arr, &cell as *const _ as *const u8, TAG_MAP);
            assert_eq!((*map).refcount, 1, "lin_array_push must consume exactly the transferred ref");
            crate::map::lin_map_release(map);
            // Roundtrip element 5 through the materializing boxed reader (Stage 4c: TAG_RECORD).
            let tv = crate::array::lin_array_get_tagged(arr, 5);
            assert_eq!((*tv).tag, TAG_RECORD);
            let sealed = (*tv).payload as *const u8;
            let kx = crate::string::lin_string_from_bytes(b"x".as_ptr(), 1);
            let fx = lin_record_get_field(sealed, kx) as *const crate::tagged::TaggedVal;
            assert!(!fx.is_null());
            assert_eq!((*fx).payload as i32, 7);
            crate::tagged::lin_tagged_release(fx as *mut u8);
            crate::string::lin_string_release(kx);
            crate::tagged::lin_tagged_release(tv as *mut u8);
            crate::array::lin_array_release(arr);
        }
    }

    // Two-Float32-field record F { a: Float32, b: Float32 }.
    // Physical layout (24-byte header): a@24 (4 bytes, align 4), b@28 (4 bytes, align 4), total=32.
    // The dynamic boundary must reconstruct total=32 (not 40 as NKIND_FLOAT64 would) and box both
    // fields as TAG_FLOAT64 (fpext). Tests both the materialize path (read) and the
    // alloc_sealed_struct_from_map path (write via struct_size_from_named_desc).
    #[test]
    fn two_float32_fields_round_trip_dynamic_boundary() {
        unsafe {
            use crate::tagged::TaggedVal;
            // Named descriptor: a@24 NKIND_FLOAT32, b@28 NKIND_FLOAT32 (stride=8, total=32).
            let named = build_named_desc(&[
                ("a", 24, NKIND_FLOAT32, std::ptr::null()),
                ("b", 28, NKIND_FLOAT32, std::ptr::null()),
            ]);
            // Verify struct_size_from_named_desc returns 32, not 40 (the old NKIND_FLOAT64 over-size).
            let computed_size = struct_size_from_named_desc(named.as_ptr());
            assert_eq!(computed_size, 32, "struct_size should be 32 for two Float32 fields, got {computed_size}");

            // Build a standalone sealed struct manually (header + two f32 fields).
            let sptr = lin_sealed_alloc(32, std::ptr::null(), named.as_ptr());
            *(sptr.add(24) as *mut f32) = 1.5f32;
            *(sptr.add(28) as *mut f32) = 2.25f32;

            // Verify Float32 fields are boxed exactly as TAG_FLOAT32 via lin_record_get_field.
            let ka = crate::string::lin_string_from_bytes(b"a".as_ptr(), 1);
            let kb = crate::string::lin_string_from_bytes(b"b".as_ptr(), 1);
            let fa = lin_record_get_field(sptr as *const u8, ka) as *const crate::tagged::TaggedVal;
            let fb = lin_record_get_field(sptr as *const u8, kb) as *const crate::tagged::TaggedVal;
            assert!(!fa.is_null(), "field 'a' missing");
            assert!(!fb.is_null(), "field 'b' missing");
            assert_eq!((*fa).tag, crate::tagged::TAG_FLOAT32, "Float32 field must box as TAG_FLOAT32");
            assert_eq!((*fb).tag, crate::tagged::TAG_FLOAT32, "Float32 field must box as TAG_FLOAT32");
            let va = f32::from_bits((*fa).payload as u32) as f64;
            let vb = f32::from_bits((*fb).payload as u32) as f64;
            assert!((va - 1.5f64).abs() < 1e-9, "a should be 1.5, got {va}");
            assert!((vb - 2.25f64).abs() < 1e-9, "b should be 2.25, got {vb}");
            crate::tagged::lin_tagged_release(fa as *mut u8);
            crate::tagged::lin_tagged_release(fb as *mut u8);
            crate::string::lin_string_release(ka);
            crate::string::lin_string_release(kb);

            // alloc_sealed_struct_from_map: reconstruct a struct from a map with Float64 values
            // (mirrors what the dynamic boundary sees after fpext boxing).
            let src_map = crate::map::lin_map_alloc(2, crate::map::KEY_KIND_STRING);
            for (name, val) in [("a", 3.0f64), ("b", 4.5f64)] {
                let key = crate::string::lin_string_from_bytes(name.as_ptr(), name.len());
                let tv = TaggedVal { tag: TAG_FLOAT64, _pad: [0; 7], payload: val.to_bits() };
                crate::map::map_store(src_map, key, &tv);
                crate::string::lin_string_release(key);
            }
            let heap_desc = build_heap_desc_from_named_desc(named.as_ptr());
            let rebuilt = alloc_sealed_struct_from_map(src_map, named.as_ptr(), heap_desc);
            assert!(!rebuilt.is_null());
            // Verify the header size is 32.
            let stored_size = *((rebuilt.add(4)) as *const u32) as usize;
            assert_eq!(stored_size, 32, "rebuilt struct header size should be 32, got {stored_size}");
            // Read back the f32 field values directly.
            let ra = *(rebuilt.add(24) as *const f32);
            let rb = *(rebuilt.add(28) as *const f32);
            assert!((ra - 3.0f32).abs() < 1e-6, "rebuilt a should be 3.0, got {ra}");
            assert!((rb - 4.5f32).abs() < 1e-6, "rebuilt b should be 4.5, got {rb}");

            lin_sealed_release_self(sptr);
            lin_sealed_release_self(rebuilt);
            crate::map::lin_map_release(src_map);
        }
    }

    // Heap-field record R { name: String, n: Int32 }: the pack retains the String into the slot
    // (the source map keeps its own ref), and the materialize/drop chain releases it exactly
    // once each — RC-balanced end to end (ASan judges leak/double-free).
    #[test]
    fn dynamic_push_packs_heap_field_rc_balanced() {
        unsafe {
            use crate::tagged::TaggedVal;
            // Offsets are struct-relative (include the 24-byte SEALED_HEADER): name@payload0 → 24,
            // n@payload8 → 32.
            let named = build_named_desc(&[
                ("name", 24, NKIND_STRING, std::ptr::null()),
                ("n", 32, NKIND_INT32, std::ptr::null()),
            ]);
            let mut heap_desc = Vec::new();
            heap_desc.extend_from_slice(&1u32.to_le_bytes());
            heap_desc.extend_from_slice(&24u32.to_le_bytes());
            heap_desc.extend_from_slice(&KIND_STRING.to_le_bytes());
            let arr = crate::array::lin_sealed_array_alloc(4, 16, heap_desc.as_ptr(), named.as_ptr());
            // Source map { name: "hello", n: 42 } — it owns its own +1 on the string.
            let s = crate::string::lin_string_from_bytes(b"hello".as_ptr(), 5);
            let map = crate::map::lin_map_alloc(2, crate::map::KEY_KIND_STRING);
            let kname = crate::string::lin_string_from_bytes(b"name".as_ptr(), 4);
            let tv_name = TaggedVal { tag: TAG_STR, _pad: [0; 7], payload: s as u64 };
            crate::map::map_store(map, kname, &tv_name); // retains: s rc -> 2
            crate::string::lin_string_release(kname);
            let kn = crate::string::lin_string_from_bytes(b"n".as_ptr(), 1);
            let tv_n = TaggedVal { tag: TAG_INT32, _pad: [0; 7], payload: 42u64 };
            crate::map::map_store(map, kn, &tv_n);
            crate::string::lin_string_release(kn);
            crate::string::lin_string_release(s); // drop our construction ref: map is sole owner (rc 1)
            assert_eq!((*s).refcount, 1);

            let tv = TaggedVal { tag: TAG_MAP, _pad: [0; 7], payload: map as u64 };
            crate::array::lin_push_dyn(arr, &tv); // pack retains the string into the slot (rc -> 2)
            assert_eq!((*s).refcount, 2, "the packed slot must take its OWN string ref");
            crate::map::lin_map_release(map); // source map drops its ref (rc -> 1, array owns)
            assert_eq!((*s).refcount, 1);

            // Stage 4c: get_tagged returns TAG_RECORD; the struct takes its OWN +1 on the string.
            let out = crate::array::lin_array_get_tagged(arr, 0);
            assert_eq!((*s).refcount, 2); // array slot + the fresh struct's +1
            assert_eq!((*out).tag, TAG_RECORD);
            let sealed = (*out).payload as *const u8;
            let k = crate::string::lin_string_from_bytes(b"name".as_ptr(), 4);
            // lin_record_get_field retains the string (rc -> 3); we release the field box after.
            let f = lin_record_get_field(sealed, k) as *const crate::tagged::TaggedVal;
            assert!(!f.is_null());
            assert_eq!((*f).tag, TAG_STR);
            assert_eq!((*((*f).payload as *const crate::string::LinString)).as_str(), "hello");
            crate::tagged::lin_tagged_release(f as *mut u8); // string rc -> 2
            crate::string::lin_string_release(k);
            crate::tagged::lin_tagged_release(out as *mut u8); // struct released → string rc -> 1
            assert_eq!((*s).refcount, 1);
            // Array drop walks the heap desc: string rc -> 0, freed exactly once.
            crate::array::lin_array_release(arr);
        }
    }

    /// REGRESSION (heap-desc memo staleness): `build_heap_desc_from_named_desc` memoises the derived
    /// heap descriptor keyed on the raw named-desc POINTER. That is only sound while distinct record
    /// shapes have distinct addresses — true for compiler-emitted static globals, but NOT for any
    /// caller that reuses a buffer address for a different shape (unit tests build descriptors on the
    /// heap; the allocator recycles freed addresses across tests). Before the content-verification
    /// fix, the second shape below reused the first's freed key and got back the FIRST descriptor:
    /// a scalar-only record would be handed a heap descriptor with a KIND_STRING entry, and a scalar
    /// field (a tagged immediate like 0x160000000b) would be dereferenced as a `LinString*` →
    /// "misaligned pointer" / UAF under ASan.
    ///
    /// This test forces the exact collision deterministically: build shape A (a heap-field record) at
    /// a known heap address, drop it, then build a DIFFERENT shape B (scalar-only) — retrying until
    /// the allocator hands back the same address so the memo key collides. The fix must return B's
    /// (empty) descriptor, not A's stale one.
    #[test]
    fn heap_desc_memo_rejects_stale_reused_address() {
        // Shape A: { name: String, n: Int32 } → heap desc has ONE KIND_STRING entry.
        // Shape B: { x: Int32, y: Int32 }     → scalar-only, heap desc is NULL.
        // Both blobs are the SAME byte length so the allocator is most likely to reuse the slot.
        let build_a = || build_named_desc_vec(&[
            ("name", 24, NKIND_STRING, std::ptr::null()),
            ("nn", 32, NKIND_INT32, std::ptr::null()),
        ]);
        let build_b = || build_named_desc_vec(&[
            ("xx", 24, NKIND_INT32, std::ptr::null()),
            ("yy", 28, NKIND_INT32, std::ptr::null()),
        ]);
        assert_eq!(build_a().len(), build_b().len(), "blobs must match length for address reuse");

        // Try repeatedly to land shape B on shape A's freed address so the memo key (the pointer)
        // collides. A handful of iterations reliably reuses the slot with any real allocator; if it
        // somehow never collides the assertions still hold (they just don't exercise the stale path).
        for _ in 0..256 {
            let a = build_a();
            let a_addr = a.as_ptr() as usize;
            let heap_a = unsafe { build_heap_desc_from_named_desc(a.as_ptr()) };
            // Shape A has a heap field → non-NULL descriptor with exactly one entry.
            assert!(!heap_a.is_null(), "shape A must have a heap descriptor");
            unsafe { assert_eq!(*(heap_a as *const u32), 1, "shape A: one KIND_STRING field"); }
            drop(a); // free the buffer so its address can be reused

            let b = build_b();
            let heap_b = unsafe { build_heap_desc_from_named_desc(b.as_ptr()) };
            // Shape B is scalar-only → its heap descriptor MUST be NULL, regardless of whether it
            // reused shape A's address. Before the fix, a reused address returned shape A's descriptor
            // (non-NULL, KIND_STRING) here → the crash class this test guards.
            assert!(heap_b.is_null(),
                "scalar-only shape B must have a NULL heap descriptor even when its named-desc buffer \
                 reuses a freed address; got a stale descriptor from the pointer-keyed memo");
            if b.as_ptr() as usize == a_addr {
                // Collision exercised: the memo key matched but content verification rebuilt correctly.
                break;
            }
        }
    }
}

#[cfg(test)]
mod repr_invariant_tests {
    //! INVARIANT (PERFORMANCE.md § Records are never string-keyed maps): a sealed record is never represented as a string-keyed LinMap.
    //! If any test here fails, someone re-introduced record→TAG_MAP storage — fix the producer,
    //! do not change the assertion.
    //!
    //! These tests run under `cargo test` and ASan in CI. Any regression that boxes a sealed
    //! record as TAG_MAP will fail CI here and be caught loudly.

    use super::*;
    use super::named_desc_tests::{build_named_desc, build_named_desc_vec};
    use crate::array::SEALED_ARRAY_TAG;
    use crate::tagged::TAG_RECORD;

    /// Build a named descriptor for a { s: String, n: Int32 } record:
    /// header 24, s@24 (8-byte ptr, NKIND_STRING), n@32 (4-byte i32, NKIND_INT32). stride = 16.
    fn heap_string_named_desc() -> &'static [u8] {
        build_named_desc(&[
            ("s", 24, NKIND_STRING, std::ptr::null()),
            ("n", 32, NKIND_INT32, std::ptr::null()),
        ])
    }

    /// Build a heap descriptor for { s: String } (one KIND_STRING field at offset 24).
    fn heap_string_desc() -> Vec<u8> {
        let mut hd = Vec::new();
        hd.extend_from_slice(&1u32.to_le_bytes()); // count
        hd.extend_from_slice(&24u32.to_le_bytes()); // offset
        hd.extend_from_slice(&KIND_STRING.to_le_bytes()); // kind
        hd
    }

    // Helper: allocate a standalone { s: String, n: Int32 } sealed struct with rc=1.
    unsafe fn make_string_int_struct(s: *mut crate::string::LinString, n: i32,
                                     heap_desc: *const u8, named_desc: *const u8) -> *mut u8 {
        let stride: usize = 16;
        let st = lin_sealed_alloc(SEALED_HEADER + stride, heap_desc, named_desc);
        crate::memory::lin_rc_retain(s as *mut u32); // struct takes +1 on the string
        *((st.add(24)) as *mut *mut u8) = s as *mut u8;
        *((st.add(32)) as *mut i32) = n;
        st
    }

    /// 0xFD pointer-backed array: lin_sealed_ptr_array_to_tagged must produce TAG_RECORD elements.
    #[test]
    fn ptr_array_to_tagged_is_tag_record() {
        unsafe {
            let named = heap_string_named_desc();
            let hd = heap_string_desc();
            let s = crate::string::lin_string_from_bytes(b"abc".as_ptr(), 3);
            let st = make_string_int_struct(s, 7, hd.as_ptr(), named.as_ptr());
            // 0xFD array (lin_sealed_ptr_array_alloc takes cap + named_desc).
            let arr = crate::array::lin_sealed_ptr_array_alloc(4, named.as_ptr());
            // lin_sealed_ptr_array_push RETAINS (+1 on the struct): st rc stays at 1, array adds 1.
            crate::array::lin_sealed_ptr_array_push(arr, st);
            lin_sealed_release_self(st); // drop our construction ref; array holds the sole +1

            let tagged_arr = crate::array::lin_sealed_ptr_array_to_tagged(arr);
            assert_eq!((*tagged_arr).len, 1);
            let slot = (*tagged_arr).data.add(0);
            assert_eq!((*slot).tag, TAG_RECORD,
                "0xFD element must be TAG_RECORD — not TAG_MAP (invariant: PERFORMANCE.md § Records are never string-keyed maps)");

            // RC-balance: release tagged output (drops TAG_RECORD box + sealed struct) then source.
            crate::array::lin_array_release(tagged_arr);
            crate::array::lin_array_release(arr);
            crate::string::lin_string_release(s);
        }
    }

    /// 0xFE inline array: lin_sealed_any_to_tagged must produce TAG_RECORD elements.
    #[test]
    fn inline_any_to_tagged_is_tag_record() {
        unsafe {
            let named = heap_string_named_desc();
            let hd = heap_string_desc();
            let s = crate::string::lin_string_from_bytes(b"xyz".as_ptr(), 3);
            // stride = 16 (8-byte String ptr + 4-byte i32, padded to 8)
            let stride: u64 = 16;
            let arr = crate::array::lin_sealed_array_alloc(4, stride, hd.as_ptr(), named.as_ptr());
            let st = make_string_int_struct(s, 42, hd.as_ptr(), named.as_ptr());
            // BORROWED push: array retains each heap field; string rc -> 2.
            crate::array::lin_sealed_array_push_struct_retaining(arr, st);
            lin_sealed_release_self(st); // drop our ref; array owns string now

            // lin_sealed_any_to_tagged dispatches on 0xFE
            assert_eq!((*arr).elem_tag, SEALED_ARRAY_TAG);
            let tagged_arr = crate::array::lin_sealed_any_to_tagged(arr);
            assert_eq!((*tagged_arr).len, 1);
            let slot = (*tagged_arr).data.add(0);
            assert_eq!((*slot).tag, TAG_RECORD,
                "0xFE element must be TAG_RECORD — not TAG_MAP (invariant: PERFORMANCE.md § Records are never string-keyed maps)");

            // lin_array_get_tagged on a 0xFE element must also yield TAG_RECORD.
            let tv = crate::array::lin_array_get_tagged(arr, 0);
            assert_eq!((*tv).tag, TAG_RECORD,
                "lin_array_get_tagged(0xFE) must be TAG_RECORD — not TAG_MAP (invariant: PERFORMANCE.md § Records are never string-keyed maps)");
            crate::tagged::lin_tagged_release(tv as *mut u8);

            // RC-balance.
            crate::array::lin_array_release(tagged_arr);
            crate::array::lin_array_release(arr);
            crate::string::lin_string_release(s);
        }
    }

    /// Nested record field: lin_record_get_field on a TAG_RECORD with a nested sealed record field
    /// must return TAG_RECORD for the nested field — it is NOT materialized into TAG_MAP.
    #[test]
    fn nested_record_field_is_tag_record() {
        unsafe {
            // Inner record: { n: Int32 } — scalar only, no heap desc.
            let inner_named = build_named_desc(&[("n", 24, NKIND_INT32, std::ptr::null())]);
            // inner_st rc=1 from lin_sealed_alloc.
            let inner_st = lin_sealed_alloc(SEALED_HEADER + 4, std::ptr::null(), inner_named.as_ptr());
            *((inner_st.add(24)) as *mut i32) = 99;

            // Outer record: { inner: <sealed> } — one KIND_SEALED heap field at offset 24.
            let mut outer_hd = Vec::new();
            outer_hd.extend_from_slice(&1u32.to_le_bytes()); // count
            outer_hd.extend_from_slice(&24u32.to_le_bytes()); // offset
            outer_hd.extend_from_slice(&KIND_SEALED.to_le_bytes()); // kind
            let outer_named = build_named_desc(&[
                ("inner", 24, NKIND_SEALED, inner_named.as_ptr()),
            ]);
            // outer_st rc=1 from lin_sealed_alloc.
            let outer_st = lin_sealed_alloc(SEALED_HEADER + 8, outer_hd.as_ptr(), outer_named.as_ptr());
            // outer_st owns inner_st: retain inner_st (+1 → rc=2) and store pointer.
            crate::memory::lin_rc_retain(inner_st as *mut u32);
            *((outer_st.add(24)) as *mut *mut u8) = inner_st;
            // Drop our direct construction ref on inner_st — outer_st is the sole owner now.
            lin_sealed_release_self(inner_st); // inner_st rc=1

            // lin_box_record retains outer_st (+1 → rc=2). outer_tv is the box (shell).
            let outer_tv = crate::tagged::lin_box_record(outer_st) as *const crate::tagged::TaggedVal;
            // Drop our direct construction ref on outer_st — outer_tv box is the sole owner now.
            lin_sealed_release_self(outer_st); // outer_st rc=1

            // Look up the nested field by name — must return TAG_RECORD, not TAG_MAP.
            // lin_record_get_field → box_field_value(NKIND_SEALED) → lin_box_record(inner_st) → inner_st rc=2.
            let k = crate::string::lin_string_from_bytes(b"inner".as_ptr(), 5);
            let field_tv = lin_record_get_field((*outer_tv).payload as *const u8, k)
                as *const crate::tagged::TaggedVal;
            assert!(!field_tv.is_null());
            assert_eq!((*field_tv).tag, TAG_RECORD,
                "nested sealed record field must be TAG_RECORD — not TAG_MAP (invariant: PERFORMANCE.md § Records are never string-keyed maps)");

            // RC-balance cleanup.
            // Release field box: lin_sealed_release_self(inner_st) → inner_st rc=1.
            crate::tagged::lin_tagged_release(field_tv as *mut u8);
            crate::string::lin_string_release(k);
            // Release outer_tv box: lin_sealed_release_self(outer_st) → outer_st rc=0, freed.
            // outer_st drop walks heap desc → lin_sealed_release_self(inner_st) → inner_st rc=0, freed.
            crate::tagged::lin_tagged_release(outer_tv as *mut u8);
        }
    }

    /// #314 review: packing a boxed field into a TAGGED slot INITIALISES it. The slot of a fresh 0xFE
    /// push is uninitialised memory (filled with garbage here): the pack must not release what it
    /// "held" (a wild free), and a pack over a slot that was already released must not release twice.
    #[test]
    fn pack_into_a_tagged_slot_does_not_release_the_previous_garbage() {
        unsafe {
            let named = build_named_desc(&[("v", 24, NKIND_TAGGED, std::ptr::null())]);
            let map = crate::map::lin_map_alloc(1, crate::map::KEY_KIND_STRING);
            let key = crate::string::lin_string_from_bytes(b"v".as_ptr(), 1);
            let val = crate::string::lin_string_from_bytes(b"hello".as_ptr(), 5);
            let tv = crate::tagged::TaggedVal { tag: crate::tagged::TAG_STR, _pad: [0; 7], payload: val as u64 };
            crate::map::lin_map_set(map, key, &tv);
            // Garbage that LOOKS like a live string reference: releasing it would crash.
            let mut slot = [0xABu8; 16];
            slot[0] = crate::tagged::TAG_STR;
            slot[8..16].copy_from_slice(&0x1000u64.to_le_bytes());
            pack_named_payload_from_map(slot.as_mut_ptr(), map, named.as_ptr());
            let packed = &*(slot.as_ptr() as *const crate::tagged::TaggedVal);
            assert_eq!(packed.tag, crate::tagged::TAG_STR);
            assert_eq!(packed.payload, val as u64);
            crate::tagged::release_tagged_payload_pub(packed);
            crate::map::lin_map_release(map);
            crate::string::lin_string_release(key);
            crate::string::lin_string_release(val);
        }
    }

    /// #314 review (nit): two descriptors with the same CONTENT at different addresses are the same
    /// layout; a different field name is not.
    #[test]
    fn named_desc_same_ignores_field_order() {
        let shape = [0u8; 8];
        let a = build_named_desc(&[("x", 24, NKIND_INT32, std::ptr::null()), ("u", 32, NKIND_TAGGED, shape.as_ptr())]);
        let b = build_named_desc(&[("u", 32, NKIND_TAGGED, shape.as_ptr()), ("x", 24, NKIND_INT32, std::ptr::null())]);
        unsafe {
            assert!(named_desc_same(a.as_ptr(), b.as_ptr()));
            assert!(!named_desc_same_order(a.as_ptr(), b.as_ptr()));
            assert!(named_desc_same_order(a.as_ptr(), a.as_ptr()));
        }
    }

    /// Descriptors of one recursive record may close their cycle at different depths; they are the
    /// same layout only if every row on the way round agrees.
    #[test]
    fn named_desc_same_compares_cycles_of_different_lengths() {
        const NESTED_AT: usize = 16;
        let cycle = |lasts: &[u32]| -> *const u8 {
            let nodes: Vec<*mut u8> = lasts
                .iter()
                .map(|&kind| {
                    let null = std::ptr::null();
                    build_named_desc_vec(&[("in", 24, NKIND_SEALED, null), ("n", 32, kind, null)]).leak().as_mut_ptr()
                })
                .collect();
            for (i, &node) in nodes.iter().enumerate() {
                let next = nodes[(i + 1) % nodes.len()];
                unsafe { (node.add(NESTED_AT) as *mut u64).write_unaligned(next as u64) };
            }
            nodes[0]
        };
        let one = cycle(&[NKIND_INT32]);
        let two = cycle(&[NKIND_INT32, NKIND_INT32]);
        let three = cycle(&[NKIND_INT32, NKIND_INT32, NKIND_INT32]);
        let differs_second = cycle(&[NKIND_INT32, NKIND_INT64]);
        let differs_third = cycle(&[NKIND_INT32, NKIND_INT32, NKIND_INT64]);
        let ends = build_named_desc(&[("in", 24, NKIND_SEALED, std::ptr::null()), ("n", 32, NKIND_INT32, std::ptr::null())]);
        unsafe {
            for (a, b) in [(one, two), (two, three), (one, three)] {
                assert!(named_desc_same(a, b) && named_desc_same(b, a));
            }
            for other in [differs_second, differs_third, ends.as_ptr()] {
                for cyclic in [one, two, three] {
                    assert!(!named_desc_same(cyclic, other) && !named_desc_same(other, cyclic));
                }
            }
        }
    }

    #[test]
    fn named_desc_same_accepts_two_shapes_of_one_type() {
        let shape = |id| lin_common::shape::Shape {
            accepts: 0,
            number: 0,
            list: std::ptr::null(),
            map: std::ptr::null(),
            record: std::ptr::null(),
            id,
            slots: std::ptr::null(),
            schema: std::ptr::null(),
            own: std::ptr::null(),
            members: std::ptr::null(),
        };
        let (one, same, other, untold, untold_too) = (shape(7), shape(7), shape(8), shape(0), shape(0));
        let desc = |shape: &lin_common::shape::Shape| {
            build_named_desc(&[("x", 24, NKIND_TAGGED, (shape as *const lin_common::shape::Shape).cast())])
        };
        unsafe {
            assert!(named_desc_same(desc(&one).as_ptr(), desc(&same).as_ptr()));
            assert!(!named_desc_same(desc(&one).as_ptr(), desc(&other).as_ptr()));
            assert!(!named_desc_same(desc(&untold).as_ptr(), desc(&untold_too).as_ptr()));
        }
    }

    #[test]
    fn named_desc_same_compares_contents() {
        let a = build_named_desc(&[("x", 24, NKIND_INT32, std::ptr::null()), ("n", 32, NKIND_INT64, std::ptr::null())]);
        let b = build_named_desc(&[("x", 24, NKIND_INT32, std::ptr::null()), ("n", 32, NKIND_INT64, std::ptr::null())]);
        let c = build_named_desc(&[("x", 24, NKIND_INT32, std::ptr::null()), ("m", 32, NKIND_INT64, std::ptr::null())]);
        // Tagged rows share one NKIND whatever their static type, so they are never proven the same.
        let t1 = build_named_desc(&[("x", 24, NKIND_INT32, std::ptr::null()), ("n", 32, NKIND_TAGGED, std::ptr::null())]);
        let t2 = build_named_desc(&[("x", 24, NKIND_INT32, std::ptr::null()), ("n", 32, NKIND_TAGGED, std::ptr::null())]);
        unsafe {
            assert!(named_desc_same(a.as_ptr(), b.as_ptr()));
            assert!(!named_desc_same(a.as_ptr(), c.as_ptr()));
            assert!(!named_desc_same(t1.as_ptr(), t2.as_ptr()));
        }
    }
}

/// Pairs each runtime-built-record FFI symbol (PERFORMANCE.md § Runtime-built records) with its real Rust signature: every entry is
/// a compile-time assertion that the symbol takes its declared args PLUS the two hidden
/// `(named_desc, heap_desc)` pointers codegen appends, and the list must match
/// `lin_common::tags::RUNTIME_RECORD_FFI` (the list lowering checks the stdlib decls against).
macro_rules! runtime_record_ffi {
    ($($m:ident :: $f:ident ($($a:ty),*);)*) => {
        $(const _: unsafe extern "C-unwind" fn($($a,)* *const u8, *const u8) -> *mut u8 = crate::$m::$f;)*
        #[cfg(test)]
        const RUNTIME_RECORD_FFI_SIGS: &[(&str, usize)] = &[$((stringify!($f), <[&str]>::len(&[$(stringify!($a)),*]))),*];
    };
}

runtime_record_ffi! {
    regex::lin_regex_find(*const u8, *const u8);
    regex::lin_regex_find_all(*const u8, *const u8);
    fs::lin_fs_stat(*const u8);
    fs::lin_fs_lstat(*const u8);
    http::lin_http_fetch(*const u8);
    http::lin_http_fetch_with(*const u8, *const u8);
    url::lin_url_parse(*const u8);
    net::lin_udp_recv_from(i32, *const u8);
    net::lin_tcp_accept(i32);
    process::lin_process_exec(*const u8, *const u8);
    process::lin_process_shell(*const u8);
    os::lin_os_mem_info();
}

#[cfg(test)]
mod runtime_record_ffi_tests {
    #[test]
    fn runtime_record_ffi_signatures_match_the_shared_list() {
        let mut sigs = super::RUNTIME_RECORD_FFI_SIGS.to_vec();
        let mut list = lin_common::tags::RUNTIME_RECORD_FFI.to_vec();
        sigs.sort();
        list.sort();
        assert_eq!(sigs, list, "sealed::runtime_record_ffi! and lin_common::tags::RUNTIME_RECORD_FFI disagree");
    }

    use super::{check_runtime_fields, NKIND_INT32, NKIND_STRING};
    use crate::tagged::{TaggedVal, TAG_INT32, TAG_INT64, TAG_STR};

    fn tv(tag: u8, payload: u64) -> TaggedVal {
        TaggedVal { tag, _pad: [0; 7], payload }
    }

    /// `check_runtime_fields` against the record `{ n: Int32, s: String }`; `Err` = the fault message.
    /// Payloads are never dereferenced by the check, so dummy pointers are fine.
    fn check(fields: &[(&str, TaggedVal)]) -> Result<(), String> {
        let named = super::named_desc_tests::build_named_desc(&[
            ("n", 24, NKIND_INT32, std::ptr::null()),
            ("s", 32, NKIND_STRING, std::ptr::null()),
        ]);
        crate::fault::with_async_boundary(|| unsafe { check_runtime_fields(fields, named.as_ptr()) })
    }

    #[test]
    fn runtime_built_record_fields_must_match_the_declaration() {
        let s = || tv(TAG_STR, 8);
        // Exact fields; a numeric field accepts another numeric tag.
        assert_eq!(check(&[("n", tv(TAG_INT64, 3)), ("s", s())]), Ok(()));
        assert_eq!(check(&[("s", s()), ("n", tv(TAG_INT32, 3))]), Ok(()));
        // A field renamed on one side only (the Lin decl says `s`, the runtime builds `str`).
        let e = check(&[("n", tv(TAG_INT32, 3)), ("str", s())]).unwrap_err();
        assert!(e.contains("did not supply field `s`"), "{e}");
        // A field the declaration does not have.
        let e = check(&[("n", tv(TAG_INT32, 3)), ("s", s()), ("extra", s())]).unwrap_err();
        assert!(e.contains("supplied field `extra`"), "{e}");
        // The same field twice.
        let e = check(&[("n", tv(TAG_INT32, 3)), ("s", s()), ("s", s())]).unwrap_err();
        assert!(e.contains("field `s` twice"), "{e}");
        // A value of the wrong type for its field.
        let e = check(&[("n", s()), ("s", s())]).unwrap_err();
        assert!(e.contains("field `n` with value tag"), "{e}");
        let e = check(&[("n", tv(TAG_INT32, 3)), ("s", tv(TAG_INT32, 1))]).unwrap_err();
        assert!(e.contains("field `s` with value tag"), "{e}");
    }
}

// ── Pointer map for cycle-safe deep re-projection (#501) ─────────────────────────────────────────
// A record value of a self-recursive type can form a reference cycle (`a["next"] = a` on a `var`).
// The compiler's deep re-projection of such a value into another record layout keeps a map from each
// source struct it has copied to its copy, so a cycle in the source becomes the same cycle in the copy
// and the walk terminates. Only emitted for recursive record types; the map lives for one conversion.

/// A fresh, empty source→copy pointer map.
#[no_mangle]
pub extern "C" fn lin_ptrmap_new() -> *mut u8 {
    Box::into_raw(Box::new(PtrMap { map: HashMap::new(), work: Vec::new() })) as *mut u8
}

/// The source→copy map plus the worklist of `(source, destination slot, step function)` triples
/// the re-projection still has to visit, so a deep structure never recurses on the stack.
struct PtrMap {
    map: HashMap<usize, usize>,
    work: Vec<[usize; 3]>,
}

/// Current length of the worklist.
///
/// # Safety
/// `map` must come from `lin_ptrmap_new` and not yet be freed.
#[no_mangle]
pub unsafe extern "C" fn lin_ptrmap_work_len(map: *mut u8) -> usize {
    (*(map as *const PtrMap)).work.len()
}

/// Queue a nested record to copy: `src` into the field slot `slot` using step function `step`.
///
/// # Safety
/// `map` must come from `lin_ptrmap_new` and not yet be freed.
#[no_mangle]
pub unsafe extern "C" fn lin_ptrmap_work_push(map: *mut u8, src: *const u8, slot: *mut u8, step: *const u8) {
    (*(map as *mut PtrMap)).work.push([src as usize, slot as usize, step as usize]);
}

/// Pop the newest queued item into `out` (three words) while the worklist is longer than `base`.
///
/// # Safety
/// `map` must come from `lin_ptrmap_new`, and `out` must point at three writable words.
#[no_mangle]
pub unsafe extern "C" fn lin_ptrmap_work_pop(map: *mut u8, base: usize, out: *mut [usize; 3]) -> bool {
    let w = &mut (*(map as *mut PtrMap)).work;
    if w.len() <= base {
        return false;
    }
    *out = w.pop().unwrap();
    true
}

/// The copy recorded for `key`, or null.
///
/// # Safety
/// `map` must come from `lin_ptrmap_new` and not yet be freed.
#[no_mangle]
pub unsafe extern "C" fn lin_ptrmap_get(map: *mut u8, key: *const u8) -> *mut u8 {
    let m = &(*(map as *const PtrMap)).map;
    m.get(&(key as usize)).map_or(std::ptr::null_mut(), |v| *v as *mut u8)
}

/// Record `value` as the copy of `key`.
///
/// # Safety
/// `map` must come from `lin_ptrmap_new` and not yet be freed.
#[no_mangle]
pub unsafe extern "C" fn lin_ptrmap_insert(map: *mut u8, key: *const u8, value: *const u8) {
    let m = &mut (*(map as *mut PtrMap)).map;
    m.insert(key as usize, value as usize);
}

/// Free a map from `lin_ptrmap_new`. It holds no references, so nothing else is released.
///
/// # Safety
/// `map` must come from `lin_ptrmap_new` and not be used afterwards.
#[no_mangle]
pub unsafe extern "C" fn lin_ptrmap_free(map: *mut u8) {
    drop(Box::from_raw(map as *mut PtrMap));
}

/// Set in a named descriptor's pad word, in a program that calls `frozen`, for a layout some instruction
/// writes a field of. `frozen()` leaves records of such a layout where they are.
pub(crate) const LAYOUT_WRITTEN: u32 = 2;

pub(crate) unsafe fn layout_written(named_desc: *const u8) -> bool {
    !named_desc.is_null() && (named_desc.add(4) as *const u32).read_unaligned() & LAYOUT_WRITTEN != 0
}

/// `LIN_VERIFY_IMMUT` (see `docs/COMPILER.md`): a named descriptor whose header pad word is non-zero belongs to a layout the
/// whole-program analysis inferred immutable; a write to such a record is a hole in the analysis.
pub unsafe fn immut_check_desc(named_desc: *const u8) {
    if named_desc.is_null() || *(named_desc.add(4) as *const u32) & 1 == 0 {
        return;
    }
    let mut names: Vec<String> = Vec::new();
    record_walk_fields(named_desc, |name, _, _, _| names.push(String::from_utf8_lossy(name).into_owned()));
    immut_violation(&format!("record {{{}}}", names.join(",")));
}

pub fn immut_violation(what: &str) -> ! {
    let msg = format!("IMMUT VIOLATION: write to a field of {what}, a layout inferred immutable");
    eprintln!("{msg}");
    if let Ok(path) = std::env::var("LIN_IMMUT_LOG") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
            let _ = writeln!(f, "{msg} [{exe}]");
        }
    }
    std::process::abort();
}

#[no_mangle]
pub unsafe extern "C" fn lin_immut_check_record(sealed: *const u8) {
    if sealed.is_null() {
        return;
    }
    immut_check_desc(*((sealed.add(16)) as *const *const u8));
}

#[cfg(test)]
mod read_only_tests {
    #[test]
    fn a_marked_size_word_frees_the_allocated_size() {
        let size = super::SEALED_HEADER + 8;
        let marked = size | super::READ_ONLY_BIT as usize;
        assert_eq!(unsafe { super::record_layout(marked) }.size(), size);
    }
}
