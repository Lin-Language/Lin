//! Unboxed tagged sum-type runtime support (unboxed-sumtype design, Stage 1).
//!
//! A *sum type* `type T = A | B | …` where every variant is a sealed record sharing a distinct
//! `StrLit` discriminant field and (Stage 1) every OTHER field is an unboxed scalar gets an unboxed
//! heap `SumNode` representation. The node mirrors the sealed-record header (`sealed.rs`) so the
//! existing RC primitive (`lin_rc_retain` bumping the u32 at offset 0) and the IMMORTAL_RC stack
//! sentinel work UNCHANGED:
//!
//! ```text
//! [ u32 refcount | u32 size | u64 desc_ptr | u32 tag | u32 _pad | <payload, max-variant-sized> ]
//!    @0            @4         @8             @16        @20        @24...
//! ```
//!
//!   - offset 0  (refcount) — identical to sealed records → `lin_rc_retain` works verbatim.
//!   - offset 4  (size)     — total byte size = `SUMNODE_HEADER + max_variant_payload`, so a value
//!     can be released without the caller knowing its variant (`lin_sumnode_release_self`).
//!   - offset 8  (desc_ptr) — pointer to a static `SumDesc` (the per-variant heap-field table, for
//!     the recursive drop walk). Stage 1 is SCALAR-ONLY so every variant's heap-field list is empty
//!     and the descriptor pointer may be NULL — drop is a pure refcount decrement + free.
//!   - offset 16 (tag)      — the inline discriminant: a small dense integer (0,1,2…), one per
//!     variant in declaration order. The match/`is` switch key. Stored inline, NOT in a TaggedVal.
//!   - offset 24 (payload)  — the variant's fields packed exactly like a sealed record's field block
//!     (`Codegen::sealed_field_layout`), sized to the MAX over all variants so every variant fits in
//!     one fixed-size node.
//!
//! ## `SumDesc` (static, one per sum type) — Stage 2 soundness mechanism
//! Like `SealedDesc` but per-VARIANT, because heap-field offsets differ by variant:
//! ```text
//! SumDesc     = [ u32 variant_count | VariantDesc * variant_count ]
//! VariantDesc = [ u32 heap_field_count | { u32 byte_offset, u32 kind } * heap_field_count ]
//! ```
//! `kind` extends the sealed `KIND_*` set; a recursive child (Stage 2) uses `KIND_SUMNODE`
//! (= `sealed::KIND_MAP` = 4 — same value, disjoint descriptor namespace).
//! Drop reads `tag@16`, indexes into `SumDesc` to get that variant's heap-field list, releases each,
//! then frees. For Stage 1 (scalar-only) every per-variant list is empty.

use std::alloc::{alloc_zeroed, dealloc, Layout};

/// Header size in bytes: `u32 rc | u32 size | u64 desc_ptr | u32 tag | u32 _pad`. Payload begins at
/// offset 24. Kept in lockstep with `Codegen::SUMNODE_HEADER`.
pub const SUMNODE_HEADER: usize = 24;

/// Byte offset of the inline discriminant tag (`u32`). Kept in lockstep with
/// `Codegen::SUMNODE_TAG_OFFSET`.
pub const SUMNODE_TAG_OFFSET: usize = 16;

// A recursive-child kind (Stage 2). Reuses the same numeric value as `sealed::KIND_MAP` (4)
// because the two live in DISJOINT descriptor namespaces: sealed descriptors are walked by
// `sealed::release_field`, sumnode descriptors by `sumnode::release_field` — neither function
// is ever called on the other's descriptor. Reusing the constant avoids a redundant definition
// while keeping the single source of truth in `sealed.rs`.
//
// HAZARD: if the namespace invariant is ever violated (a SumNode variant descriptor is walked
// by `sealed::release_field` or vice versa), `KIND_SUMNODE=4` would be misread as `KIND_MAP`
// and the payload treated as a `*LinMap` instead of a `*SumNode`, causing a wild free. The
// `debug_assert` in `release_field` below catches this in debug builds if a MAP kind somehow
// reaches the sumnode walk.
/// A recursive `*SumNode` child field → `lin_sumnode_release_self` on drop. (Stage 2.)
/// Numeric alias of `sealed::KIND_MAP`; safe because the two descriptor namespaces are disjoint.
pub const KIND_SUMNODE: u32 = crate::sealed::KIND_MAP;

/// A `{ String: T }` map field of a variant → `lin_map_release` on drop. Distinct from every sealed
/// kind (1-6) so a map slot is never read as a sum-node child (`KIND_SUMNODE` equals `KIND_MAP`).
pub const KIND_VARIANT_MAP: u32 = 7;

/// Byte offset of the heap-field drop table within a SumDesc. The descriptor begins with an 8-byte
/// MATERIALIZER fn-ptr (`*SumNode -> *LinObject`, the keep-packed-through-record-fields boundary
/// materializer) and an 8-byte pointer to the per-variant field-table array (one `NamedDesc*` per
/// variant, null where a variant has none); the `[u32 variant_count | VariantDesc*]` drop table
/// follows. Kept in lockstep with `Codegen::sumnode_descriptor` (which emits
/// `{ ptr matfn, ptr variant_fields, [N x i32] table }`).
pub const SUMDESC_TABLE_OFFSET: usize = 16;

/// The materializer function pointer signature: `*SumNode -> *LinMap` (the per-type
/// `lin_summat_<key>` codegen emits). Used to materialize a kept-packed `TAG_SUMNODE` slot that
/// escaped a record field into the type-erased dynamic domain (toString/eq/json).
type SumMatFn = unsafe extern "C-unwind" fn(*mut u8) -> *mut u8;

/// Materialize an unboxed `*SumNode` to a fresh +1 `LinMap*`, via the per-type materializer
/// fn-ptr stored at the head of the node's SumDesc. Returns a `*mut LinMap` cast as `*mut u8`.
/// Null/desc-less safe (returns null — a scalar-only sum type still carries a descriptor under
/// this scheme, so the desc is non-null for every keep-packed-eligible node). Used by the runtime
/// dynamic-boundary walkers (`lin_tagged_to_string` / `push_json_value` / `lin_tagged_eq`) for a
/// TAG_SUMNODE payload.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sumnode_materialize(node: *mut u8) -> *mut u8 {
    if node.is_null() {
        return std::ptr::null_mut();
    }
    let desc = desc_of(node);
    if desc.is_null() {
        return std::ptr::null_mut();
    }
    // The materializer fn-ptr is the first 8 bytes of the descriptor.
    let matfn_slot = desc as *const SumMatFn;
    let matfn = *matfn_slot;
    matfn(node)
}

/// [`lin_sumnode_materialize`] with the recursive children materialised too, so that a copy built
/// from the map owns all of them: a node met through a map view is read-only.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sumnode_materialize_plain(node: *mut u8) -> *mut u8 {
    let map = lin_sumnode_materialize(node) as *mut crate::map::LinMap;
    if map.is_null() {
        return std::ptr::null_mut();
    }
    let mut children = Vec::new();
    crate::map::map_for_each_slot(map, |key, value| {
        if value.tag == crate::tagged::TAG_SUMNODE {
            children.push((key as *mut crate::string::LinString, value.payload as *mut u8));
        }
    });
    for (key, child) in children {
        let plain = lin_sumnode_materialize_plain(child);
        let value = crate::tagged::TaggedVal { tag: crate::tagged::TAG_MAP, _pad: [0; 7], payload: plain as u64 };
        crate::map::lin_map_set(map, key, &value);
        crate::map::lin_map_release(plain as *mut crate::map::LinMap);
    }
    map as *mut u8
}

/// Zero-copy read of a keep-packed sum element: when `arr` is a tagged array whose slot `idx`
/// holds a `TAG_SUMNODE` node of descriptor `want_desc`, return the
/// node retained (+1); otherwise null, and the caller takes the general read path (which also owns
/// the out-of-bounds fault). Allocates nothing.
#[no_mangle]
pub unsafe extern "C" fn lin_array_get_sumnode(
    arr: *const crate::array::LinArray,
    idx: i64,
    want_desc: *const u8,
) -> *mut u8 {
    if arr.is_null() || (*arr).elem_tag != 0xFF {
        return std::ptr::null_mut();
    }
    let len = (*arr).len as i64;
    let i = idx;
    if i < 0 || i >= len {
        return std::ptr::null_mut();
    }
    let slot = (*arr).data.add(i as usize);
    if (*slot).tag != crate::tagged::TAG_SUMNODE {
        return std::ptr::null_mut();
    }
    let node = (*slot).payload as *mut u8;
    if node.is_null() || desc_of(node) != want_desc {
        return std::ptr::null_mut();
    }
    crate::memory::rc_retain_inline(node as *mut u32);
    node
}

/// The NamedDesc of `node`'s current variant payload (the descriptor-driven field table the SumDesc
/// points at, second word), or null when that variant has none (a recursive child field, say).
unsafe fn variant_named_desc(node: *const u8) -> *const u8 {
    let desc = desc_of(node);
    if desc.is_null() {
        return std::ptr::null();
    }
    let vtab = *(desc.add(8) as *const *const *const u8);
    if vtab.is_null() {
        return std::ptr::null();
    }
    *vtab.add(1 + tag_of(node) as usize)
}

/// The discriminant key and the current variant's discriminant value (both immortal strings), from
/// the variant table.
pub(crate) unsafe fn discriminant_of(node: *const u8) -> Option<(*mut crate::string::LinString, *mut crate::string::LinString)> {
    let desc = desc_of(node);
    if desc.is_null() {
        return None;
    }
    let vtab = *(desc.add(8) as *const *const *const u8);
    if vtab.is_null() {
        return None;
    }
    let n = *(desc.add(SUMDESC_TABLE_OFFSET) as *const u32) as usize;
    let tag = tag_of(node) as usize;
    if tag >= n {
        return None;
    }
    Some((*vtab as *mut crate::string::LinString, *vtab.add(1 + n + tag) as *mut crate::string::LinString))
}

/// Read one payload field of a sum node by name, as an OWNED +1 box (null for a null field). A key
/// that is not a payload field (the discriminant, an absent key) takes the materialising path.
#[no_mangle]
pub unsafe extern "C" fn lin_sumnode_get_field(node: *mut u8, key: *const crate::string::LinString) -> *mut u8 {
    if node.is_null() || key.is_null() {
        return std::ptr::null_mut();
    }
    let key_bytes = std::slice::from_raw_parts((*key).data.as_ptr(), (*key).len as usize);
    if let Some((dk, dv)) = discriminant_of(node) {
        if std::slice::from_raw_parts((*dk).data.as_ptr(), (*dk).len as usize) == key_bytes {
            return crate::tagged::lin_box_str(dv as *mut u8);
        }
    }
    let nd = variant_named_desc(node);
    if let Some((offset, nkind, nested)) = crate::sealed::record_find_field(nd, key_bytes) {
        if nkind == lin_common::tags::NKIND_SUMNODE {
            // A sum-typed child is returned keep-packed and shared, so a write through it reaches the
            // child node itself rather than a throwaway copy.
            let child = *(node.add(offset as usize) as *const *mut u8);
            if child.is_null() {
                return std::ptr::null_mut();
            }
            crate::memory::lin_rc_retain(child as *mut u32);
            return crate::tagged::lin_box_sumnode(child);
        }
        return crate::sealed::box_field_value(node, offset, nkind, nested);
    }
    let m = lin_sumnode_materialize(node) as *mut crate::map::LinMap;
    if m.is_null() {
        return std::ptr::null_mut();
    }
    let r = crate::tagged::lin_tagged_clone(crate::map::lin_map_get(m, key) as *const u8);
    crate::map::lin_map_release(m);
    r
}

/// The per-type projector (`LinMap* -> *SumNode`, +1) the variant table carries, or null.
unsafe fn projector_of(node: *const u8) -> Option<unsafe extern "C-unwind" fn(*mut u8) -> *mut u8> {
    let desc = desc_of(node);
    if desc.is_null() {
        return None;
    }
    let vtab = *(desc.add(8) as *const *const *const u8);
    if vtab.is_null() {
        return None;
    }
    let n = *(desc.add(SUMDESC_TABLE_OFFSET) as *const u32) as usize;
    let f = *vtab.add(1 + 2 * n);
    if f.is_null() {
        None
    } else {
        Some(std::mem::transmute::<*const u8, unsafe extern "C-unwind" fn(*mut u8) -> *mut u8>(f))
    }
}

/// Whether `node` is of the sum type `projector` builds.
pub(crate) unsafe fn is_projected_by(node: *const u8, projector: *const u8) -> bool {
    projector_of(node).is_some_and(|f| f as usize == projector as usize)
}

/// Write a field that has no in-place slot writer (the discriminant, a sum-typed child, a field the
/// variant table does not describe) by rebuilding the node: materialise it to a map, set the key,
/// project the map back to a node, and move the result over `node`. A write that leaves the value
/// outside its sum type (an unknown key, a discriminant with the wrong payload) faults, as does any
/// value the projector rejects.
unsafe fn set_field_by_rebuild(node: *mut u8, key: *const crate::string::LinString, val: *const u8, key_bytes: &[u8]) {
    let (Some(project), true) = (projector_of(node), !desc_of(node).is_null()) else {
        sumnode_write_fault(key_bytes);
    };
    let m = lin_sumnode_materialize(node) as *mut crate::map::LinMap;
    if m.is_null() || crate::map::lin_map_has(m, key) == 0 {
        if !m.is_null() {
            crate::map::lin_map_release(m);
        }
        sumnode_write_fault(key_bytes);
    }
    if val.is_null() {
        let null_tv = crate::tagged::TaggedVal { tag: crate::tagged::TAG_NULL, _pad: [0; 7], payload: 0 };
        crate::map::map_store(m, key as *mut crate::string::LinString, &null_tv);
    } else {
        crate::map::map_store(m, key as *mut crate::string::LinString, val as *const crate::tagged::TaggedVal);
    }
    let rebuilt = project(m as *mut u8);
    crate::map::lin_map_release(m);
    if rebuilt.is_null() {
        sumnode_write_fault(key_bytes);
    }
    let size = *((node as *const u32).add(1)) as usize;
    // Drop the old payload's references (children included), then take over the rebuilt node's bytes.
    release_heap_fields(node, |c| match c {
        DropChild::Sum(c) => lin_sumnode_release_self(c),
        DropChild::Sealed(c) => crate::sealed::lin_sealed_release_self(c),
    });
    std::ptr::copy_nonoverlapping(rebuilt.add(8), node.add(8), size.max(SUMNODE_HEADER) - 8);
    dealloc(rebuilt, node_layout(size));
}

unsafe fn string_bytes<'a>(s: *const crate::string::LinString) -> &'a [u8] {
    std::slice::from_raw_parts((*s).data.as_ptr(), (*s).len as usize)
}

#[cold]
fn sumnode_write_fault(key_bytes: &[u8]) -> ! {
    let mut m = String::from("Runtime error: cannot assign the field `");
    m.push_str(&String::from_utf8_lossy(key_bytes));
    m.push_str("` of a sum value: the result would not be a value of the sum type");
    crate::fault::runtime_fault(&m)
}

/// Write one field of a sum node by name. A payload field with a table row is written in place (old
/// heap value released, new one retained); anything else is rebuilt through the map form (see
/// `set_field_by_rebuild`). A frozen node is shared across threads and is never written.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sumnode_set_field(node: *mut u8, key: *const crate::string::LinString, val: *const u8) {
    if node.is_null() || key.is_null() {
        return;
    }
    if crate::sealed::header_flags(node) & crate::sealed::READ_ONLY_BIT != 0 {
        crate::view::fault_read_only_record();
    }
    if *(node as *const u32) == crate::string::IMMORTAL_RC {
        crate::fault::runtime_fault("Runtime error: cannot assign a field of a frozen value");
    }
    #[cfg(feature = "shared-rc")]
    crate::sealed::seal_stored_into_global_record(node, val);
    let key_bytes = std::slice::from_raw_parts((*key).data.as_ptr(), (*key).len as usize);
    // `LIN_VERIFY_IMMUT`: the variant table's last entry is non-null for a sum inferred immutable.
    {
        let desc = desc_of(node);
        if !desc.is_null() {
            let vtab = *(desc.add(8) as *const *const *const u8);
            if !vtab.is_null() {
                let n = *(desc.add(SUMDESC_TABLE_OFFSET) as *const u32) as usize;
                if !(*vtab.add(2 + 2 * n)).is_null() {
                    let disc = discriminant_of(node)
                        .map(|(_, dv)| String::from_utf8_lossy(std::slice::from_raw_parts((*dv).data.as_ptr(), (*dv).len as usize)).into_owned())
                        .unwrap_or_default();
                    crate::sealed::immut_violation(&format!("sum node (variant `{disc}`, field `{}`)", String::from_utf8_lossy(key_bytes)));
                }
            }
        }
    }
    // A node's variant never changes: a name narrowed to it goes on reading it. A sum with no
    // payload in any variant has nothing to read, so there the discriminant is an ordinary field.
    let has_payload = *((node as *const u32).add(1)) as usize > SUMNODE_HEADER;
    if let Some((dk, dv)) = discriminant_of(node) {
        if has_payload && string_bytes(dk) == key_bytes {
            let same = !val.is_null() && *val == crate::tagged::TAG_STR && {
                let held = (*(val as *const crate::tagged::TaggedVal)).payload as *const crate::string::LinString;
                string_bytes(held) == string_bytes(dv)
            };
            if !same {
                sumnode_write_fault(key_bytes);
            }
            return;
        }
    }
    let nd = variant_named_desc(node);
    match crate::sealed::record_find_field(nd, key_bytes) {
        Some((_, nkind, _)) if nkind != lin_common::tags::NKIND_SUMNODE => {
            crate::sealed::record_set_field_desc(node, nd, key_bytes, val);
        }
        _ => set_field_by_rebuild(node, key, val, key_bytes),
    }
}

/// A box owning a new reference to `node`, for a map slot; null for a null node.
#[no_mangle]
pub unsafe extern "C" fn lin_sumnode_box_retained(node: *mut u8) -> *mut u8 {
    if node.is_null() {
        return std::ptr::null_mut();
    }
    crate::memory::lin_rc_retain(node as *mut u32);
    crate::tagged::lin_box_sumnode(node)
}

/// The allocation of a node whose size word is `size`.
#[inline]
unsafe fn node_layout(size: usize) -> Layout {
    let size = size & !(crate::sealed::HEADER_FLAGS as usize);
    Layout::from_size_align_unchecked(size.max(SUMNODE_HEADER), 8)
}

/// Read the descriptor pointer from a sum node's header (offset 8). Null = no heap fields anywhere.
#[inline]
unsafe fn desc_of(ptr: *const u8) -> *const u8 {
    *((ptr.add(8)) as *const *const u8)
}

/// Read the inline discriminant tag (offset 16).
#[inline]
unsafe fn tag_of(ptr: *const u8) -> u32 {
    *((ptr.add(SUMNODE_TAG_OFFSET)) as *const u32)
}

/// Allocate a `SumNode` of `size` total bytes (header + max-variant payload), zero-initialised, with
/// refcount 1, the byte `size` at offset 4, and the `SumDesc` pointer `desc` at offset 8 (NULL when
/// no variant has a heap field — every Stage-1 sum type). The inline tag (offset 16) is left 0;
/// codegen stores the variant's actual tag immediately after. `size` is computed by codegen as
/// `SUMNODE_HEADER + max_variant_payload`, padded to 8. Aborts on allocation failure. Always
/// 8-aligned. Scalar payload slots start zeroed (a valid, releasable state).
#[no_mangle]
pub extern "C" fn lin_sumnode_alloc(size: usize, desc: *const u8) -> *mut u8 {
    let size = size.max(SUMNODE_HEADER);
    unsafe {
        let layout = Layout::from_size_align_unchecked(size, 8);
        // Zeroed so any unwritten padding/field/payload bytes (incl. heap-field ptr slots that codegen
        // has not yet stored) are deterministic NULL; the allocator zeroes small blocks inline and skips
        // fresh pages, which beats a separate out-of-line memset call.
        let ptr = alloc_zeroed(layout);
        if ptr.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        let words = ptr as *mut u32;
        *words = 1; // refcount @ 0
        *words.add(1) = size as u32; // size @ 4
        *((ptr.add(8)) as *mut *const u8) = desc; // desc_ptr @ 8
        ptr
    }
}

/// Maximum direct-recursion depth of a recursive-child drop (sum nodes and sealed records). Drops
/// recurse (the cheap path: no work-stack) down to this depth; a child at the bound is handed to a
/// cold iterative loop over a `DropStack` that finishes its whole subtree in constant native stack.
/// Native stack use is therefore bounded by `MAX_DROP_DEPTH` frames however deep or lopsided the
/// structure is, and ordinary (shallow) trees never touch the work-stack.
pub(crate) use lin_common::tags::MAX_DROP_DEPTH;

/// One owned child reference found by a drop walk: a nested sealed record or a sum node.
#[derive(Clone, Copy)]
pub(crate) enum DropChild {
    Sealed(*mut u8),
    Sum(*mut u8),
}

/// Pending child releases of an iterative drop walk: one inline slot plus a heap overflow that is
/// only allocated when a node has two or more children to defer (a deep tree or chain is then
/// dropped in constant native stack, whichever side it leans). Entries carry their kind in the low
/// pointer bit (blocks are 8-aligned), so one stack drains chains that alternate records and sum
/// nodes.
pub(crate) struct DropStack {
    first: usize,
    rest: Vec<usize>,
}

const SUM_BIT: usize = 1;

impl DropStack {
    pub(crate) fn new() -> Self {
        DropStack { first: 0, rest: Vec::new() }
    }
    #[inline]
    pub(crate) fn push(&mut self, c: DropChild) {
        let e = match c {
            DropChild::Sealed(p) => p as usize,
            DropChild::Sum(p) => p as usize | SUM_BIT,
        };
        if self.first == 0 {
            self.first = e;
        } else {
            self.rest.push(e);
        }
    }
    #[inline]
    pub(crate) fn pop(&mut self) -> Option<DropChild> {
        let e = match self.rest.pop() {
            Some(e) => e,
            None if self.first != 0 => std::mem::take(&mut self.first),
            None => return None,
        };
        let p = (e & !SUM_BIT) as *mut u8;
        Some(if e & SUM_BIT != 0 { DropChild::Sum(p) } else { DropChild::Sealed(p) })
    }
}

/// Finish every pending child iteratively: each entry is one owned reference whose own children
/// join the stack. Sealed and sum-node children share the stack, so an arbitrarily deep chain of
/// either (or an alternation of both) drops in constant native stack.
pub(crate) unsafe fn drain_pending(pending: &mut DropStack) {
    while let Some(child) = pending.pop() {
        let (p, is_sum) = match child {
            DropChild::Sealed(p) => (p, false),
            DropChild::Sum(p) => (p, true),
        };
        if !is_sum && crate::memory::RC_COUNT_ENABLED.load(std::sync::atomic::Ordering::Relaxed) {
            crate::memory::SEALED_RELEASE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let rc = p as *mut u32;
        #[cfg(feature = "shared-rc")]
        if !crate::string::rc_release_raw_zero_safe(rc) {
            continue;
        }
        #[cfg(not(feature = "shared-rc"))]
        {
            if *rc == 0 || *rc >= crate::string::IMMORTAL_RC {
                continue;
            }
            *rc -= 1;
            if *rc != 0 {
                continue;
            }
        }
        let size = *((p as *const u32).add(1)) as usize;
        if is_sum {
            release_heap_fields(p, |c| pending.push(c));
            dealloc(p, node_layout(size));
        } else {
            crate::sealed::release_heap_fields(p, |c| pending.push(c));
            dealloc(p, crate::sealed::record_layout(size));
        }
    }
}

/// What one entry of a variant descriptor holds. The SUM-NODE namespace has no Map / tagged /
/// sum-field kinds (those only appear in sealed descriptors, and `KIND_SUMNODE` shares the numeric
/// value of `sealed::KIND_MAP`), so it is its own enum: a walker cannot confuse the two.
#[derive(Clone, Copy)]
pub enum VariantSlot {
    Str(*mut *mut u8),
    Array(*mut *mut u8),
    Sealed(*mut *mut u8),
    /// A recursive `*SumNode` child (`KIND_SUMNODE`).
    Child(*mut *mut u8),
    /// A `{ String: T }` map (`KIND_VARIANT_MAP`).
    Map(*mut *mut u8),
    /// A 16-byte inline `TaggedVal` slot (`sealed::KIND_TAGGED`), its payload owned by tag.
    Tagged(*mut crate::tagged::TaggedVal),
}

/// THE variant-descriptor walk: calls `f` for every heap slot of `node`'s CURRENT variant (selected by
/// its tag; `desc` is the node's `SumDesc`, null = no heap fields). `reverse` walks the entries last to
/// first (the drop order). An out-of-range tag or an unknown kind indexes nothing.
///
/// SumDesc layout (keep-packed-through-record-fields extension): an 8-byte materializer fn-ptr and an
/// 8-byte variant field-table ptr PRECEDE the heap-field table, so `variant_count` and the VariantDesc
/// blocks start at byte offset 16
/// (`SUMDESC_TABLE_OFFSET`). Each VariantDesc is a variable-length `[u32 heap_count | {u32 off, u32 kind}*]`,
/// so the walk skips forward to the target variant.
#[inline]
pub unsafe fn for_each_variant_slot(node: *mut u8, desc: *const u8, reverse: bool, mut f: impl FnMut(VariantSlot)) {
    if node.is_null() || desc.is_null() {
        return;
    }
    let table = desc.add(SUMDESC_TABLE_OFFSET);
    let variant_count = *(table as *const u32);
    let tag = tag_of(node);
    if tag >= variant_count {
        return;
    }
    let mut cur = table.add(4);
    for _ in 0..tag {
        let hc = *(cur as *const u32) as usize;
        cur = cur.add(4 + hc * 8);
    }
    let heap_count = *(cur as *const u32) as usize;
    let entries = cur.add(4);
    let mut visit = |i: usize| {
        let ent = entries.add(i * 8);
        let offset = *(ent as *const u32) as usize;
        let kind = *((ent.add(4)) as *const u32);
        let slot = node.add(offset) as *mut *mut u8;
        // HAZARD guard: `KIND_SUMNODE == sealed::KIND_MAP == 4`. A sumnode descriptor must NEVER carry
        // `KIND_SUMNODE_FIELD` or a Map: those only appear in sealed descriptors.
        match kind {
            crate::sealed::KIND_STRING => f(VariantSlot::Str(slot)),
            crate::sealed::KIND_ARRAY => f(VariantSlot::Array(slot)),
            crate::sealed::KIND_SEALED => f(VariantSlot::Sealed(slot)),
            KIND_SUMNODE => f(VariantSlot::Child(slot)),
            KIND_VARIANT_MAP => f(VariantSlot::Map(slot)),
            crate::sealed::KIND_TAGGED => f(VariantSlot::Tagged(slot as *mut crate::tagged::TaggedVal)),
            _ => debug_assert!(false, "sumnode descriptor: unknown kind {kind} — possible namespace violation"),
        }
    };
    if reverse {
        for i in (0..heap_count).rev() {
            visit(i);
        }
    } else {
        for i in 0..heap_count {
            visit(i);
        }
    }
}

/// Release every heap field of the node's current variant. Called by `lin_sumnode_release` exactly
/// once when the refcount reaches zero, BEFORE freeing the block. No-op when the descriptor pointer
/// is NULL (no variant has a heap field).
///
/// Every non-null recursive child (`Child`) is NOT released here but handed to `on_child` (an owned
/// reference): the shallow path recurses (`release_rec`), the deep path pushes it on a `DropStack`
/// (`release_iter`), so dropping a deep tree — left- or right-leaning, e.g.
/// `{ "k": "add", "l": acc, "r": num }` built 200000 deep — uses bounded native stack.
#[inline]
unsafe fn release_heap_fields(ptr: *mut u8, mut on_child: impl FnMut(DropChild)) {
    for_each_variant_slot(ptr, desc_of(ptr), true, |slot| match slot {
        VariantSlot::Str(p) => {
            if !(*p).is_null() {
                crate::string::lin_string_release(*p as *mut crate::string::LinString)
            }
        }
        VariantSlot::Array(p) => {
            if !(*p).is_null() {
                crate::array::lin_array_release(*p as *mut crate::array::LinArray)
            }
        }
        VariantSlot::Sealed(p) => {
            if !(*p).is_null() {
                on_child(DropChild::Sealed(*p))
            }
        }
        VariantSlot::Child(p) => {
            if !(*p).is_null() {
                on_child(DropChild::Sum(*p))
            }
        }
        VariantSlot::Map(p) => {
            if !(*p).is_null() {
                crate::map::lin_map_release(*p as *mut crate::map::LinMap)
            }
        }
        VariantSlot::Tagged(tv) => crate::tagged::release_tagged_payload_pub(&*tv),
    });
}

/// Immortal-seal a `*SumNode` and (recursively) every heap field of its current variant — the
/// sum-node arm of `frozen()`. Mirrors `release_heap_fields`' variant-indexed descriptor walk but
/// saturates the refcount instead of decrementing, and seals each heap field via the shared
/// `frozen::freeze_*` primitives. Needed because a kept-packed sum node can be boxed into a dynamic
/// (AnyVal/union) slot (`lin_box_sumnode`); when such a graph is `frozen()`, the node must be sealed
/// too or it stays mortal and is freeable while shared read-only across threads (cross-thread UAF).
/// Idempotent (inert once IMMORTAL_RC). Null-safe.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_sumnode_freeze(ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    let rc = ptr as *mut u32;
    if crate::frozen::already_sealed(crate::string::rc_peek(rc)) {
        return; // already frozen — also breaks any accidental sharing/cycle
    }
    crate::frozen::note_global_node(ptr as usize);
    crate::frozen::set_sealed_rc(rc, crate::frozen::seal_rc_for(crate::string::rc_peek(rc)));
    for_each_variant_slot(ptr, desc_of(ptr), false, |slot| match slot {
        VariantSlot::Str(p) => {
            if !(*p).is_null() {
                crate::frozen::freeze_string(*p as *mut crate::string::LinString)
            }
        }
        VariantSlot::Array(p) => {
            if !(*p).is_null() {
                crate::frozen::freeze_array(*p as *mut crate::array::LinArray)
            }
        }
        VariantSlot::Sealed(p) => {
            if !(*p).is_null() {
                crate::frozen::freeze_sealed(*p)
            }
        }
        VariantSlot::Child(p) => {
            if !(*p).is_null() {
                lin_sumnode_freeze(*p)
            }
        }
        VariantSlot::Map(p) => {
            if !(*p).is_null() {
                crate::frozen::freeze_map(*p as *mut crate::map::LinMap)
            }
        }
        VariantSlot::Tagged(tv) => crate::frozen::freeze_payload((*tv).tag, (*tv).payload),
    });
}

/// Release a `SumNode`: decrement its refcount and, on reaching zero, release each heap field of the
/// node's variant (per the descriptor) THEN free the allocation. `size` is the same total byte size
/// passed to `lin_sumnode_alloc` (codegen knows it statically per sum type). Null- and
/// zero-refcount-safe, and inert on an IMMORTAL_RC (stack/immortal) node. For a Stage-1 scalar-only
/// sum type the descriptor is NULL and this is just a refcount decrement + free.
#[no_mangle]
pub unsafe extern "C" fn lin_sumnode_release(ptr: *mut u8, size: usize) {
    release_rec(ptr, size, 0);
}

/// Shallow path: release one owned reference, recursing into children up to `MAX_DROP_DEPTH`,
/// then continuing in `release_iter`.
unsafe fn release_rec(cur: *mut u8, size: usize, depth: u32) {
    if cur.is_null() {
        return;
    }
    let rc = cur as *mut u32;
    // Zero-rc and IMMORTAL_RC (stack/immortal sentinel) nodes are inert to RC.
    crate::string::rc_release_zero_safe_then!(rc, {
        release_heap_fields(cur, |c| match c {
            DropChild::Sum(c) => lin_sumnode_release_depth(c, depth + 1),
            DropChild::Sealed(c) => crate::sealed::lin_sealed_release_depth(c, depth + 1),
        });
        let sz = size.max(SUMNODE_HEADER);
        let layout = Layout::from_size_align_unchecked(sz, 8);
        dealloc(cur, layout);
    });
}

/// Deep path: one owned reference, finished iteratively over every child, so an arbitrarily deep or
/// lopsided subtree is dropped in constant native stack.
#[cold]
#[inline(never)]
unsafe fn release_iter(ptr: *mut u8) {
    let mut pending = DropStack::new();
    pending.push(DropChild::Sum(ptr));
    drain_pending(&mut pending);
}

/// Out-of-line half of an inline sum-node release for a count at or above `SHARED_FLAG`.
#[cfg(feature = "shared-rc")]
#[no_mangle]
pub unsafe extern "C" fn lin_sumnode_shared_release(ptr: *mut u8, depth: u32) {
    lin_sumnode_release_depth(ptr, depth)
}

/// Release one reference to a sum node that sits at drop depth `depth` inside a generated drop walk,
/// continuing the depth count so a chain alternating records and sum nodes stays bounded.
#[no_mangle]
pub unsafe extern "C" fn lin_sumnode_release_depth(ptr: *mut u8, depth: u32) {
    if ptr.is_null() {
        return;
    }
    let size = *((ptr as *const u32).add(1)) as usize;
    if depth <= MAX_DROP_DEPTH {
        release_rec(ptr, size, depth);
    } else {
        release_iter(ptr);
    }
}

/// Free a sum node whose rc is already zero and whose heap fields are already released
/// (generated per-type drop functions).
#[no_mangle]
pub unsafe extern "C" fn lin_sumnode_free(ptr: *mut u8, size: usize) {
    dealloc(ptr, node_layout(size));
}

/// Finish, iteratively, a sum node whose rc just reached zero: release its heap fields, free it, and
/// drain its recursive children. Called by generated drop functions at `MAX_DROP_DEPTH`, so a deep
/// chain drops in bounded native stack.
#[no_mangle]
pub unsafe extern "C" fn lin_sumnode_release_deep(ptr: *mut u8) {
    let size = *((ptr as *const u32).add(1)) as usize;
    let mut pending = DropStack::new();
    release_heap_fields(ptr, |c| pending.push(c));
    lin_sumnode_free(ptr, size);
    drain_pending(&mut pending);
}

/// Release a `SumNode`, reading its byte `size` from the header (offset 4) instead of taking it as an
/// argument. Used where the caller does NOT have the size — a `KIND_SUMNODE` recursive child (Stage
/// 2) and the closure-capture / thread-transfer release walks (which carry only a one-byte kind).
/// Equivalent to `lin_sumnode_release(ptr, *(u32*)(ptr+4))`. Null/zero-rc-safe.
#[no_mangle]
pub unsafe extern "C" fn lin_sumnode_release_self(ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    let size = *((ptr as *const u32).add(1)) as usize;
    lin_sumnode_release(ptr, size);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alloc_sets_header_and_release_frees_once() {
        // A scalar-only sum node (desc NULL): alloc, check header, store tag+payload, release once.
        let size = SUMNODE_HEADER + 8; // header + one i32 payload slot (padded)
        let p = lin_sumnode_alloc(size, std::ptr::null());
        assert!(!p.is_null());
        unsafe {
            let words = p as *const u32;
            assert_eq!(*words, 1, "refcount initialised to 1");
            assert_eq!(*words.add(1) as usize, size, "size @ 4");
            // tag @ 16 starts zeroed; store variant tag 1 + payload r=42.
            *((p.add(SUMNODE_TAG_OFFSET)) as *mut u32) = 1;
            *((p.add(SUMNODE_HEADER)) as *mut i32) = 42;
            assert_eq!(tag_of(p), 1);
            assert_eq!(*((p.add(SUMNODE_HEADER)) as *const i32), 42);
            // Single owner → release frees (refcount 1 → 0). No double-free (scalar-only, NULL desc).
            lin_sumnode_release(p, size);
        }
    }

    #[test]
    fn retain_then_release_twice() {
        let size = SUMNODE_HEADER + 8;
        let p = lin_sumnode_alloc(size, std::ptr::null());
        unsafe {
            crate::memory::lin_rc_retain(p as *mut u32); // rc 1 -> 2
            lin_sumnode_release(p, size); // rc 2 -> 1, no free
            assert_eq!(*(p as *const u32), 1);
            lin_sumnode_release(p, size); // rc 1 -> 0, free
        }
    }

    #[test]
    fn release_self_reads_size_from_header() {
        let size = SUMNODE_HEADER + 16;
        let p = lin_sumnode_alloc(size, std::ptr::null());
        unsafe {
            // release_self must read size@4 and free without the caller passing it.
            lin_sumnode_release_self(p);
        }
    }

    #[test]
    fn recursive_child_drop_walks_and_frees_subtree() {
        // unboxed-sumtype Stage 2: a parent node holds a recursive child at a KIND_SUMNODE slot. The
        // parent's drop walk must recurse into the child (releasing it) before freeing the parent.
        // Build a SumDesc with ONE variant (tag 0) whose single heap field is a KIND_SUMNODE child at
        // payload offset 24 (the first payload slot). Lay it out exactly as codegen emits (keep-packed
        // -through-record-fields extension): a MATERIALIZER fn-ptr and a per-variant field-table ptr PRECEDE the drop table, so
        // the table (variant_count + VariantDesc) starts at `SUMDESC_TABLE_OFFSET` (16). This test
        // exercises only the drop walk, so the fn-ptr is null (never invoked here).
        //   SumDesc = [ u64 matfn_ptr=0 | u64 variant_fields=0 | u32 variant_count=1 | VariantDesc ]
        //   VariantDesc = [ u32 heap_count=1 | { u32 offset=24, u32 kind=KIND_SUMNODE } ]
        #[repr(C)]
        struct TestDesc {
            matfn: *const u8,
            variant_fields: *const u8,
            table: [u32; 4],
        }
        let desc = TestDesc { matfn: std::ptr::null(), variant_fields: std::ptr::null(), table: [1, 1, 24, KIND_SUMNODE] };
        let desc_ptr = &desc as *const TestDesc as *const u8;
        let size = SUMNODE_HEADER + 8; // header + one pointer slot
        unsafe {
            let child = lin_sumnode_alloc(size, std::ptr::null()); // leaf: NULL desc, scalar-only
            let parent = lin_sumnode_alloc(size, desc_ptr);
            // parent.tag = 0 (the only variant); store the OWNED child pointer at payload offset 24.
            *((parent.add(SUMNODE_TAG_OFFSET)) as *mut u32) = 0;
            *((parent.add(SUMNODE_HEADER)) as *mut *mut u8) = child;
            // The child rc stays 1 (the parent owns it). Releasing the parent (rc 1 -> 0) must run the
            // drop walk: read tag 0 -> variant 0 -> the KIND_SUMNODE field at offset 24 ->
            // lin_sumnode_release_self(child) -> child rc 1 -> 0 -> free, THEN free the parent.
            assert_eq!(*(child as *const u32), 1, "child rc starts at 1 (parent-owned)");
            lin_sumnode_release(parent, size);
            // If the walk did NOT recurse, the child would leak (caught by ASan/Miri). If it
            // double-freed, this test would abort under the allocator. Reaching here = freed once.
        }
    }

    /// A chain alternating sealed records and sum nodes drops in bounded native stack through every
    /// entry point (shallow descriptor walk and the iterative path).
    #[test]
    fn alternating_record_and_sum_chain_drops_in_bounded_stack() {
        use crate::sealed::{lin_sealed_alloc, lin_sealed_release, KIND_SUMNODE_FIELD, KIND_SEALED, SEALED_HEADER};
        // Sealed descriptor: one heap field at SEALED_HEADER of kind KIND_SUMNODE_FIELD.
        let sealed_desc: Vec<u32> = vec![1, SEALED_HEADER as u32, KIND_SUMNODE_FIELD];
        // SumDesc: [matfn ptr | variant_count | variant0: heap_count, off, kind].
        let mut sum_desc = vec![0u8; SUMDESC_TABLE_OFFSET];
        for w in [1u32, 1, SUMNODE_HEADER as u32, KIND_SEALED] {
            sum_desc.extend_from_slice(&w.to_le_bytes());
        }
        let rec_size = SEALED_HEADER + 8;
        let node_size = SUMNODE_HEADER + 8;
        unsafe {
            let leaf = lin_sealed_alloc(rec_size, std::ptr::null(), std::ptr::null());
            let mut cur = leaf;
            for _ in 0..200_000 {
                let node = lin_sumnode_alloc(node_size, sum_desc.as_ptr());
                *((node.add(SUMNODE_TAG_OFFSET)) as *mut u32) = 0;
                *((node.add(SUMNODE_HEADER)) as *mut *mut u8) = cur;
                let rec = lin_sealed_alloc(rec_size, sealed_desc.as_ptr() as *const u8, std::ptr::null());
                *((rec.add(SEALED_HEADER)) as *mut *mut u8) = node;
                cur = rec;
            }
            let top = cur as usize;
            std::thread::Builder::new()
                .stack_size(256 * 1024)
                .spawn(move || lin_sealed_release(top as *mut u8, rec_size))
                .map(|h| h.join().unwrap())
                .unwrap();
        }
    }

    /// A variant's `{ String: T }` map field has its own descriptor kind: release, deep clone and
    /// freeze must treat it as a map, never as a sum-node child (both are numerically `KIND_MAP`).
    #[test]
    fn variant_map_field_is_released_cloned_and_frozen_as_a_map() {
        let mut desc = vec![0u8; SUMDESC_TABLE_OFFSET];
        for w in [1u32, 1, SUMNODE_HEADER as u32, KIND_VARIANT_MAP] {
            desc.extend_from_slice(&w.to_le_bytes());
        }
        let size = SUMNODE_HEADER + 8;
        unsafe {
            let node = lin_sumnode_alloc(size, desc.as_ptr());
            *((node.add(SUMNODE_TAG_OFFSET)) as *mut u32) = 0;
            let map = crate::map::lin_map_alloc(4, 0);
            *((node.add(SUMNODE_HEADER)) as *mut *mut u8) = map as *mut u8;
            let copy = crate::transfer::clone_sumnode(node);
            let copied_map = *((copy.add(SUMNODE_HEADER)) as *const *mut u8);
            assert!(!copied_map.is_null() && copied_map != map as *mut u8, "the map is deep-cloned");
            lin_sumnode_release(node, size);
            lin_sumnode_release(copy, size);

            let frozen = lin_sumnode_alloc(size, desc.as_ptr());
            *((frozen.add(SUMNODE_TAG_OFFSET)) as *mut u32) = 0;
            *((frozen.add(SUMNODE_HEADER)) as *mut *mut u8) = crate::map::lin_map_alloc(4, 0) as *mut u8;
            lin_sumnode_freeze(frozen);
            assert!(*(frozen as *const u32) >= crate::string::IMMORTAL_RC);
        }
    }

    /// A variant's inline `TaggedVal` slot (`sealed::KIND_TAGGED`) owns its payload by tag: release
    /// drops it, deep clone gives the copy its own, freeze seals it, and a zeroed slot is a null.
    #[test]
    fn variant_tagged_slot_is_released_cloned_and_frozen_by_tag() {
        use crate::tagged::{TaggedVal, TAG_STR};
        let mut desc = vec![0u8; SUMDESC_TABLE_OFFSET];
        for w in [1u32, 1, SUMNODE_HEADER as u32, crate::sealed::KIND_TAGGED] {
            desc.extend_from_slice(&w.to_le_bytes());
        }
        let size = SUMNODE_HEADER + 16;
        unsafe {
            let node = lin_sumnode_alloc(size, desc.as_ptr());
            let slot = node.add(SUMNODE_HEADER) as *mut TaggedVal;
            assert_eq!((*slot).tag, crate::tagged::TAG_NULL, "a fresh slot is null");
            let s = crate::string::lin_string_from_bytes(b"hello".as_ptr(), 5);
            *slot = TaggedVal { tag: TAG_STR, _pad: [0; 7], payload: s as u64 };

            let copy = crate::transfer::clone_sumnode(node);
            let cslot = copy.add(SUMNODE_HEADER) as *const TaggedVal;
            assert_eq!((*cslot).tag, TAG_STR);
            assert_ne!((*cslot).payload, s as u64, "the string is deep-cloned");
            lin_sumnode_release(copy, size);

            lin_sumnode_release(node, size);

            let frozen = lin_sumnode_alloc(size, desc.as_ptr());
            let fslot = frozen.add(SUMNODE_HEADER) as *mut TaggedVal;
            let fs = crate::string::lin_string_from_bytes(b"x".as_ptr(), 1);
            *fslot = TaggedVal { tag: TAG_STR, _pad: [0; 7], payload: fs as u64 };
            lin_sumnode_freeze(frozen);
            assert!(*(frozen as *const u32) >= crate::string::IMMORTAL_RC);
            assert!(*(fs as *const u32) >= crate::string::IMMORTAL_RC, "the tagged payload is sealed too");
        }
    }

    #[test]
    fn null_and_immortal_are_inert() {
        unsafe {
            lin_sumnode_release(std::ptr::null_mut(), 32); // null-safe
            let size = SUMNODE_HEADER + 8;
            let p = lin_sumnode_alloc(size, std::ptr::null());
            *(p as *mut u32) = crate::string::IMMORTAL_RC; // immortal sentinel
            lin_sumnode_release(p, size); // inert: must NOT free (would be UB to free below)
            assert_eq!(*(p as *const u32), crate::string::IMMORTAL_RC, "immortal rc untouched");
            // Reset to mortal and free to avoid leaking the test allocation.
            *(p as *mut u32) = 1;
            lin_sumnode_release(p, size);
        }
    }
}
