//! `LinMap` — the runtime backing for the typed index-signature object type `{ K: V }`
//! (ADR-026 + numeric-key extension). A hashed dictionary giving O(1) average
//! lookup/insert, in contrast to `LinObject`'s O(n) association-list scan.
//!
//! Two key kinds are supported, selected by `LinMap::key_kind`:
//!   - `KEY_KIND_STRING` (0) — String-keyed: arbitrary string keys. Hash = `lin_common::hash::hash_word` over bytes.
//!   - `KEY_KIND_INT` (1) — Int-keyed: arbitrary i64 integer keys. Hash = folded-multiply mixer.
//!
//! ## SwissTable-style control-byte layout (perf spike)
//!
//! The probe structure uses a **separate contiguous control-byte array** in addition to the
//! parallel slots array. Each slot `i` has a corresponding byte `ctrl[i]`:
//!   - `0x00` — empty slot.
//!   - `0x80 | (hash >> 57)` — occupied slot (7-bit h2 + high bit set).
//!
//! A probe scans `ctrl[]` sequentially:
//!   - `0x00` → empty, stop (miss or insertion point).
//!   - `ctrl[i] == h2` → candidate: load key from `slots[i]` and call `key_eq`.
//!   - anything else → skip (no slot load).
//!
//! Because `ctrl` holds one byte per slot, a single 64-byte cache line covers **64 slots**
//! for the probe scan, vs. 2-3 slots per cache line with the old combined layout. This is
//! the primary cache win: collision chains traverse the ctrl array without touching the slots
//! array, which stays cold until a genuine candidate is found.
//!
//! Slot layout (revised — no hash stored in slot):
//!   key:u64 @ +0, value @ +8.
//! Slot stride = 16B (homogeneous) or 24B (mixed), down from 24B / 32B.
//! This is a secondary win: more slots per data cache line once we DO load the slots array.
//!
//! `grow` recomputes the hash from the key (string: cached `LinString.hash`; int: folded-multiply hash)
//! so it doesn't need to store the full hash per slot.
//!
//! ## Value-unboxed slots (Wave R memory lever)
//! A slot is NOT a fixed struct — it is a byte region of `slot_stride()` bytes:
//!   key:u64 @ +0, value @ +8.
//! The value region is sized by the map's `value_kind`:
//!   - HOMOGENEOUS (the common case): all values share one tag. `value_kind` records that tag,
//!     the value region is **8 bytes** (the `TaggedVal.payload` only — the tag is implicit), and
//!     the slot is 16 bytes.
//!   - MIXED (`value_kind == VKIND_MIXED`): values have differing tags. The value region is a full
//!     16-byte `TaggedVal`, slot = 24 bytes.
//! Lookups return a borrowed `*const TaggedVal`: for MIXED the slot's interior `TaggedVal`; for the
//! homogeneous case a `TaggedVal{ tag: value_kind, payload }` rebuilt into storage the caller passes
//! (`lin_map_get_into` and its siblings). Runtime code takes the value itself (`map_value`).
//!
//! **Occupancy rule**: `ctrl[i] == 0x00` means empty. Occupied entries have `ctrl[i] >= 0x80`.
//! The key and value fields in an empty slot are uninitialized.
//!
//! String keys: cast `u64` as `*mut LinString`. RC discipline unchanged.
//! Int keys: raw i64 stored as `u64` via bitcast. No RC on keys.
//!
//! ## LIN_MAP_PROFILE (env-gated, zero overhead when unset)
//! When `LIN_MAP_PROFILE=1`, atomic counters track:
//!   MAP_GETS        — total lin_map_get_into calls
//!   CTRL_SKIPS      — probe steps skipped by ctrl-byte mismatch (no key load)
//!   KEY_EQ_CALLS    — probe steps where key_eq was called (h2 matched or empty)
//!   KEY_EQ_MISS     — key_eq called + returned false (true hash collision on h2)
//!   H2_FALSE_POS    — ctrl byte matched h2 but key did not match (7-bit false positive)

use std::alloc::{alloc, alloc_zeroed, dealloc, Layout};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use crate::string::{LinString, lin_string_inc_ref, lin_string_release};
use crate::tagged::{TaggedVal, TAG_INT32, TAG_NULL, is_scalar_tag};

// Key-kind constants.
pub const KEY_KIND_STRING: u32 = 0;
pub const KEY_KIND_INT: u32 = 1;
/// Dense integer map: flat value array indexed directly by key.
/// `slots` = flat value array of `cap * value_bytes(value_kind)` bytes (index = key).
/// `ctrl`  = presence bitmap: `cap` bits packed into `(cap+63)/64` u64 words, zeroed = absent.
/// `cap`   = current flat-array capacity (grows as needed).
/// `order` = insertion-order key list (same semantics as KEY_KIND_INT).
/// Only valid for non-negative keys (UInt8/UInt16/UInt32). Negative keys fall back to SwissTable.
pub const KEY_KIND_DENSE: u32 = 2;
/// A `{ Int32: Int32 }` map: the SwissTable of [`KEY_KIND_INT`] with 8-byte slots (`i32` key, `i32`
/// value) and an `order` array of `i32`. `value_kind` is `TAG_INT32` or uninitialised. A write it
/// cannot hold (another value tag, a key outside `i32`) widens it in place to [`KEY_KIND_INT`].
/// Kinds above [`KEY_KIND_INT`] are those whose `slots` and `order` are not the generic ones.
pub const KEY_KIND_NARROW: u32 = 3;

/// Maximum flat-array capacity a dense map may grow to. A dense map's value array is indexed
/// directly by key, so a single large/sparse key (e.g. a `UInt32` used as a timestamp/id/hash)
/// would otherwise force a multi-GB allocation. When a key would exceed this, the map spills to a
/// SwissTable (`KEY_KIND_INT`) instead. RAPTOR's stop/route id domains are far below this, so the
/// dense fast path is preserved for the workloads that motivated it; only genuinely sparse
/// large-integer maps fall back. 1<<20 entries ⇒ ≤16 MB flat array (MIXED) / 8 MB (homogeneous).
pub const MAX_DENSE_CAP: u64 = 1 << 20;

// ── Value-kind (the per-map value tag selector) ─────────────────────────────────────────────────
// A real tag is a small u8 (widened to u32). Two sentinels live above the u8 range:
/// No value inserted yet — slots not yet allocated, value width unknown.
const VKIND_UNINIT: u32 = u32::MAX;
/// Heterogeneous values — slots store full 16-byte `TaggedVal`s (the old layout).
const VKIND_MIXED: u32 = u32::MAX - 1;

// Slot byte offsets (SwissTable layout — no hash in slot).
const SLOT_KEY_OFF: usize = 0;
pub const SLOT_VAL_OFF: usize = 8;
/// Slot stride of a homogeneous (non-MIXED) map; the scalar set fast paths rely on it.
const HOMO_STRIDE: usize = SLOT_VAL_OFF + 8;

// Control-byte sentinels.
const CTRL_EMPTY: u8 = 0x00;

/// Width of the value region (bytes) for a given `value_kind`.
#[inline(always)]
fn value_bytes(vk: u32) -> usize {
    if vk == VKIND_MIXED { 16 } else { 8 }
}

/// Stride (bytes) between consecutive slots for a given `value_kind`.
/// Always a multiple of 8, so every slot's key/value words stay 8-aligned.
#[inline(always)]
fn slot_stride(vk: u32) -> usize {
    SLOT_VAL_OFF + value_bytes(vk)
}

// ── Profiling counters (env-gated, zero cost when disabled) ─────────────────────────────────
use std::sync::atomic::AtomicU8;
/// 0 until `LIN_MAP_PROFILE` has been read, then off or 2 (on).
static MAP_PROFILE_STATE: AtomicU8 = AtomicU8::new(0);
const MAP_PROFILE_OFF: u8 = 1;
static MAP_GETS: AtomicU64 = AtomicU64::new(0);
static MAP_CTRL_SKIPS: AtomicU64 = AtomicU64::new(0);
static MAP_KEY_EQ_CALLS: AtomicU64 = AtomicU64::new(0);
static MAP_KEY_EQ_MISS: AtomicU64 = AtomicU64::new(0);
static MAP_H2_FALSE_POS: AtomicU64 = AtomicU64::new(0);

#[cold]
fn init_map_profile_state() -> u8 {
    use std::sync::Once;
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let enabled = std::env::var("LIN_MAP_PROFILE").as_deref() == Ok("1");
        let new_state: u8 = if enabled { 2 } else { MAP_PROFILE_OFF };
        MAP_PROFILE_STATE.store(new_state, Ordering::SeqCst);
        if enabled {
            unsafe { libc::atexit(map_profile_atexit); }
        }
    });
    MAP_PROFILE_STATE.load(Ordering::SeqCst)
}

#[inline(always)]
fn map_profile_state() -> u8 {
    let s = MAP_PROFILE_STATE.load(Ordering::Relaxed);
    if s == 0 { init_map_profile_state() } else { s }
}

extern "C" fn map_profile_atexit() {
    lin_map_profile_print();
}

#[no_mangle]
pub extern "C" fn lin_map_profile_print() {
    if MAP_PROFILE_STATE.load(Ordering::Relaxed) == 2 {
        let gets = MAP_GETS.load(Ordering::Relaxed);
        let skips = MAP_CTRL_SKIPS.load(Ordering::Relaxed);
        let eq_calls = MAP_KEY_EQ_CALLS.load(Ordering::Relaxed);
        let eq_miss = MAP_KEY_EQ_MISS.load(Ordering::Relaxed);
        let h2_fp = MAP_H2_FALSE_POS.load(Ordering::Relaxed);
        let total_probes = skips + eq_calls;
        let probes_per_get = if gets > 0 { total_probes as f64 / gets as f64 } else { 0.0 };
        eprintln!(
            "MAP_PROFILE: gets={gets} total_probe_steps={total_probes} probes/get={probes_per_get:.2} \
             ctrl_skips={skips} ({:.1}%) key_eq_calls={eq_calls} key_eq_miss={eq_miss} h2_false_pos={h2_fp}",
            if total_probes > 0 { skips as f64 / total_probes as f64 * 100.0 } else { 0.0 },
        );
    }
}

/// A hashed map with SwissTable-style control-byte layout.
///
/// `ctrl` is a `cap`-byte array where `ctrl[i] == 0x00` means slot `i` is empty and
/// `ctrl[i] == 0x80 | (hash >> 57)` means slot `i` is occupied. `slots` is a parallel
/// array holding `(key:u64, value:...)` per slot (no hash — see slot offsets above).
///
/// `key_kind` selects the key type: KEY_KIND_STRING (0) or KEY_KIND_INT (1).
/// `value_kind` selects the value width (a tag, or VKIND_UNINIT / VKIND_MIXED).
/// `order` tracks insertion order (raw key bits).
///
/// **Struct field offsets are LOCKED** — the codegen (`inline_map_get_str` in index.rs)
/// accesses `len` @ +4, `cap` @ +8, `slots` @ +16, and `value_kind` @ +36 directly via GEP.
/// Do NOT reorder existing fields without updating those GEP constants.
/// `ctrl` lives at +40 (after `value_kind`) preserving all existing codegen-visible offsets.
#[repr(C)]
pub struct LinMap {
    pub refcount: u32,   // +0
    pub len: u32,        // +4   number of occupied slots
    pub cap: u32,        // +8   table size (power of two)
    pub key_kind: u32,   // +12  KEY_KIND_STRING (0) or KEY_KIND_INT (1)
    pub slots: *mut u8,  // +16  `cap` slots of `slot_stride(value_kind)` bytes; null before first insert
    pub order: *mut u64, // +24  insertion-order key list, length = len, capacity = cap_order
    pub cap_order: u32,  // +32  allocated capacity of `order` array
    pub value_kind: u32, // +36  VKIND_UNINIT / VKIND_MIXED / a real value tag  ← codegen-visible
    pub ctrl: *mut u8,   // +40  `cap` control bytes (SwissTable); null before first insert
    /// +48  [`AUX_UNSIGNED`] when the map's static key type is UNSIGNED (`UInt*`): integer keys are
    /// then formatted as `u64` (display / JSON / key strings / merges into a String map), so a
    /// `UInt64` key ≥ 2^63 is not shown negative. Set from `KEY_FLAG_UNSIGNED` in `lin_map_alloc`.
    /// [`AUX_SIDE`] when `order` has the header of [`crate::map_order`], in which case `cap_order` is 0
    /// and the list may have holes, flagged by [`AUX_HOLES`]. The other bits count the `order` entries free before `order`,
    /// left by keys removed from the front; `cap_order` counts from `order`. Runtime-only (codegen
    /// never reads it). Atomic because a reader closing up holes writes it while other threads read
    /// the map; [`LinMap::aux_bits`] reads it, and a writer of the map changes it with `get_mut`.
    pub aux: AtomicU32,
    /// +52  [`MAP_READ_ONLY`] and [`MAP_UNION_COPIES`], both set by `lin_view_as`. Runtime-only.
    pub read_only: u32,
    /// +56  The [`Shape`](lin_common::shape::Shape) of the values of a map viewed as `AnyVal`, or
    /// null. A record held as a map has here, marked by the low bit, the shape of the type it was
    /// first boxed as (see `shape`). Runtime-only.
    pub shape: std::sync::atomic::AtomicPtr<lin_common::shape::Shape>,
}

pub(crate) const AUX_UNSIGNED: u32 = 1 << 31;
pub(crate) const AUX_SIDE: u32 = 1 << 30;
pub(crate) const AUX_HOLES: u32 = 1 << 29;

impl LinMap {
    #[inline]
    pub(crate) fn aux_bits(&self) -> u32 {
        self.aux.load(Ordering::Relaxed)
    }

    #[inline]
    pub(crate) fn key_unsigned(&self) -> bool {
        self.aux_bits() & AUX_UNSIGNED != 0
    }

    #[inline]
    pub(crate) fn order_skip(&self) -> u32 {
        self.aux_bits() & !(AUX_UNSIGNED | AUX_SIDE | AUX_HOLES)
    }
}

/// A read-only copy, which a write faults on.
pub(crate) const MAP_READ_ONLY: u32 = 1;
/// Parsed data read as a union value: each such value is a copy of the map and may not be written.
pub(crate) const MAP_UNION_COPIES: u32 = 2;
/// Set with [`MAP_READ_ONLY`] on the map a shared record is copied into to be read through a map type.
pub(crate) const MAP_RECORD_COPY: u32 = 4;
/// Set with [`MAP_READ_ONLY`] on every map `frozen()` has sealed.
pub(crate) const MAP_FROZEN: u32 = 8;

/// OR-ed into `lin_map_alloc`'s `key_kind` argument by codegen for an unsigned-keyed map
/// (`{ UInt64: V }` etc.); stripped into `LinMap::aux`.
pub const KEY_FLAG_UNSIGNED: u32 = 0x100;

/// True for an integer-keyed map (SwissTable `KEY_KIND_INT` or flat `KEY_KIND_DENSE`).
#[inline]
pub(crate) unsafe fn map_is_int_keyed(map: *const LinMap) -> bool {
    !map.is_null() && (*map).key_kind != KEY_KIND_STRING
}

/// The key bits of the `i`th entry in iteration order.
#[inline(always)]
pub(crate) unsafe fn order_key(map: *const LinMap, i: usize) -> u64 {
    if (*map).key_kind == KEY_KIND_NARROW {
        *((*map).order as *const i32).add(i) as i64 as u64
    } else {
        wide_order_key(map, i)
    }
}

/// [`order_key`] for a map known not to be narrow.
#[inline(always)]
unsafe fn wide_order_key(map: *const LinMap, i: usize) -> u64 {
    // A function of its own, so that a reader of a plain list needs no frame for the call.
    if crate::map_order::has_holes(map) {
        return crate::map_order::settled_key(map, i);
    }
    *(*map).order.add(i)
}

/// Positions `0..upto` of `order` are about to be read.
#[inline(always)]
pub(crate) unsafe fn settle_order(map: *const LinMap, upto: usize) {
    if crate::map_order::has_holes(map) {
        crate::map_order::settle(map, upto);
    }
}

/// Format an integer map key's raw 64 bits per the map's key signedness.
pub(crate) unsafe fn fmt_int_map_key(map: *const LinMap, raw: u64) -> String {
    if !map.is_null() && (*map).key_unsigned() { format!("{}", raw) } else { format!("{}", raw as i64) }
}

const INITIAL_CAP: u32 = 8; // must be power of two; bumped from 4 for SwissTable probe efficiency
#[inline]
fn over_load(len: u32, cap: u32) -> bool {
    // 7/8 load factor (slightly denser than before since probe is now cache-cheap)
    (len as u64) * 8 >= (cap as u64) * 7
}

// ── Raw slot accessors (byte-offset, stride-aware, no hash) ─────────────────────────────────────

#[inline(always)]
unsafe fn slot_at(base: *mut u8, idx: usize, stride: usize) -> *mut u8 {
    base.add(idx * stride)
}
#[inline(always)]
unsafe fn slot_key(s: *mut u8) -> u64 {
    *(s.add(SLOT_KEY_OFF) as *const u64)
}
#[inline(always)]
unsafe fn set_slot_key(s: *mut u8, k: u64) {
    *(s.add(SLOT_KEY_OFF) as *mut u64) = k;
}

/// Reconstruct an owned `TaggedVal` from a slot's value region (a by-value copy; no RC change).
#[inline(always)]
unsafe fn slot_value_owned(s: *mut u8, vk: u32) -> TaggedVal {
    if vk == VKIND_MIXED {
        std::ptr::read(s.add(SLOT_VAL_OFF) as *const TaggedVal)
    } else {
        TaggedVal { tag: vk as u8, _pad: [0; 7], payload: *(s.add(SLOT_VAL_OFF) as *const u64) }
    }
}

/// Write a value into a slot's value region (value bits only; caller handles RC).
#[inline(always)]
unsafe fn store_slot_value(s: *mut u8, vk: u32, v: &TaggedVal) {
    if vk == VKIND_MIXED {
        std::ptr::write(s.add(SLOT_VAL_OFF) as *mut TaggedVal,
            TaggedVal { tag: v.tag, _pad: [0; 7], payload: v.payload });
    } else {
        *(s.add(SLOT_VAL_OFF) as *mut u64) = v.payload;
    }
}

/// A borrowed `*const TaggedVal` for a slot's value: the slot itself in a mixed map, else `out`,
/// rebuilt from the map's one value kind.
#[inline(always)]
unsafe fn slot_value_ptr(vk: u32, s: *mut u8, out: *mut TaggedVal) -> *const TaggedVal {
    if vk == VKIND_MIXED {
        s.add(SLOT_VAL_OFF) as *const TaggedVal
    } else {
        (*out).tag = vk as u8;
        (*out).payload = *(s.add(SLOT_VAL_OFF) as *const u64);
        out as *const TaggedVal
    }
}

/// Visit the value of every occupied slot of a hash-table (non-dense) map in SLOT order, borrowed
/// by value (16 bytes, no retain, no key lookup). Stops at the first `Err`. Slot order is NOT
/// insertion order; callers that must report the first failure in insertion order re-walk on error.
#[inline(never)]
pub(crate) unsafe fn map_try_for_each_value<E>(
    map: *const LinMap,
    mut f: impl FnMut(&TaggedVal) -> Result<(), E>,
) -> Result<(), E> {
    if map.is_null() || (*map).ctrl.is_null() || (*map).key_kind == KEY_KIND_DENSE {
        return Ok(());
    }
    if (*map).key_kind == KEY_KIND_NARROW {
        for i in 0..(*map).cap as usize {
            if *(*map).ctrl.add(i) != CTRL_EMPTY {
                f(&narrow_value((*narrow_slot(map, i)).value))?;
            }
        }
        return Ok(());
    }
    let cap = (*map).cap as usize;
    let vk = (*map).value_kind;
    let stride = slot_stride(vk);
    let ctrl = (*map).ctrl;
    let base = (*map).slots;
    for i in 0..cap {
        if *ctrl.add(i) == CTRL_EMPTY {
            continue;
        }
        let s = slot_at(base, i, stride);
        let tv = if vk == VKIND_MIXED {
            std::ptr::read(s.add(SLOT_VAL_OFF) as *const TaggedVal)
        } else {
            TaggedVal { tag: vk as u8, _pad: [0; 7], payload: *(s.add(SLOT_VAL_OFF) as *const u64) }
        };
        f(&tv)?;
    }
    Ok(())
}

/// Iterate every occupied slot as `(key_bits, owned TaggedVal)`.
pub(crate) unsafe fn map_for_each_slot(map: *const LinMap, mut f: impl FnMut(u64, TaggedVal)) {
    if map.is_null() { return; }
    // Dense map: iterate via insertion-order list.
    if (*map).key_kind == KEY_KIND_DENSE {
        let len = (*map).len as usize;
        if len == 0 || (*map).order.is_null() { return; }
        let cap = (*map).cap;
        let vk = (*map).value_kind;
        for i in 0..len {
            let key = *(*map).order.add(i);
            if key >= cap as u64 { continue; }
            if !dense_is_present((*map).ctrl, key) { continue; }
            let tv = if vk == VKIND_MIXED {
                std::ptr::read(((*map).slots as *const TaggedVal).add(key as usize))
            } else {
                let payload = *((*map).slots.add(key as usize * 8) as *const u64);
                TaggedVal { tag: vk as u8, _pad: [0; 7], payload }
            };
            f(key, tv);
        }
        return;
    }
    if (*map).ctrl.is_null() {
        return;
    }
    if (*map).key_kind == KEY_KIND_NARROW {
        for i in 0..(*map).cap as usize {
            if *(*map).ctrl.add(i) != CTRL_EMPTY {
                let slot = *narrow_slot(map, i);
                f(slot.key as i64 as u64, narrow_value(slot.value));
            }
        }
        return;
    }
    let cap = (*map).cap as usize;
    let vk = (*map).value_kind;
    let stride = slot_stride(vk);
    let ctrl = (*map).ctrl;
    let base = (*map).slots;
    for i in 0..cap {
        if *ctrl.add(i) == CTRL_EMPTY {
            continue;
        }
        let s = slot_at(base, i, stride);
        f(slot_key(s), slot_value_owned(s, vk));
    }
}

// ── Dense integer-keyed map helpers ──────────────────────────────────────────────────────────────
// For KEY_KIND_DENSE:
//   slots: flat value array indexed by key; each slot is `value_bytes(value_kind)` bytes.
//   ctrl:  presence bitmap; `cap` bits packed into u64 words, 1 = present.
//   cap:   flat array length (keys 0..cap are valid once allocated).

#[inline(always)]
unsafe fn dense_is_present(ctrl: *const u8, key: u64) -> bool {
    let word_idx = (key >> 6) as usize;
    let bit_idx = (key & 63) as u32;
    let word = (ctrl as *const u64).add(word_idx).read_unaligned();
    (word >> bit_idx) & 1 == 1
}

#[inline(always)]
unsafe fn dense_set_present(ctrl: *mut u8, key: u64) {
    let word_idx = (key >> 6) as usize;
    let bit_idx = (key & 63) as u32;
    let ptr = (ctrl as *mut u64).add(word_idx);
    ptr.write_unaligned(ptr.read_unaligned() | (1u64 << bit_idx));
}

/// Number of u64 words needed for the presence bitmap of `cap` entries.
#[inline(always)]
const fn dense_bitmap_words(cap: u32) -> usize {
    ((cap as usize) + 63) / 64
}

unsafe fn dense_bitmap_layout(cap: u32) -> Layout {
    Layout::from_size_align_unchecked(dense_bitmap_words(cap) * 8, 8)
}

unsafe fn dense_vals_layout(cap: u32, vk: u32) -> Layout {
    Layout::from_size_align_unchecked(cap as usize * value_bytes(vk), 8)
}

/// Ensure a dense map can hold key `key` (grow if needed).
unsafe fn dense_ensure_cap(map: *mut LinMap, key: u64) {
    let vk = (*map).value_kind;
    let new_cap = {
        let needed = key + 1;
        let cur = (*map).cap as u64;
        if needed <= cur { return; }
        // Grow to next power of two >= needed, min 8.
        let mut c = cur.max(8);
        while c < needed { c *= 2; }
        c as u32
    };
    let old_cap = (*map).cap;

    // Allocate new bitmap (zeroed = absent).
    let new_bitmap = alloc_zeroed(dense_bitmap_layout(new_cap));
    // Copy old bitmap words (zero-extended for new entries).
    if old_cap > 0 && !(*map).ctrl.is_null() {
        let old_words = dense_bitmap_words(old_cap);
        std::ptr::copy_nonoverlapping((*map).ctrl, new_bitmap, old_words * 8);
    }

    // Allocate new flat value array (zeroed = TAG_NULL payload / missing).
    let new_vals = alloc_zeroed(dense_vals_layout(new_cap, vk));
    // Copy old values.
    if old_cap > 0 && !(*map).slots.is_null() {
        let copy_bytes = old_cap as usize * value_bytes(vk);
        std::ptr::copy_nonoverlapping((*map).slots, new_vals, copy_bytes);
    }

    // Free old.
    if old_cap > 0 {
        if !(*map).ctrl.is_null() {
            dealloc((*map).ctrl, dense_bitmap_layout(old_cap));
        }
        if !(*map).slots.is_null() {
            dealloc((*map).slots, dense_vals_layout(old_cap, vk));
        }
    }

    (*map).ctrl = new_bitmap;
    (*map).slots = new_vals;
    (*map).cap = new_cap;
}

/// Initialize a dense map's backing arrays for the first insert (value_kind now known).
unsafe fn dense_init_first(map: *mut LinMap, vk: u32, key: u64) {
    let cap = {
        let needed = key + 1;
        let mut c = 8u64;
        while c < needed { c *= 2; }
        c as u32
    };
    (*map).ctrl = alloc_zeroed(dense_bitmap_layout(cap));
    (*map).slots = alloc_zeroed(dense_vals_layout(cap, vk));
    (*map).cap = cap;
}

/// A borrowed value of key `key` in a dense map, null if absent.
#[inline(always)]
unsafe fn dense_get(map: *const LinMap, key: u64, out: *mut TaggedVal) -> *const TaggedVal {
    let cap = (*map).cap;
    if cap == 0 || (*map).ctrl.is_null() || key >= cap as u64 {
        return std::ptr::null();
    }
    if !dense_is_present((*map).ctrl, key) {
        return std::ptr::null();
    }
    let vk = (*map).value_kind;
    if vk == VKIND_MIXED {
        ((*map).slots as *const TaggedVal).add(key as usize)
    } else {
        let payload = *((*map).slots.add(key as usize * 8) as *const u64);
        (*out).tag = vk as u8;
        (*out).payload = payload;
        out as *const TaggedVal
    }
}

/// Upgrade a dense map's flat array from homogeneous (8-byte payloads) to MIXED (16-byte TaggedVal).
unsafe fn dense_convert_to_mixed(map: *mut LinMap) {
    let old_vk = (*map).value_kind;
    if old_vk == VKIND_MIXED { return; }
    let cap = (*map).cap;
    if (*map).slots.is_null() {
        // Nothing allocated yet — just record MIXED; alloc will use 16-byte stride.
        (*map).value_kind = VKIND_MIXED;
        return;
    }
    // Allocate new 16-byte-per-slot flat array.
    let new_slots = alloc_zeroed(dense_vals_layout(cap, VKIND_MIXED));
    // Widen old 8-byte payloads into full TaggedVals with the old (homogeneous) tag.
    let old_tag = old_vk as u8;
    for i in 0..cap as usize {
        // Only need to copy the bits; presence bitmap guards actual reads.
        let old_payload = *((*map).slots.add(i * 8) as *const u64);
        let dst = (new_slots as *mut TaggedVal).add(i);
        std::ptr::write(dst, TaggedVal { tag: old_tag, _pad: [0; 7], payload: old_payload });
    }
    dealloc((*map).slots, dense_vals_layout(cap, old_vk));
    (*map).slots = new_slots;
    (*map).value_kind = VKIND_MIXED;
}

/// Insert/overwrite key in a dense map (retains value, manages order list).
unsafe fn dense_set(map: *mut LinMap, key: u64, val: &TaggedVal) {
    // Determine/upgrade value_kind without calling the SwissTable-specific note_value_tag.
    let vk = (*map).value_kind;
    let vtag = val.tag;
    let vk = if vk == VKIND_UNINIT {
        if vkind_stats_on() {
            VK_FIRST[(vtag as usize).min(39)].fetch_add(1, Ordering::Relaxed);
        }
        (*map).value_kind = vtag as u32;
        vtag as u32
    } else if vk != VKIND_MIXED && vk != vtag as u32 {
        if vkind_stats_on() {
            VK_MIXED_CONV.fetch_add(1, Ordering::Relaxed);
        }
        dense_convert_to_mixed(map);
        VKIND_MIXED
    } else {
        vk
    };

    if (*map).ctrl.is_null() {
        dense_init_first(map, vk, key);
    } else {
        dense_ensure_cap(map, key);
    }
    // After dense_ensure_cap, vk may be stale only if we called dense_convert_to_mixed above
    // (which already updated (*map).value_kind). Re-read for the slot writes.
    let vk = (*map).value_kind;
    let is_new = !dense_is_present((*map).ctrl, key);
    if is_new {
        order_push(map, key);
        dense_set_present((*map).ctrl, key);
        if vk == VKIND_MIXED {
            let slot = ((*map).slots as *mut TaggedVal).add(key as usize);
            std::ptr::write(slot, TaggedVal { tag: val.tag, _pad: [0; 7], payload: val.payload });
        } else {
            let slot = (*map).slots.add(key as usize * 8) as *mut u64;
            *slot = val.payload;
        }
        crate::tagged::retain_tagged_payload_pub(val);
        (*map).len += 1;
    } else {
        // Retain the new payload before releasing the old: `val` may alias the old value.
        crate::tagged::retain_tagged_payload_pub(val);
        if vk == VKIND_MIXED {
            let slot = ((*map).slots as *mut TaggedVal).add(key as usize);
            let old = std::ptr::read(slot);
            std::ptr::write(slot, TaggedVal { tag: val.tag, _pad: [0; 7], payload: val.payload });
            crate::tagged::release_tagged_payload_pub(&old);
        } else {
            let slot = (*map).slots.add(key as usize * 8) as *mut u64;
            let old_tv = TaggedVal { tag: vk as u8, _pad: [0; 7], payload: *slot };
            *slot = val.payload;
            crate::tagged::release_tagged_payload_pub(&old_tv);
        }
    }
}

/// Release all values in a dense map (called from lin_map_release).
unsafe fn dense_release_entries(map: *const LinMap) {
    let cap = (*map).cap;
    if cap == 0 || (*map).ctrl.is_null() || (*map).slots.is_null() {
        return;
    }
    let vk = (*map).value_kind;
    // Walk via order list — avoids scanning the whole capacity.
    let len = (*map).len as usize;
    if !(*map).order.is_null() {
        for i in 0..len {
            let key = *(*map).order.add(i);
            if key < cap as u64 && dense_is_present((*map).ctrl, key) {
                if vk == VKIND_MIXED {
                    let slot = ((*map).slots as *const TaggedVal).add(key as usize);
                    crate::tagged::release_tagged_payload_pub(&*slot);
                } else {
                    let payload = *((*map).slots.add(key as usize * 8) as *const u64);
                    let tv = TaggedVal { tag: vk as u8, _pad: [0; 7], payload };
                    crate::tagged::release_tagged_payload_pub(&tv);
                }
            }
        }
    }
    if !(*map).ctrl.is_null() {
        dealloc((*map).ctrl, dense_bitmap_layout(cap));
    }
    if !(*map).slots.is_null() {
        if vk == VKIND_MIXED {
            dealloc((*map).slots, dense_vals_layout(cap, VKIND_MIXED));
        } else if vk != VKIND_UNINIT {
            dealloc((*map).slots, dense_vals_layout(cap, vk));
        }
    }
}

/// Convert a `KEY_KIND_DENSE` map in place to a `KEY_KIND_INT` SwissTable, preserving every entry
/// (with its value refcount) and insertion order. Called when a key would force a pathological dense
/// capacity (> `MAX_DENSE_CAP`) or is negative. After this returns `(*map).key_kind == KEY_KIND_INT`
/// and the caller can proceed on the normal int path.
unsafe fn dense_spill_to_swiss(map: *mut LinMap) {
    let old_ctrl = (*map).ctrl;
    let old_slots = (*map).slots;
    let old_order = (*map).order;
    let old_len = (*map).len;
    let old_cap = (*map).cap;
    let old_cap_order = (*map).cap_order;
    let old_vk = (*map).value_kind;

    // Reset to a FRESH empty INT (SwissTable) map state — identical to `lin_map_alloc(_, KEY_KIND_INT)`:
    // a valid power-of-two `cap` (ctrl/slots stay lazily null until the first insert allocates them at
    // `cap`), and a NEWLY allocated `order` list (the reinsert loop reads the OLD order list, so the new
    // one must be a separate allocation to avoid read/write aliasing). NOTE: must NOT leave `cap = 0` —
    // the int path's `ensure_capacity` would then allocate a zero-size table and `find_slot_int` would
    // probe out of bounds (segfault).
    (*map).key_kind = KEY_KIND_INT;
    (*map).ctrl = std::ptr::null_mut();
    (*map).slots = std::ptr::null_mut();
    (*map).order = alloc_order(INITIAL_CAP);
    (*map).cap = INITIAL_CAP;
    (*map).cap_order = INITIAL_CAP;
    (*map).len = 0;
    (*map).value_kind = VKIND_UNINIT;

    // Re-insert each entry in insertion order. The store retains the value (+1); we then release the
    // dense copy (−1), so the value's refcount is unchanged and ownership transfers dense → swiss.
    // The dense backing arrays are freed RAW below (no per-value release), completing the transfer.
    if !old_order.is_null() && old_cap > 0 && !old_slots.is_null() && !old_ctrl.is_null() {
        for i in 0..old_len as usize {
            let key = *old_order.add(i);
            if key >= old_cap as u64 || !dense_is_present(old_ctrl, key) {
                continue;
            }
            let tv = if old_vk == VKIND_MIXED {
                std::ptr::read((old_slots as *const TaggedVal).add(key as usize))
            } else {
                let payload = *(old_slots.add(key as usize * 8) as *const u64);
                TaggedVal { tag: old_vk as u8, _pad: [0; 7], payload }
            };
            map_store_int(map, key as i64, &tv);
            crate::tagged::release_tagged_payload_pub(&tv);
        }
    }

    // Free the old dense backing arrays (raw — values already transferred above).
    if old_cap > 0 {
        if !old_ctrl.is_null() {
            dealloc(old_ctrl, dense_bitmap_layout(old_cap));
        }
        if !old_slots.is_null() {
            if old_vk == VKIND_MIXED {
                dealloc(old_slots, dense_vals_layout(old_cap, VKIND_MIXED));
            } else if old_vk != VKIND_UNINIT {
                dealloc(old_slots, dense_vals_layout(old_cap, old_vk));
            }
        }
    }
    if old_cap_order > 0 && !old_order.is_null() {
        dealloc(old_order as *mut u8, order_layout(old_cap_order));
    }
}

// ── END dense helpers ──────────────────────────────────────────────────────────────────────────

// ── Narrow `{ Int32: Int32 }` maps ([`KEY_KIND_NARROW`]) ───────────────────────────────────────

#[repr(C)]
#[derive(Clone, Copy)]
struct NarrowSlot {
    key: i32,
    value: i32,
}

#[inline(always)]
unsafe fn narrow_slot(map: *const LinMap, idx: usize) -> *mut NarrowSlot {
    ((*map).slots as *mut NarrowSlot).add(idx)
}

#[inline(always)]
fn narrow_value(value: i32) -> TaggedVal {
    TaggedVal { tag: TAG_INT32, _pad: [0; 7], payload: value as i64 as u64 }
}

unsafe fn narrow_slots_layout(cap: u32) -> Layout {
    Layout::array::<NarrowSlot>(cap as usize).unwrap_unchecked()
}

unsafe fn narrow_order_layout(cap: u32) -> Layout {
    Layout::array::<i32>(cap as usize).unwrap_unchecked()
}

/// The slot holding `key`, or the empty one where it would go. The tables are allocated.
#[inline(always)]
unsafe fn narrow_find(map: *const LinMap, key: i32) -> usize {
    let hash = int_key_hash(key as i64 as u64);
    let h2 = h2_of(hash);
    let ctrl = (*map).ctrl;
    let mask = (*map).cap as usize - 1;
    let mut idx = hash as usize & mask;
    loop {
        let c = *ctrl.add(idx);
        if c == CTRL_EMPTY || c == h2 && (*narrow_slot(map, idx)).key == key {
            return idx;
        }
        idx = (idx + 1) & mask;
    }
}

/// The value under `key`, or null.
#[inline]
unsafe fn narrow_lookup(map: *const LinMap, key: i64) -> *mut i32 {
    let Ok(key) = i32::try_from(key) else { return std::ptr::null_mut() };
    if (*map).len == 0 {
        return std::ptr::null_mut();
    }
    let idx = narrow_find(map, key);
    if *(*map).ctrl.add(idx) == CTRL_EMPTY {
        std::ptr::null_mut()
    } else {
        std::ptr::addr_of_mut!((*narrow_slot(map, idx)).value)
    }
}

/// The value word of `key`, inserted as zero when absent.
#[inline(always)]
unsafe fn narrow_entry(map: *mut LinMap, key: i32, is_new: &mut bool) -> *mut i32 {
    *is_new = false;
    if (*map).ctrl.is_null() {
        (*map).ctrl = alloc_ctrl((*map).cap);
        (*map).slots = alloc(narrow_slots_layout((*map).cap));
    }
    let mut idx = narrow_find(map, key);
    if *(*map).ctrl.add(idx) == CTRL_EMPTY {
        if over_load((*map).len + 1, (*map).cap) {
            narrow_grow(map);
            idx = narrow_find(map, key);
        }
        if (*map).len >= (*map).cap_order {
            narrow_order_grow(map);
        }
        *((*map).order as *mut i32).add((*map).len as usize) = key;
        *(*map).ctrl.add(idx) = h2_of(int_key_hash(key as i64 as u64));
        narrow_slot(map, idx).write(NarrowSlot { key, value: 0 });
        (*map).value_kind = TAG_INT32 as u32;
        (*map).len += 1;
        *is_new = true;
    }
    std::ptr::addr_of_mut!((*narrow_slot(map, idx)).value)
}

#[cold]
#[inline(never)]
unsafe fn narrow_grow(map: *mut LinMap) {
    let (old_cap, old_ctrl, old_slots) = ((*map).cap, (*map).ctrl, (*map).slots as *mut NarrowSlot);
    let cap = old_cap * 2;
    (*map).cap = cap;
    (*map).ctrl = alloc_ctrl(cap);
    (*map).slots = alloc(narrow_slots_layout(cap));
    for i in 0..old_cap as usize {
        if *old_ctrl.add(i) != CTRL_EMPTY {
            let slot = *old_slots.add(i);
            let idx = narrow_find(map, slot.key);
            *(*map).ctrl.add(idx) = *old_ctrl.add(i);
            narrow_slot(map, idx).write(slot);
        }
    }
    dealloc(old_ctrl, ctrl_layout(old_cap));
    dealloc(old_slots as *mut u8, narrow_slots_layout(old_cap));
}

#[cold]
#[inline(never)]
unsafe fn narrow_order_grow(map: *mut LinMap) {
    let cap = (*map).cap_order * 2;
    let order = alloc(narrow_order_layout(cap)) as *mut i32;
    std::ptr::copy_nonoverlapping((*map).order as *const i32, order, (*map).len as usize);
    dealloc((*map).order as *mut u8, narrow_order_layout((*map).cap_order));
    (*map).order = order as *mut u64;
    (*map).cap_order = cap;
}

/// Turn a narrow map into the [`KEY_KIND_INT`] map with the same entries. Every entry keeps its
/// slot, since the hash of a key does not change.
#[cold]
#[inline(never)]
unsafe fn narrow_widen(map: *mut LinMap) {
    let (cap, ctrl) = ((*map).cap, (*map).ctrl);
    let order = alloc_order((*map).cap_order);
    for i in 0..(*map).len as usize {
        *order.add(i) = order_key(map, i);
    }
    dealloc((*map).order as *mut u8, narrow_order_layout((*map).cap_order));
    (*map).order = order;
    if !ctrl.is_null() {
        let slots = alloc_slots(cap, HOMO_STRIDE);
        for i in 0..cap as usize {
            if *ctrl.add(i) != CTRL_EMPTY {
                let narrow = *narrow_slot(map, i);
                let slot = slot_at(slots, i, HOMO_STRIDE);
                set_slot_key(slot, narrow.key as i64 as u64);
                *(slot.add(SLOT_VAL_OFF) as *mut u64) = narrow.value as i64 as u64;
            }
        }
        dealloc((*map).slots, narrow_slots_layout(cap));
        (*map).slots = slots;
    }
    (*map).key_kind = KEY_KIND_INT;
}

#[inline(never)]
unsafe fn narrow_store(map: *mut LinMap, key: i64, val: *const TaggedVal) {
    if !val.is_null() && (*val).tag == TAG_INT32 {
        if let Ok(narrow) = i32::try_from(key) {
            let mut is_new = false;
            *narrow_entry(map, narrow, &mut is_new) = (*val).payload as i32;
            return;
        }
    }
    narrow_widen(map);
    map_store_int(map, key, val);
}

unsafe fn narrow_drop(map: *mut LinMap) {
    if !(*map).ctrl.is_null() {
        dealloc((*map).ctrl, ctrl_layout((*map).cap));
        dealloc((*map).slots, narrow_slots_layout((*map).cap));
    }
    dealloc((*map).order as *mut u8, narrow_order_layout((*map).cap_order));
    dealloc(map as *mut u8, map_header_layout());
}

/// The fused read-modify-write of a map the program types `{ Int32: Int32 }`: the value word of
/// `key`, inserted as zero when absent. `out[0]` says whether it was; `out[1]` whether the word is
/// the 4 bytes of a narrow map rather than the 8 of a [`KEY_KIND_INT`] one. Null, changing nothing,
/// as [`lin_map_upsert_slot_int`] declines.
#[no_mangle]
pub unsafe extern "C" fn lin_map_upsert_value_i32(map: *mut LinMap, key: i64, out: *mut [u8; 2]) -> *mut u8 {
    *out = [0, 0];
    if map.is_null() {
        return std::ptr::null_mut();
    }
    if upsert_slot_usable(map, KEY_KIND_NARROW, TAG_INT32) {
        let Ok(key) = i32::try_from(key) else { return std::ptr::null_mut() };
        let mut is_new = false;
        let value = narrow_entry(map, key, &mut is_new);
        *out = [is_new as u8, 1];
        return value as *mut u8;
    }
    let slot = lin_map_upsert_slot_int(map, key, TAG_INT32, out as *mut u8);
    if slot.is_null() { slot } else { slot.add(SLOT_VAL_OFF) }
}

// ── END narrow maps ────────────────────────────────────────────────────────────────────────────

unsafe fn map_header_layout() -> Layout {
    Layout::from_size_align_unchecked(
        std::mem::size_of::<LinMap>(),
        std::mem::align_of::<LinMap>(),
    )
}

unsafe fn slots_layout(cap: u32, stride: usize) -> Layout {
    Layout::from_size_align_unchecked(stride * cap as usize, 8)
}

/// Allocate an uninitialised slot table of `cap` slots at `stride` bytes each. Every reader checks
/// the slot's control byte before touching it, and every insert writes the whole slot.
unsafe fn alloc_slots(cap: u32, stride: usize) -> *mut u8 {
    alloc(slots_layout(cap, stride))
}

unsafe fn ctrl_layout(cap: u32) -> Layout {
    Layout::from_size_align_unchecked(cap as usize, 1)
}

/// Allocate a zeroed control-byte array (all CTRL_EMPTY = 0x00).
unsafe fn alloc_ctrl(cap: u32) -> *mut u8 {
    alloc_zeroed(ctrl_layout(cap))
}

pub(crate) unsafe fn order_layout(cap: u32) -> Layout {
    Layout::from_size_align_unchecked(
        std::mem::size_of::<u64>() * cap as usize,
        std::mem::align_of::<u64>(),
    )
}

pub(crate) unsafe fn alloc_order(cap: u32) -> *mut u64 {
    alloc(order_layout(cap)) as *mut u64
}

#[inline(always)]
unsafe fn order_push(map: *mut LinMap, key: u64) {
    let len = (*map).len;
    if len >= (*map).cap_order {
        if crate::map_order::has_side(map) {
            return crate::map_order::push(map, key);
        }
        order_grow(map);
    }
    *(*map).order.add(len as usize) = key;
}

/// Room for one more key: the free entries before `order` when they are a quarter of the
/// allocation or more, else twice the allocation.
unsafe fn order_grow(map: *mut LinMap) {
    let (len, cap, skip) = ((*map).len, (*map).cap_order, (*map).order_skip());
    let base = (*map).order.sub(skip as usize);
    let total = cap + skip;
    let new_order = if skip >= total / 4 && skip > 0 {
        std::ptr::copy((*map).order, base, len as usize);
        (*map).cap_order = total;
        base
    } else {
        let new_cap = if total == 0 { INITIAL_CAP } else { total * 2 };
        let new_order = alloc_order(new_cap);
        std::ptr::copy_nonoverlapping((*map).order, new_order, len as usize);
        if total > 0 {
            dealloc(base as *mut u8, order_layout(total));
        }
        (*map).cap_order = new_cap;
        new_order
    };
    (*map).order = new_order;
    *(*map).aux.get_mut() &= AUX_UNSIGNED;
}

// ── Hash functions ───────────────────────────────────────────────────────────────────────────

#[inline]
fn string_hash_word(bytes: &[u8]) -> u64 {
    crate::string::string_hash_word(bytes)
}

/// Hash word for String keys. Uses `LinString.hash` cache when available.
#[inline]
pub(crate) unsafe fn hash_string_key(key: *const LinString) -> u64 {
    if key.is_null() {
        return 1;
    }
    let h = LinString::load_hash(key);
    if h != 0 {
        return h;
    }
    LinString::get_or_init_hash(key)
}

/// Hash for Int keys: a folded 64x64->128 multiply plus one xor-shift (one `mul`, no dependent
/// multiply chain). The low bits pick the slot and the top seven the control byte; both are well
/// mixed for sequential, strided and clustered keys. `0` is a possible output (no caller treats
/// it specially: occupancy lives in the control bytes).
#[inline(always)]
pub(crate) fn int_key_hash(k: u64) -> u64 {
    let m = ((k ^ 0x9E37_79B9_7F4A_7C15) as u128).wrapping_mul(0xA076_1D64_78BD_642F_u128);
    let h = (m as u64) ^ ((m >> 64) as u64);
    h ^ (h >> 32)
}

/// Compute the h2 control byte for a given full hash.
/// Occupied: high bit set + 7 bits of hash. Never equals CTRL_EMPTY (0x00).
#[inline(always)]
fn h2_of(hash: u64) -> u8 {
    0x80 | ((hash >> 57) as u8)
}

// ── Key equality ─────────────────────────────────────────────────────────────────────────────

/// Equality of two byte slices, with the short cases (up to 16 bytes, which is nearly every map
/// key) done as a few overlapping loads instead of a `memcmp` call.
#[inline(always)]
pub(crate) fn bytes_eq(a: &[u8], b: &[u8]) -> bool {
    let n = a.len();
    if n != b.len() {
        return false;
    }
    let (pa, pb) = (a.as_ptr(), b.as_ptr());
    // SAFETY: both slices hold `n` bytes and every read below stays within `n`.
    unsafe {
        if n > 16 {
            long_bytes_eq(a, b)
        } else if n >= 8 {
            let r = |p: *const u8, at: usize| (p.add(at) as *const u64).read_unaligned();
            r(pa, 0) == r(pb, 0) && r(pa, n - 8) == r(pb, n - 8)
        } else if n >= 4 {
            let r = |p: *const u8, at: usize| (p.add(at) as *const u32).read_unaligned();
            r(pa, 0) == r(pb, 0) && r(pa, n - 4) == r(pb, n - 4)
        } else {
            n == 0 || (*pa == *pb && *pa.add(n / 2) == *pb.add(n / 2) && *pa.add(n - 1) == *pb.add(n - 1))
        }
    }
}

/// Out of line, so that a probe which inlines [`bytes_eq`] saves no registers around a call.
#[inline(never)]
fn long_bytes_eq(a: &[u8], b: &[u8]) -> bool {
    a == b
}

#[inline]
unsafe fn string_key_eq(a: *const LinString, b: *const LinString) -> bool {
    if a == b {
        return true;
    }
    if a.is_null() || b.is_null() {
        return false;
    }
    let (al, bl) = ((*a).len, (*b).len);
    if al != bl {
        return false;
    }
    let ha = LinString::load_hash(a);
    let hb = LinString::load_hash(b);
    if ha != 0 && hb != 0 && ha != hb {
        return false;
    }
    let aa = std::slice::from_raw_parts((*a).data.as_ptr(), al as usize);
    let bb = std::slice::from_raw_parts((*b).data.as_ptr(), bl as usize);
    bytes_eq(aa, bb)
}

// ── Slot finder (String kind) — SwissTable ctrl-byte probe ──────────────────────────────────

/// The number of control bytes [`next_candidate`] tests at once.
#[cfg(target_arch = "x86_64")]
const GROUP: usize = 16;

/// The slots a probe tests one at a time before turning to [`next_candidate`].
const SCALAR_STEPS: usize = 4;

/// The linear probe from `home` over the control bytes of a table of `mask + 1` slots: the first
/// slot whose byte is `h2` and for which `hit` holds, or else the first empty slot. The table must
/// have an empty slot.
#[inline(always)]
unsafe fn probe_ctrl(ctrl: *const u8, mask: usize, h2: u8, home: usize, mut hit: impl FnMut(usize) -> bool) -> usize {
    let mut idx = home;
    for _ in 0..SCALAR_STEPS {
        let c = *ctrl.add(idx);
        if c == CTRL_EMPTY || c == h2 && hit(idx) {
            return idx;
        }
        idx = (idx + 1) & mask;
    }
    loop {
        idx = next_candidate(ctrl, mask, h2, idx);
        if *ctrl.add(idx) == CTRL_EMPTY || hit(idx) {
            return idx;
        }
        idx = (idx + 1) & mask;
    }
}

/// The first slot from `start`, probing linearly, whose control byte is `h2` or empty. Groups of
/// control bytes are aligned to the start of the array, whose length is a multiple of [`GROUP`].
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn next_candidate(ctrl: *const u8, mask: usize, h2: u8, start: usize) -> usize {
    use std::arch::x86_64::{
        __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_or_si128, _mm_set1_epi8, _mm_setzero_si128,
    };
    if mask < GROUP - 1 {
        return next_candidate_bytewise(ctrl, mask, h2, start);
    }
    let wanted = _mm_set1_epi8(h2 as i8);
    let found = |group: usize| {
        let bytes = _mm_loadu_si128(ctrl.add(group) as *const __m128i);
        let either = _mm_or_si128(_mm_cmpeq_epi8(bytes, wanted), _mm_cmpeq_epi8(bytes, _mm_setzero_si128()));
        _mm_movemask_epi8(either) as u32
    };
    let mut group = start & !(GROUP - 1);
    let mut matches = found(group) & (!0u32 << (start & (GROUP - 1)));
    while matches == 0 {
        group = (group + GROUP) & mask;
        matches = found(group);
    }
    group + matches.trailing_zeros() as usize
}

#[cfg(not(target_arch = "x86_64"))]
#[inline(always)]
unsafe fn next_candidate(ctrl: *const u8, mask: usize, h2: u8, start: usize) -> usize {
    next_candidate_bytewise(ctrl, mask, h2, start)
}

#[inline(always)]
unsafe fn next_candidate_bytewise(ctrl: *const u8, mask: usize, h2: u8, start: usize) -> usize {
    let mut idx = start;
    loop {
        let c = *ctrl.add(idx);
        if c == CTRL_EMPTY || c == h2 {
            return idx;
        }
        idx = (idx + 1) & mask;
    }
}

/// Find the slot index for `key` (String map). Returns the matching slot index or the first
/// empty slot (ctrl == 0x00); loads a slot only on a ctrl-byte hit.
#[inline]
pub(crate) unsafe fn find_slot_string(map: *const LinMap, key: *const LinString, khash: u64) -> usize {
    probe_string(map, key, khash)
}

/// The body of [`find_slot_string`], for the lookups hot enough to want it without a call.
#[inline(always)]
unsafe fn probe_string(map: *const LinMap, key: *const LinString, khash: u64) -> usize {
    let mask = (*map).cap as usize - 1;
    let stride = slot_stride((*map).value_kind);
    let base = (*map).slots;
    probe_ctrl((*map).ctrl, mask, h2_of(khash), khash as usize & mask, |idx| unsafe {
        string_key_eq(slot_key(slot_at(base, idx, stride)) as *const LinString, key)
    })
}

/// [`probe_string`] for a key given as its bytes.
#[inline(always)]
unsafe fn probe_bytes(map: *const LinMap, bytes: &[u8], khash: u64) -> usize {
    let mask = (*map).cap as usize - 1;
    let stride = slot_stride((*map).value_kind);
    let base = (*map).slots;
    probe_ctrl((*map).ctrl, mask, h2_of(khash), khash as usize & mask, |idx| unsafe {
        let key = slot_key(slot_at(base, idx, stride)) as *const LinString;
        bytes_eq(std::slice::from_raw_parts((*key).data.as_ptr(), (*key).len as usize), bytes)
    })
}

#[cold]
unsafe fn find_slot_string_profiled(map: *const LinMap, key: *const LinString, khash: u64) -> usize {
    let cap = (*map).cap as usize;
    let mask = cap - 1;
    let h2 = h2_of(khash);
    let ctrl = (*map).ctrl;
    let stride = slot_stride((*map).value_kind);
    let base = (*map).slots;
    let mut idx = (khash as usize) & mask;
    for _ in 0..cap {
        let c = *ctrl.add(idx);
        if c == CTRL_EMPTY {
            MAP_KEY_EQ_CALLS.fetch_add(1, Ordering::Relaxed);
            return idx;
        }
        if c != h2 {
            MAP_CTRL_SKIPS.fetch_add(1, Ordering::Relaxed);
            idx = (idx + 1) & mask;
            continue;
        }
        // ctrl byte matches h2 — load slot and compare key
        MAP_KEY_EQ_CALLS.fetch_add(1, Ordering::Relaxed);
        let slot = slot_at(base, idx, stride);
        if string_key_eq(slot_key(slot) as *const LinString, key) {
            return idx;
        }
        MAP_KEY_EQ_MISS.fetch_add(1, Ordering::Relaxed);
        MAP_H2_FALSE_POS.fetch_add(1, Ordering::Relaxed);
        idx = (idx + 1) & mask;
    }
    idx
}

// ── Slot finder (Int kind) ────────────────────────────────────────────────────────────────────

/// Find the slot index for an Int key (raw i64 as u64). Probes via ctrl bytes first.
#[inline]
unsafe fn find_slot_int(map: *const LinMap, key_bits: u64, khash: u64) -> usize {
    let cap = (*map).cap as usize;
    let mask = cap - 1;
    let h2 = h2_of(khash);
    let ctrl = (*map).ctrl;
    let stride = slot_stride((*map).value_kind);
    let base = (*map).slots;
    let mut idx = (khash as usize) & mask;
    for _ in 0..cap {
        let c = *ctrl.add(idx);
        if c == CTRL_EMPTY {
            return idx;
        }
        if c == h2 {
            let slot = slot_at(base, idx, stride);
            if slot_key(slot) == key_bits {
                return idx;
            }
        }
        idx = (idx + 1) & mask;
    }
    idx
}

// ── grow / mixed-upgrade ───────────────────────────────────────────────────────────────────────

/// Double the table size and re-insert all live entries.
/// Recomputes the hash from the key (string: cached hash; int: int_key_hash) — no hash stored in slot.
unsafe fn grow(map: *mut LinMap) {
    let old_cap = (*map).cap;
    let old_ctrl = (*map).ctrl;
    let old_slots = (*map).slots;
    let vk = (*map).value_kind;
    let stride = slot_stride(vk);
    let val_bytes = value_bytes(vk);
    let new_cap = if old_cap == 0 { INITIAL_CAP } else { old_cap * 2 };
    let new_ctrl = alloc_ctrl(new_cap);
    let new_slots = alloc_slots(new_cap, stride);
    (*map).ctrl = new_ctrl;
    (*map).slots = new_slots;
    (*map).cap = new_cap;
    let mask = (new_cap - 1) as usize;
    let is_int = (*map).key_kind == KEY_KIND_INT;
    for i in 0..old_cap as usize {
        if *old_ctrl.add(i) == CTRL_EMPTY {
            continue;
        }
        let src = slot_at(old_slots, i, stride);
        let key = slot_key(src);
        // Recompute hash from key (strings have it cached; ints are a fast mixer).
        let h = if is_int { int_key_hash(key) } else { hash_string_key(key as *const LinString) };
        let h2 = h2_of(h);
        let mut dst_idx = (h as usize) & mask;
        loop {
            if *new_ctrl.add(dst_idx) == CTRL_EMPTY {
                *new_ctrl.add(dst_idx) = h2;
                let dst = slot_at(new_slots, dst_idx, stride);
                set_slot_key(dst, key);
                std::ptr::copy_nonoverlapping(
                    src.add(SLOT_VAL_OFF), dst.add(SLOT_VAL_OFF), val_bytes);
                break;
            }
            dst_idx = (dst_idx + 1) & mask;
        }
    }
    if old_cap > 0 {
        if !old_ctrl.is_null() {
            dealloc(old_ctrl, ctrl_layout(old_cap));
        }
        if !old_slots.is_null() {
            dealloc(old_slots, slots_layout(old_cap, stride));
        }
    }
}

/// Upgrade a homogeneous map to MIXED: widen every slot's value region from 8 to 16 bytes.
/// Slot positions and ctrl bytes are preserved (same h2 → same probe path); only layout widens.
unsafe fn convert_to_mixed(map: *mut LinMap) {
    let old_vk = (*map).value_kind;
    if old_vk == VKIND_MIXED {
        return;
    }
    if (*map).ctrl.is_null() {
        // Nothing allocated yet — just record MIXED; the first alloc will use the wide stride.
        (*map).value_kind = VKIND_MIXED;
        return;
    }
    let cap = (*map).cap;
    let old_stride = slot_stride(old_vk);
    let new_stride = slot_stride(VKIND_MIXED);
    let old_slots = (*map).slots;
    let new_slots = alloc_slots(cap, new_stride);
    let ctrl = (*map).ctrl;
    for i in 0..cap as usize {
        if *ctrl.add(i) == CTRL_EMPTY {
            continue;
        }
        let src = slot_at(old_slots, i, old_stride);
        let dst = slot_at(new_slots, i, new_stride);
        set_slot_key(dst, slot_key(src));
        // Expand the 8-byte payload into a full TaggedVal with the old (homogeneous) tag.
        let payload = *(src.add(SLOT_VAL_OFF) as *const u64);
        std::ptr::write(dst.add(SLOT_VAL_OFF) as *mut TaggedVal,
            TaggedVal { tag: old_vk as u8, _pad: [0; 7], payload });
    }
    dealloc(old_slots, slots_layout(cap, old_stride));
    (*map).slots = new_slots;
    (*map).value_kind = VKIND_MIXED;
    // ctrl is unchanged — occupancy is the same.
}

// ── Value-kind diagnostics (env-gated LIN_VKIND_STATS=1, zero cost when off) ─────────────────────
static VKIND_STATS_ON: AtomicU8 = AtomicU8::new(0); // 0=uninit 1=off 2=on
static VK_FIRST: [AtomicU64; 40] = {
    const Z: AtomicU64 = AtomicU64::new(0);
    [Z; 40]
};
static VK_MIXED_CONV: AtomicU64 = AtomicU64::new(0);
static VK_SLOT_BYTES_HOMO: AtomicU64 = AtomicU64::new(0);

#[inline(always)]
fn vkind_stats_on() -> bool {
    match VKIND_STATS_ON.load(Ordering::Relaxed) {
        0 => vkind_stats_init(),
        s => s == 2,
    }
}

#[cold]
fn vkind_stats_init() -> bool {
    use std::sync::Once;
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let on = std::env::var("LIN_VKIND_STATS").as_deref() == Ok("1");
        VKIND_STATS_ON.store(if on { 2 } else { 1 }, Ordering::SeqCst);
        if on { unsafe { libc::atexit(vkind_stats_atexit); } }
    });
    VKIND_STATS_ON.load(Ordering::SeqCst) == 2
}
extern "C" fn vkind_stats_atexit() {
    let mixed = VK_MIXED_CONV.load(Ordering::Relaxed);
    let mut total = 0u64;
    eprint!("VKIND_STATS: first-insert tag histogram: ");
    for (t, c) in VK_FIRST.iter().enumerate() {
        let n = c.load(Ordering::Relaxed);
        if n > 0 { eprint!("tag{t}={n} "); total += n; }
    }
    eprintln!("\nVKIND_STATS: total_maps_first_inserted={total} mixed_conversions={mixed} \
        homogeneous={}", total.saturating_sub(mixed));
}

/// Establish / upgrade `value_kind` for an incoming value tag, converting to MIXED on a mismatch.
#[inline]
unsafe fn note_value_tag(map: *mut LinMap, vtag: u8) {
    let vk = (*map).value_kind;
    if vk == VKIND_UNINIT {
        (*map).value_kind = vtag as u32;
        if vkind_stats_on() {
            VK_FIRST[(vtag as usize).min(39)].fetch_add(1, Ordering::Relaxed);
        }
    } else if vk != VKIND_MIXED && vk != vtag as u32 {
        if vkind_stats_on() {
            VK_MIXED_CONV.fetch_add(1, Ordering::Relaxed);
        }
        convert_to_mixed(map);
    }
    let _ = &VK_SLOT_BYTES_HOMO;
}

/// Re-tag a HOMOGENEOUS float map between Float32 and Float64 in place so its `value_kind` equals
/// `want` (the statically-typed element tag). Data decoded from JSON (`fromJson` is zero-copy) holds
/// TAG_FLOAT64 payloads even when the static type is `{ String: Float32 }`; the get-set-fusion
/// codegen reads/writes the raw 8-byte slot payload under the STATIC tag, so the payload encoding
/// must match it (f32 bits in the low 32 vs f64 bits). The slot width is 8 bytes either way, so the
/// layout is unchanged — only payloads are converted (f64 -> f32 rounds, as the Float32 type
/// demands; f32 -> f64 is exact). No-op for any other `value_kind`.
unsafe fn normalize_float_kind(map: *mut LinMap, want: u8) {
    use crate::tagged::{TAG_FLOAT32, TAG_FLOAT64};
    let vk = (*map).value_kind;
    if (want != TAG_FLOAT32 && want != TAG_FLOAT64)
        || (vk != TAG_FLOAT32 as u32 && vk != TAG_FLOAT64 as u32)
        || vk == want as u32
    {
        return;
    }
    if !(*map).ctrl.is_null() {
        let stride = slot_stride(vk);
        let ctrl = (*map).ctrl;
        for i in 0..(*map).cap as usize {
            if *ctrl.add(i) == CTRL_EMPTY {
                continue;
            }
            let p = slot_at((*map).slots, i, stride).add(SLOT_VAL_OFF) as *mut u64;
            *p = if want == TAG_FLOAT32 {
                (f64::from_bits(*p) as f32).to_bits() as u64
            } else {
                (f32::from_bits(*p as u32) as f64).to_bits()
            };
        }
    }
    (*map).value_kind = want as u32;
}

/// Ensure `ctrl` + `slots` are allocated and have room for one more entry.
/// The no-grow case is a two-compare inline check; allocation and rehash stay out of line.
#[inline(always)]
unsafe fn ensure_capacity(map: *mut LinMap) {
    if !(*map).ctrl.is_null() && !over_load((*map).len + 1, (*map).cap) {
        return;
    }
    ensure_capacity_slow(map);
}

#[cold]
#[inline(never)]
unsafe fn ensure_capacity_slow(map: *mut LinMap) {
    if (*map).ctrl.is_null() {
        // First insert: allocate ctrl + slots.
        let stride = slot_stride((*map).value_kind);
        (*map).ctrl = alloc_ctrl((*map).cap);
        (*map).slots = alloc_slots((*map).cap, stride);
    } else {
        grow(map);
    }
}

// ── Public API ───────────────────────────────────────────────────────────────────────────────

/// Allocate a new `LinMap` with the given `key_kind`.
/// `hint` is the expected initial capacity; sized to the next power-of-two >= max(hint, INITIAL_CAP).
/// Ctrl + slot bytes are allocated lazily on the first insert (once value width is known).
#[no_mangle]
pub unsafe extern "C" fn lin_map_alloc(hint: u32, key_kind: u32) -> *mut LinMap {
    let cap = hint.next_power_of_two().max(INITIAL_CAP);
    let ptr = alloc(map_header_layout()) as *mut LinMap;
    (*ptr).refcount = 1;
    (*ptr).len = 0;
    (*ptr).cap = cap;
    (*ptr).key_kind = key_kind & !KEY_FLAG_UNSIGNED;
    let aux = if key_kind & KEY_FLAG_UNSIGNED != 0 { AUX_UNSIGNED } else { 0 };
    std::ptr::addr_of_mut!((*ptr).aux).write(AtomicU32::new(aux));
    (*ptr).slots = std::ptr::null_mut();
    (*ptr).ctrl = std::ptr::null_mut();
    (*ptr).order = if (*ptr).key_kind == KEY_KIND_NARROW {
        alloc(narrow_order_layout(cap)) as *mut u64
    } else {
        alloc_order(cap)
    };
    (*ptr).cap_order = cap;
    (*ptr).value_kind = VKIND_UNINIT;
    (*ptr).read_only = 0;
    std::ptr::addr_of_mut!((*ptr).shape).write(std::sync::atomic::AtomicPtr::default());
    ptr
}

/// An empty map with the key kind of `map`.
pub(crate) unsafe fn lin_map_alloc_like(map: *const LinMap) -> *mut LinMap {
    let dense = (*map).key_kind == KEY_KIND_DENSE;
    let kind = if dense { KEY_KIND_INT } else { (*map).key_kind };
    let flag = if (*map).key_unsigned() { KEY_FLAG_UNSIGNED } else { 0 };
    lin_map_alloc((*map).len, kind | flag)
}

/// Set the value under a key in the form `map_for_each_slot` gives it.
pub(crate) unsafe fn lin_map_set_raw_key(map: *mut LinMap, key: u64, value: &TaggedVal) {
    if map_is_int_keyed(map) {
        lin_map_set_int(map, key as i64, value);
    } else {
        lin_map_set(map, key as *mut LinString, value);
    }
}

/// Allocate a `LinMap` pre-committed to MIXED value layout (full 16-byte `TaggedVal` slots).
pub(crate) unsafe fn lin_map_alloc_mixed(hint: u32, key_kind: u32) -> *mut LinMap {
    let m = lin_map_alloc(hint, key_kind);
    (*m).value_kind = VKIND_MIXED;
    m
}

/// Allocate a string-keyed `LinMap` already committed to string values, with its tables allocated, so the first
/// insert takes the same fast path as the rest (a CSV row's `{ String: String }`).
pub(crate) unsafe fn lin_map_alloc_str_values(hint: u32) -> *mut LinMap {
    let m = lin_map_alloc(hint, KEY_KIND_STRING);
    (*m).value_kind = crate::tagged::TAG_STR as u32;
    ensure_capacity_slow(m);
    m
}

/// The slot of each of `keys` in a String map, for [`string_map_holds`].
pub(crate) unsafe fn string_map_slots(map: *const LinMap, keys: impl Iterator<Item = *mut LinString>) -> Vec<u32> {
    keys.map(|key| find_slot_string(map, key, hash_string_key(key)) as u32).collect()
}

/// True when `map` is a mortal, unconverted map of string values holding exactly `keys`, the same
/// key objects in the same insertion order, each still in its slot of `slots`.
pub(crate) unsafe fn string_map_holds(
    map: *const LinMap,
    cap: u32,
    slots: &[u32],
    keys: impl Iterator<Item = *mut LinString>,
) -> bool {
    if (*map).key_kind != KEY_KIND_STRING
        || (*map).value_kind != crate::tagged::TAG_STR as u32
        || (*map).len as usize != slots.len()
        || (*map).cap != cap
        || (*map).read_only != 0
        || crate::map_order::has_side(map)
        || !crate::shape::map_shape(map).is_null()
    {
        return false;
    }
    keys.zip(slots).enumerate().all(|(i, (key, &slot))| {
        let slot = slot as usize;
        *(*map).order.add(i) == key as u64
            && *(*map).ctrl.add(slot) != CTRL_EMPTY
            && slot_key(slot_at((*map).slots, slot, HOMO_STRIDE)) == key as u64
    })
}

/// The string value of slot `slot` of a map [`string_map_holds`] accepted, to be replaced in place.
pub(crate) unsafe fn string_map_value(map: *mut LinMap, slot: u32) -> *mut *mut LinString {
    slot_at((*map).slots, slot as usize, HOMO_STRIDE).add(SLOT_VAL_OFF) as *mut *mut LinString
}

/// A store into an immortal map (a module global's container) immortalises the stored value.
#[cfg(feature = "shared-rc")]
#[inline]
unsafe fn store_into_immortal(map: *const LinMap, val: *const TaggedVal) {
    if (*map).refcount >= crate::string::IMMORTAL_RC && !val.is_null() {
        crate::frozen::immortalize_stored((*val).tag, (*val).payload);
    }
}

/// Overwrite the value of a slot of `map`, committed to the counted tag of `val`. False, with nothing
/// done, for an immortal map, which immortalises what it is given (`store_into_immortal`).
#[inline(always)]
unsafe fn replace_counted(map: *const LinMap, slot: *mut u8, val: *const TaggedVal) -> bool {
    #[cfg(feature = "shared-rc")]
    if (*map).refcount >= crate::string::IMMORTAL_RC {
        return false;
    }
    let value = slot.add(SLOT_VAL_OFF) as *mut u64;
    let old = *value;
    if old != (*val).payload {
        crate::tagged::retain_tagged_payload_pub(&*val);
        *value = (*val).payload;
        // Last, as releasing the old value can run code that reaches this map.
        crate::tagged::release_tagged_payload_pub(&TaggedVal { tag: (*val).tag, _pad: [0; 7], payload: old });
    }
    true
}

/// Insert / overwrite `key -> *val` (String map).
///
/// A value stored into a map already committed to its tag, under a key whose hash is cached, needs no
/// layout change: an overwrite stores the payload and a fresh insert fills the empty slot (when the
/// table has room). Everything else takes `map_store_slow`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_set(map: *mut LinMap, key: *mut LinString, val: *const TaggedVal) {
    map_set_inline(map, key, val);
}

/// [`lin_map_set`], inlined into it and into its writer which refuses a read-only map. The ordinary
/// store needs no frame of its own.
#[inline(always)]
pub(crate) unsafe fn map_set_inline(map: *mut LinMap, key: *mut LinString, val: *const TaggedVal) {
    if !map.is_null() && ((*map).key_kind != KEY_KIND_STRING || !crate::shape::map_shape(map).is_null()) {
        return set_converting(map, key, val);
    }
    map_store(map, key, val);
}

#[inline(never)]
unsafe fn set_converting(map: *mut LinMap, key: *mut LinString, val: *const TaggedVal) {
    if !map.is_null() && (*map).key_kind != KEY_KIND_STRING {
        rekey_or_fault(map, KEY_KIND_STRING);
    }
    if !map.is_null() && !crate::shape::map_shape(map).is_null() {
        let converted = crate::shape::conform_entry(map, val);
        map_store(map, key, converted.as_ref().map_or(val, |value| &value.0 as *const TaggedVal));
        return;
    }
    map_store(map, key, val);
}

/// [`lin_map_set`] without the element type check: for a map the runtime is building, which has
/// none. It cannot fault.
#[inline]
pub(crate) unsafe fn map_store(map: *mut LinMap, key: *mut LinString, val: *const TaggedVal) {
    if !map.is_null() && !val.is_null() && !key.is_null()
        && (*map).key_kind == KEY_KIND_STRING
        && !(*map).ctrl.is_null()
    {
        let tag = (*val).tag;
        let payload = (*val).payload;
        let vk = (*map).value_kind;
        let khash = LinString::load_hash(key);
        // A counted value in a fresh slot of a map committed to its tag is as cheap, bar one reference count, as a scalar.
        let counted = !is_scalar_tag(tag);
        if vk == tag as u32 && khash != 0 {
            debug_assert_eq!(slot_stride(vk), HOMO_STRIDE);
            let h2 = h2_of(khash);
            let ctrl = (*map).ctrl;
            let base = (*map).slots;
            let mask = (*map).cap as usize - 1;
            let idx = probe_ctrl(ctrl, mask, h2, khash as usize & mask, |idx| unsafe {
                string_key_eq(slot_key(slot_at(base, idx, HOMO_STRIDE)) as *const LinString, key)
            });
            let slot = slot_at(base, idx, HOMO_STRIDE);
            if *ctrl.add(idx) == CTRL_EMPTY {
                // A store into an immortal map immortalises the value (`store_into_immortal`): leave that to the slow path.
                #[cfg(feature = "shared-rc")]
                if counted && (*map).refcount >= crate::string::IMMORTAL_RC {
                    return map_store_slow(map, key, val);
                }
                if !over_load((*map).len + 1, (*map).cap) && (*map).len < (*map).cap_order {
                    *(*map).order.add((*map).len as usize) = key as u64;
                    *ctrl.add(idx) = h2;
                    #[cfg(feature = "shared-rc")]
                    if (*map).refcount >= crate::string::IMMORTAL_RC {
                        crate::frozen::immortalize_stored(crate::tagged::TAG_STR, key as u64);
                    }
                    lin_string_inc_ref(key);
                    if counted {
                        crate::tagged::retain_tagged_payload_pub(&*val);
                    }
                    set_slot_key(slot, key as u64);
                    *(slot.add(SLOT_VAL_OFF) as *mut u64) = payload;
                    (*map).len += 1;
                    return;
                }
            } else if !counted {
                *(slot.add(SLOT_VAL_OFF) as *mut u64) = payload;
                return;
            } else if replace_counted(map, slot, val) {
                return;
            }
        }
    }
    map_store_slow(map, key, val);
}

#[inline(never)]
unsafe fn map_store_slow(map: *mut LinMap, key: *mut LinString, val: *const TaggedVal) {
    if map.is_null() { return; }
    if (*map).key_kind != KEY_KIND_STRING {
        rekey_if_empty(map, KEY_KIND_STRING);
    }
    #[cfg(feature = "shared-rc")]
    store_into_immortal(map, val);
    let null_tv = TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 };
    let val_copy: TaggedVal = if val.is_null() { null_tv } else { *val };
    let val_ref: &TaggedVal = &val_copy;
    note_value_tag(map, val_ref.tag);
    ensure_capacity(map);
    let vk = (*map).value_kind;
    let stride = slot_stride(vk);
    let khash = hash_string_key(key);
    let h2 = h2_of(khash);
    let idx = find_slot_string(map, key, khash);
    let ctrl_byte = (*map).ctrl.add(idx);
    let slot = slot_at((*map).slots, idx, stride);
    if *ctrl_byte == CTRL_EMPTY {
        // Fresh insert.
        #[cfg(feature = "shared-rc")]
        if (*map).refcount >= crate::string::IMMORTAL_RC {
            crate::frozen::immortalize_stored(crate::tagged::TAG_STR, key as u64);
        }
        order_push(map, key as u64);
        *ctrl_byte = h2;
        lin_string_inc_ref(key);
        set_slot_key(slot, key as u64);
        store_slot_value(slot, vk, val_ref);
        crate::tagged::retain_tagged_payload_pub(val_ref);
        (*map).len += 1;
    } else {
        // Retain the new payload before releasing the old: `val` may alias the old value.
        let old = slot_value_owned(slot, vk);
        crate::tagged::retain_tagged_payload_pub(val_ref);
        store_slot_value(slot, vk, val_ref);
        crate::tagged::release_tagged_payload_pub(&old);
    }
}

/// The address of the string stored under `key`, for appending to it in place; null when the entry
/// is absent or holds something else.
#[no_mangle]
pub unsafe extern "C" fn lin_map_string_slot(map: *const LinMap, key: *const LinString) -> *mut *mut LinString {
    lin_map_pointer_slot(map, key, crate::tagged::TAG_STR as u32) as *mut *mut LinString
}

/// The address of the pointer to the value of kind `tag` stored under `key`, for extending that
/// value in place; null when the entry is absent or holds something else.
#[no_mangle]
pub unsafe extern "C" fn lin_map_pointer_slot(map: *const LinMap, key: *const LinString, tag: u32) -> *mut *mut u8 {
    // A null slot makes the caller store through the setters, which fault on a read-only map.
    if (!map.is_null() && (*map).read_only & MAP_READ_ONLY != 0) || map_value(map, key).map_or(true, |value| value.tag as u32 != tag) {
        return std::ptr::null_mut();
    }
    let vk = (*map).value_kind;
    let khash = hash_string_key(key);
    let slot = (*map).slots.add(find_slot_string(map, key, khash) * slot_stride(vk));
    slot.add(SLOT_VAL_OFF + if vk == VKIND_MIXED { std::mem::offset_of!(TaggedVal, payload) } else { 0 }) as *mut *mut u8
}

/// Look up `key` (String map). Returns a borrowed pointer, null if absent. See
/// [`lin_map_get_int_into`] for `out`.
#[no_mangle]
pub unsafe extern "C" fn lin_map_get_into(
    map: *const LinMap,
    key: *const LinString,
    out: *mut TaggedVal,
) -> *const TaggedVal {
    // A string key never matches an int-keyed map (SwissTable or dense). Dense maps' `ctrl` is a
    // presence bitmap (`cap/8` bytes), so probing it as `cap` control bytes read out of bounds (#256).
    if map.is_null() || (*map).ctrl.is_null() || (*map).len == 0 || (*map).key_kind != KEY_KIND_STRING {
        return std::ptr::null();
    }
    let khash = hash_string_key(key);
    // Unset, or profiling is on.
    if MAP_PROFILE_STATE.load(Ordering::Relaxed) != MAP_PROFILE_OFF {
        return map_get_first_or_profiled(map, key, khash, out);
    }
    value_in_slot(map, probe_string(map, key, khash), out)
}

/// The value under `key` in a String map, borrowed by value.
#[inline]
pub(crate) unsafe fn map_value(map: *const LinMap, key: *const LinString) -> Option<TaggedVal> {
    let mut out = TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 };
    lin_map_get_into(map, key, &mut out).as_ref().copied()
}

#[cold]
#[inline(never)]
unsafe fn map_get_first_or_profiled(
    map: *const LinMap,
    key: *const LinString,
    khash: u64,
    out: *mut TaggedVal,
) -> *const TaggedVal {
    let idx = if map_profile_state() == 2 {
        MAP_GETS.fetch_add(1, Ordering::Relaxed);
        find_slot_string_profiled(map, key, khash)
    } else {
        find_slot_string(map, key, khash)
    };
    value_in_slot(map, idx, out)
}

/// The borrowed value in slot `idx` of a hash table, null when the slot is empty.
#[inline(always)]
unsafe fn value_in_slot(map: *const LinMap, idx: usize, out: *mut TaggedVal) -> *const TaggedVal {
    let vk = (*map).value_kind;
    if *(*map).ctrl.add(idx) == CTRL_EMPTY {
        std::ptr::null()
    } else {
        slot_value_ptr(vk, slot_at((*map).slots, idx, slot_stride(vk)), out)
    }
}

/// Insert / overwrite `key -> *val` (Int map, or dense map). Scalar values into a map already
/// committed to that tag take the RC-free fast path described on `lin_map_set`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_set_int(map: *mut LinMap, key: i64, val: *const TaggedVal) {
    map_set_int_inline(map, key, val);
}

/// [`lin_map_set_int`], inlined into it and into its writer which refuses a read-only map. The ordinary
/// store needs no frame of its own.
#[inline(always)]
pub(crate) unsafe fn map_set_int_inline(map: *mut LinMap, key: i64, val: *const TaggedVal) {
    if !map.is_null() && ((*map).key_kind == KEY_KIND_STRING || !crate::shape::map_shape(map).is_null()) {
        return set_int_converting(map, key, val);
    }
    map_store_int(map, key, val);
}

/// [`lin_map_set_int`] refusing a read-only map. The mark is asked for in one test with the shape, so
/// that the ordinary store pays for neither.
#[inline(always)]
pub(crate) unsafe fn map_set_int_refusing(map: *mut LinMap, key: i64, val: *const TaggedVal) {
    if !map.is_null() {
        // The raw shape word: whatever it marks, `set_int_converting` looks again.
        let shape = (*map).shape.load(std::sync::atomic::Ordering::Relaxed) as usize;
        let marks = shape | ((*map).read_only & MAP_READ_ONLY) as usize;
        if marks != 0 || (*map).key_kind == KEY_KIND_STRING {
            return set_int_marked(map, key, val);
        }
    }
    map_store_int(map, key, val);
}

#[inline(never)]
unsafe fn set_int_marked(map: *mut LinMap, key: i64, val: *const TaggedVal) {
    crate::view::check_writable(map);
    set_int_converting(map, key, val);
}

#[inline(never)]
unsafe fn set_int_converting(map: *mut LinMap, key: i64, val: *const TaggedVal) {
    if !map.is_null() && (*map).key_kind == KEY_KIND_STRING {
        rekey_or_fault(map, KEY_KIND_INT);
    }
    if !map.is_null() && !crate::shape::map_shape(map).is_null() {
        map_store_int_shaped(map, key, val);
        return;
    }
    map_store_int(map, key, val);
}

/// Out of line, to keep the frame a conversion needs out of every other store.
#[inline(never)]
unsafe fn map_store_int_shaped(map: *mut LinMap, key: i64, val: *const TaggedVal) {
    let converted = crate::shape::conform_entry(map, val);
    map_store_int(map, key, converted.as_ref().map_or(val, |value| &value.0 as *const TaggedVal));
}

/// [`lin_map_set_int`] without the element type check, as [`map_store`].
#[inline]
pub(crate) unsafe fn map_store_int(map: *mut LinMap, key: i64, val: *const TaggedVal) {
    if !map.is_null() && (*map).key_kind != KEY_KIND_INT {
        if (*map).key_kind == KEY_KIND_NARROW {
            narrow_store(map, key, val);
            return;
        }
    } else if !map.is_null() && !val.is_null() && !(*map).ctrl.is_null() {
        let tag = (*val).tag;
        let payload = (*val).payload;
        if (*map).value_kind == tag as u32 && is_scalar_tag(tag) {
            debug_assert_eq!(slot_stride((*map).value_kind), HOMO_STRIDE);
            let key_bits = key as u64;
            let khash = int_key_hash(key_bits);
            let h2 = h2_of(khash);
            let ctrl = (*map).ctrl;
            let base = (*map).slots;
            let mask = (*map).cap as usize - 1;
            let mut idx = (khash as usize) & mask;
            for _ in 0..=mask {
                let c = *ctrl.add(idx);
                if c == CTRL_EMPTY {
                    if !over_load((*map).len + 1, (*map).cap) && (*map).len < (*map).cap_order {
                        let slot = slot_at(base, idx, HOMO_STRIDE);
                        *(*map).order.add((*map).len as usize) = key_bits;
                        *ctrl.add(idx) = h2;
                        set_slot_key(slot, key_bits);
                        *(slot.add(SLOT_VAL_OFF) as *mut u64) = payload;
                        (*map).len += 1;
                        return;
                    }
                    break;
                }
                if c == h2 {
                    let slot = slot_at(base, idx, HOMO_STRIDE);
                    if slot_key(slot) == key_bits {
                        *(slot.add(SLOT_VAL_OFF) as *mut u64) = payload;
                        return;
                    }
                }
                idx = (idx + 1) & mask;
            }
        }
    }
    map_store_int_slow(map, key, val);
}

/// [`replace_counted`] for the entry of an Int map under `key`; false when it has none.
#[inline(always)]
unsafe fn replace_counted_int(map: *const LinMap, key: u64, val: *const TaggedVal) -> bool {
    let khash = int_key_hash(key);
    let idx = find_slot_int(map, key, khash);
    *(*map).ctrl.add(idx) != CTRL_EMPTY && replace_counted(map, slot_at((*map).slots, idx, HOMO_STRIDE), val)
}

#[inline(never)]
unsafe fn map_store_int_slow(map: *mut LinMap, key: i64, val: *const TaggedVal) {
    if map.is_null() { return; }
    if !val.is_null()
        && (*map).key_kind == KEY_KIND_INT
        && !(*map).ctrl.is_null()
        && (*map).value_kind == (*val).tag as u32
        && !is_scalar_tag((*val).tag)
        && replace_counted_int(map, key as u64, val)
    {
        return;
    }
    #[cfg(feature = "shared-rc")]
    store_into_immortal(map, val);
    let null_tv = TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 };
    let val_copy: TaggedVal = if val.is_null() { null_tv } else { *val };
    let val_ref: &TaggedVal = &val_copy;
    if (*map).key_kind == KEY_KIND_STRING {
        rekey_if_empty(map, KEY_KIND_INT);
    }
    // Dense path: direct flat-array set (O(1), no hashing) — but only for non-negative keys within
    // the dense capacity ceiling. A negative or large/sparse key would force a pathological flat
    // array, so spill to a SwissTable and fall through to the normal int path.
    if (*map).key_kind == KEY_KIND_DENSE {
        if key >= 0 && (key as u64) < MAX_DENSE_CAP {
            dense_set(map, key as u64, val_ref);
            return;
        }
        dense_spill_to_swiss(map);
        // key_kind is now KEY_KIND_INT — fall through.
    }
    note_value_tag(map, val_ref.tag);
    ensure_capacity(map);
    let vk = (*map).value_kind;
    let stride = slot_stride(vk);
    let key_bits = key as u64;
    let khash = int_key_hash(key_bits);
    let h2 = h2_of(khash);
    let idx = find_slot_int(map, key_bits, khash);
    let ctrl_byte = (*map).ctrl.add(idx);
    let slot = slot_at((*map).slots, idx, stride);
    if *ctrl_byte == CTRL_EMPTY {
        order_push(map, key_bits);
        *ctrl_byte = h2;
        set_slot_key(slot, key_bits);
        store_slot_value(slot, vk, val_ref);
        crate::tagged::retain_tagged_payload_pub(val_ref);
        (*map).len += 1;
    } else {
        let old = slot_value_owned(slot, vk);
        crate::tagged::retain_tagged_payload_pub(val_ref);
        store_slot_value(slot, vk, val_ref);
        crate::tagged::release_tagged_payload_pub(&old);
    }
}

/// Look up `key` (Int map, or dense map). Returns a borrowed pointer, null if absent. A value of a
/// map with one value kind is rebuilt into the 16-byte `out` (in compiled code an entry-block stack
/// slot at the call site), so the result is valid until `out` is next written.
#[no_mangle]
pub unsafe extern "C" fn lin_map_get_int_into(map: *const LinMap, key: i64, out: *mut TaggedVal) -> *const TaggedVal {
    if map.is_null() { return std::ptr::null(); }
    // Dense path: O(1) flat-array lookup (no hash, no probe, no branch-on-ctrl-byte).
    if (*map).key_kind > KEY_KIND_INT {
        if (*map).key_kind == KEY_KIND_NARROW {
            let value = narrow_lookup(map, key);
            if value.is_null() {
                return std::ptr::null();
            }
            (*out).tag = TAG_INT32;
            (*out).payload = *value as i64 as u64;
            return out;
        }
        if key < 0 { return std::ptr::null(); }
        return dense_get(map, key as u64, out);
    }
    if (*map).ctrl.is_null() || (*map).len == 0 {
        return std::ptr::null();
    }
    let key_bits = key as u64;
    let khash = int_key_hash(key_bits);
    value_in_slot(map, find_slot_int(map, key_bits, khash), out)
}

/// Cache hints for a loop over a list of records that looks each record's key up in `map`: starts, for
/// records after `i` of the `len` in `data`, the reads their lookups will make. The key is `key_off`
/// bytes into a record and of `key_kind` 0 `Int32`, 1 `UInt32`, 2 a 64-bit integer or 3 a String.
/// Bit `n` of `value_mask` names a pointer `8n` bytes into a record found, whose target is read too.
/// Each step of a lookup reads what the one before it fetched, so the steps run at falling distances.
/// Reads only.
///
/// # Safety
/// `map` is null or a map, and `data` holds `len` record pointers, each null or live.
#[no_mangle]
pub unsafe extern "C" fn lin_prefetch_lookup(
    map: *const LinMap,
    data: *const *const u8,
    i: u64,
    len: u64,
    key_off: u32,
    key_kind: u32,
    value_mask: u64,
) {
    if map.is_null() || (*map).ctrl.is_null() {
        return;
    }
    if (key_kind == 3) != ((*map).key_kind == KEY_KIND_STRING) {
        return;
    }
    let key = |ahead: u64| -> Option<u64> {
        let j = i.wrapping_add(ahead);
        if j >= len {
            return None;
        }
        let record = *data.add(j as usize);
        if record.is_null() {
            return None;
        }
        let at = record.add(key_off as usize);
        Some(match key_kind {
            0 => *(at as *const i32) as i64 as u64,
            1 => *(at as *const u32) as u64,
            _ => *(at as *const u64),
        })
    };
    // A String key is read through a pointer of its own, fetched ahead with the record's fields.
    let (table, value, fields) = (if key_kind == 3 { 12 } else { 16 }, 8, 4);
    if let Some(k) = key(table) {
        prefetch_home(map, k, key_kind);
    }
    if (*map).key_kind == KEY_KIND_NARROW {
        return;
    }
    if let Some((_, found)) = key(value).and_then(|k| likely_value(map, k, key_kind)) {
        prefetch_read(found);
    }
    if value_mask == 0 {
        return;
    }
    let Some((tag, record)) = key(fields).and_then(|k| likely_value(map, k, key_kind)) else { return };
    if tag != crate::tagged::TAG_RECORD as u32 || record.is_null() {
        return;
    }
    // The record may have another layout than the one the offsets are of.
    let size = crate::sealed::header_size(record);
    let mut mask = value_mask;
    while mask != 0 {
        let at = mask.trailing_zeros() as usize * 8;
        mask &= mask - 1;
        if at + 8 <= size {
            prefetch_read(*(record.add(at) as *const *const u8));
        }
    }
}

/// The value kind and value word of the first entry whose control byte matches `key`'s. The keys are
/// not compared: a String key's is behind a pointer this would wait on (it is fetched ahead instead),
/// and a wrong entry only makes a wasted hint.
#[inline]
unsafe fn likely_value(map: *const LinMap, key: u64, key_kind: u32) -> Option<(u32, *const u8)> {
    let vk = (*map).value_kind;
    if (*map).key_kind == KEY_KIND_DENSE {
        if key >= (*map).cap as u64 || !dense_is_present((*map).ctrl, key) || vk == VKIND_MIXED {
            return None;
        }
        return Some((vk, *((*map).slots as *const *const u8).add(key as usize)));
    }
    let hash = if key_kind == 3 { hash_string_key(key as *const LinString) } else { int_key_hash(key) };
    let mask = (*map).cap as usize - 1;
    let h2 = h2_of(hash);
    for step in 0..16 {
        let idx = (hash as usize + step) & mask;
        let ctrl = *(*map).ctrl.add(idx);
        if ctrl == CTRL_EMPTY {
            return None;
        }
        if ctrl == h2 {
            let slot = slot_at((*map).slots, idx, slot_stride(vk));
            if key_kind == 3 {
                prefetch_read(*(slot as *const *const u8));
            }
            if vk == VKIND_MIXED {
                return None;
            }
            return Some((vk, *(slot.add(SLOT_VAL_OFF) as *const *const u8)));
        }
    }
    None
}

/// Fetch the table entry a lookup of `key` starts at.
#[inline]
unsafe fn prefetch_home(map: *const LinMap, key: u64, key_kind: u32) {
    let cap = (*map).cap as u64;
    let vk = (*map).value_kind;
    if (*map).key_kind == KEY_KIND_DENSE {
        if key < cap {
            prefetch_read((*map).ctrl.add((key / 64 * 8) as usize));
            prefetch_read((*map).slots.add(key as usize * value_bytes(vk)));
        }
        return;
    }
    let hash = if key_kind == 3 { hash_string_key(key as *const LinString) } else { int_key_hash(key) };
    let idx = (hash & (cap - 1)) as usize;
    let stride = if (*map).key_kind == KEY_KIND_NARROW { std::mem::size_of::<NarrowSlot>() } else { slot_stride(vk) };
    prefetch_read((*map).ctrl.add(idx));
    prefetch_read((*map).slots.add(idx * stride));
}

/// Fetch the targets of the pointers bit `n` of `mask` names, `8n` bytes into a record some elements
/// after `i` of the `len` in `data`. Only where the same targets of the record at `i` and the one after
/// it lie apart: blocks in list order are the processor's own prefetching's to fetch, and even reading
/// a later record to find them disturbs it.
///
/// # Safety
/// `data` holds `len` record pointers, those from `i` on each null or a live record the named words lie
/// inside.
#[no_mangle]
pub unsafe extern "C" fn lin_prefetch_fields(data: *const *const u8, i: u64, len: u64, mut mask: u64) {
    const DISTANCE: u64 = 12;
    const NEAR: usize = 4096;
    let j = i.wrapping_add(DISTANCE);
    if i >= len || j >= len {
        return;
    }
    let here = *data.add(i as usize);
    let next = *data.add(i as usize + 1);
    if here.is_null() || next.is_null() {
        return;
    }
    let mut apart = 0u64;
    while mask != 0 {
        let at = mask.trailing_zeros() as usize * 8;
        let word = mask & mask.wrapping_neg();
        mask &= mask - 1;
        if (*(here.add(at) as *const usize)).abs_diff(*(next.add(at) as *const usize)) > NEAR {
            apart |= word;
        }
    }
    if apart == 0 {
        return;
    }
    let record = *data.add(j as usize);
    if record.is_null() {
        return;
    }
    while apart != 0 {
        let at = apart.trailing_zeros() as usize * 8;
        apart &= apart - 1;
        prefetch_read(*(record.add(at) as *const *const u8));
    }
}

/// Ask for the line at `p` ahead of a read. Any address is allowed.
#[inline(always)]
fn prefetch_read(p: *const u8) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(p as *const i8);
    }
    #[cfg(target_arch = "aarch64")]
    unsafe {
        std::arch::asm!("prfm pldl1keep, [{0}]", in(reg) p, options(nostack, readonly, preserves_flags));
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    let _ = p;
}

/// The value under `key` in an Int or dense map, borrowed by value.
#[inline]
pub(crate) unsafe fn map_value_int(map: *const LinMap, key: i64) -> Option<TaggedVal> {
    let mut out = TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 };
    lin_map_get_int_into(map, key, &mut out).as_ref().copied()
}

/// Decode a BOXED map key: `Some(Ok(i64))` for an integer tag, `Some(Err(LinString*))` for a string,
/// `None` otherwise.
#[inline]
unsafe fn tagged_map_key(key: *const TaggedVal) -> Option<Result<i64, *mut LinString>> {
    if key.is_null() { return None; }
    let k = &*key;
    match k.tag {
        crate::tagged::TAG_INT32 => Some(Ok((k.payload as i32) as i64)),
        crate::tagged::TAG_INT64 | crate::tagged::TAG_UINT64 => Some(Ok(k.payload as i64)),
        crate::tagged::TAG_STR => Some(Err(k.payload as *mut LinString)),
        _ => None,
    }
}

/// Look up a BOXED key whose static type is a generic `K` (ADR-026): the type-erased body of a
/// `<K, V>(m: { K: V })` generic cannot know at compile time whether the map is String- or
/// Int-keyed, so dispatch on the key's runtime tag. Returns a borrowed pointer, or null if absent or
/// the key kind does not match the map's.
#[no_mangle]
pub unsafe extern "C" fn lin_map_get_tagged_key_into(
    map: *const LinMap,
    key: *const TaggedVal,
    out: *mut TaggedVal,
) -> *const TaggedVal {
    if map.is_null() { return std::ptr::null(); }
    let is_int_map = map_is_int_keyed(map);
    match tagged_map_key(key) {
        Some(Ok(i)) if is_int_map => lin_map_get_int_into(map, i, out),
        Some(Err(s)) if !is_int_map => lin_map_get_into(map, s, out),
        _ => std::ptr::null(),
    }
}

/// Make `map`, allocated for the other kind of key, ready for keys of `kind` ([`KEY_KIND_STRING`] or
/// [`KEY_KIND_INT`]), and say whether it now is. A type-erased `var m: { K: V } = {}` is allocated
/// String-keyed, and an empty map passes `is { K: V }` whatever it was allocated for, so an empty map
/// with no storage takes the kind; the tables of the kinds are not compatible, so no other does. A
/// narrow map is widened in either case, so that the generic stores never write into its layout.
#[cold]
unsafe fn rekey_if_empty(map: *mut LinMap, kind: u32) -> bool {
    if (*map).key_kind == KEY_KIND_NARROW {
        narrow_widen(map);
    }
    let empty = (*map).len == 0 && (*map).ctrl.is_null() && (*map).slots.is_null();
    if empty {
        (*map).key_kind = kind;
    }
    empty
}

/// [`rekey_if_empty`] for a store the program asked for: a map that cannot take the key faults.
#[cold]
unsafe fn rekey_or_fault(map: *mut LinMap, kind: u32) {
    if !rekey_if_empty(map, kind) {
        crate::fault::runtime_fault(if kind == KEY_KIND_STRING {
            "map key kind mismatch: String key stored into an Int-keyed map"
        } else {
            "map key kind mismatch: Int key stored into a String-keyed map"
        });
    }
}

/// Insert / overwrite with a BOXED generic key (ADR-026; the set twin of `lin_map_get_tagged_key_into`).
/// A type-erased `var m: { K: V } = {}` is allocated String-keyed; while it is still EMPTY (no
/// entries and no backing storage yet) it is re-committed to the kind of the first key stored, so an
/// int-keyed `fromEntries` builds a real Int map (and a String key re-commits an empty Int / Dense
/// map). A key whose kind does not match a NON-empty map is a runtime fault — never silently
/// dropped (unreachable for well-typed code).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_set_tagged_key(map: *mut LinMap, key: *const TaggedVal, val: *const TaggedVal) {
    if !map.is_null() && (*map).read_only & crate::map::MAP_READ_ONLY != 0 {
        crate::view::fault_read_only_map(map);
    }
    if map.is_null() { return; }
    let is_int_map = map_is_int_keyed(map);
    match tagged_map_key(key) {
        Some(Ok(i)) => {
            if !is_int_map {
                rekey_or_fault(map, KEY_KIND_INT);
            }
            lin_map_set_int(map, i, val);
        }
        Some(Err(s)) => {
            if is_int_map {
                rekey_or_fault(map, KEY_KIND_STRING);
            }
            lin_map_set(map, s, val);
        }
        // Not a String / integer key (Null, Bool, Float, …). A declared map key type must be
        // String, an integer, or a string-literal union (resolve.rs), and when a generic `K` is
        // bound from a non-map argument the checker applies the same rule at the call (ADR-026,
        // `{}` fallback in `infer_call`). A dynamic `AnyVal` value can still carry any tag at
        // runtime, so this is a fault rather than a silent drop.
        None => crate::fault::runtime_fault("map key must be a String or an integer"),
    }
}

/// The value under the key `key_ptr[..key_len]`, borrowed by value.
#[inline]
pub(crate) unsafe fn map_value_bytes(map: *const LinMap, key_ptr: *const u8, key_len: u32) -> Option<TaggedVal> {
    let mut out = TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 };
    lin_map_get_bytes_into(map, key_ptr, key_len, &mut out).as_ref().copied()
}

/// Lookup by raw UTF-8 key bytes — avoids allocating a temporary `LinString`.
#[no_mangle]
pub unsafe extern "C" fn lin_map_get_bytes_into(
    map: *const LinMap,
    key_ptr: *const u8,
    key_len: u32,
    out: *mut TaggedVal,
) -> *const TaggedVal {
    if map.is_null() || (*map).ctrl.is_null() || (*map).len == 0 || (*map).key_kind != KEY_KIND_STRING {
        return std::ptr::null();
    }
    let bytes = std::slice::from_raw_parts(key_ptr, key_len as usize);
    value_in_slot(map, probe_bytes(map, bytes, string_hash_word(bytes)), out)
}

/// Upsert by raw UTF-8 key bytes — avoids allocating a temporary `LinString` on hit.
/// On a NEW key (miss): materialises a `LinString` via `lin_string_from_bytes` (rc=1),
/// stores it as the slot key, and retains the value (matching `lin_map_set` RC contract).
/// On an EXISTING key (hit): overwrites the value only, no string allocation.
/// RC contract mirrors `lin_map_set` exactly: the value's inner payload is RETAINED (+1).
/// `key_ptr` / `key_len` must remain valid until this call returns (the source string
/// stays alive for the duration of the get+set window, which is the caller's guarantee).
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_set_bytes(
    map: *mut LinMap,
    key_ptr: *const u8,
    key_len: u32,
    val: *const TaggedVal,
) {
    if map.is_null() { return; }
    if (*map).key_kind != KEY_KIND_STRING {
        rekey_or_fault(map, KEY_KIND_STRING);
    }
    if crate::shape::map_shape(map).is_null() {
        map_store_bytes(map, key_ptr, key_len, val);
        return;
    }
    let converted = crate::shape::conform_entry(map, val);
    map_store_bytes(map, key_ptr, key_len, converted.as_ref().map_or(val, |value| &value.0 as *const TaggedVal));
}

/// [`lin_map_set_bytes`] without the element type check, as [`map_store`].
pub(crate) unsafe fn map_store_bytes(map: *mut LinMap, key_ptr: *const u8, key_len: u32, val: *const TaggedVal) {
    if map.is_null() { return; }
    if (*map).key_kind != KEY_KIND_STRING {
        rekey_if_empty(map, KEY_KIND_STRING);
    }
    #[cfg(feature = "shared-rc")]
    store_into_immortal(map, val);
    let null_tv = TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 };
    let val_copy: TaggedVal = if val.is_null() { null_tv } else { *val };
    let val_ref: &TaggedVal = &val_copy;
    note_value_tag(map, val_ref.tag);
    ensure_capacity(map);
    let bytes = std::slice::from_raw_parts(key_ptr, key_len as usize);
    let khash = string_hash_word(bytes);
    let h2 = h2_of(khash);
    let vk = (*map).value_kind;
    let stride = slot_stride(vk);
    let idx = probe_bytes(map, bytes, khash);
    let ctrl_byte = (*map).ctrl.add(idx);
    let slot = slot_at((*map).slots, idx, stride);
    if *ctrl_byte == CTRL_EMPTY {
        // New key: materialise the LinString and insert.
        let key_str = crate::string::lin_string_from_bytes(key_ptr, key_len as usize);
        // Store the cached hash so subsequent lin_map_get_into fast-paths can reuse it.
        LinString::store_hash(key_str, khash);
        #[cfg(feature = "shared-rc")]
        if (*map).refcount >= crate::string::IMMORTAL_RC {
            crate::frozen::immortalize_stored(crate::tagged::TAG_STR, key_str as u64);
        }
        order_push(map, key_str as u64);
        *ctrl_byte = h2;
        set_slot_key(slot, key_str as u64);
        store_slot_value(slot, vk, val_ref);
        crate::tagged::retain_tagged_payload_pub(val_ref);
        (*map).len += 1;
    } else {
        // Hit: overwrite value, no string alloc.
        let old = slot_value_owned(slot, vk);
        crate::tagged::retain_tagged_payload_pub(val_ref);
        store_slot_value(slot, vk, val_ref);
        crate::tagged::release_tagged_payload_pub(&old);
    }
}

/// Get-or-insert a slot by raw UTF-8 key bytes.  Returns a raw pointer to the slot
/// (`key:u64 @ +0, value @ SLOT_VAL_OFF`) and writes `1` into `*is_new_out` when the
/// slot was freshly inserted (caller should treat old value as TAG_NULL), or `0` when
/// the slot already existed.
///
/// Guarantees:
///   - `note_value_tag(map, value_tag)` is called first to establish `value_kind`.
///   - `ensure_capacity(map)` is called next — no grow can happen until the next map
///     mutation, so the returned slot pointer is stable for the caller's RMW window.
///   - New slot: ctrl byte set, key string materialised and stored, value region zeroed.
///   - Hit slot: returned as-is.
///
/// `key_ptr` / `key_len` must stay valid until this call returns.
/// `is_new_out` must be a valid non-null `*mut u8`.
#[no_mangle]
pub unsafe extern "C" fn lin_map_upsert_slot_bytes(
    map: *mut LinMap,
    key_ptr: *const u8,
    key_len: u32,
    value_tag: u8,
    is_new_out: *mut u8,
) -> *mut u8 {
    if map.is_null() {
        *is_new_out = 0;
        return std::ptr::null_mut();
    }
    normalize_float_kind(map, value_tag);
    // The key "" also matches an empty slice inside a character, which the caller has to check.
    if key_len == 0 || !upsert_slot_usable(map, KEY_KIND_STRING, value_tag) {
        *is_new_out = 0;
        return std::ptr::null_mut();
    }
    note_value_tag(map, value_tag);
    ensure_capacity(map);
    let bytes = std::slice::from_raw_parts(key_ptr, key_len as usize);
    let khash = string_hash_word(bytes);
    let h2 = h2_of(khash);
    let vk = (*map).value_kind;
    let stride = slot_stride(vk);
    let val_bytes = value_bytes(vk);
    let idx = probe_bytes(map, bytes, khash);
    let ctrl_byte = (*map).ctrl.add(idx);
    let slot = slot_at((*map).slots, idx, stride);
    if *ctrl_byte != CTRL_EMPTY {
        *is_new_out = 0;
        return slot;
    }
    // A slice cut inside a character is not UTF-8 and is never stored: the caller raises its error.
    if std::str::from_utf8(bytes).is_err() {
        *is_new_out = 0;
        return std::ptr::null_mut();
    }
    // New key: materialise the LinString, insert the slot.
    let key_str = crate::string::lin_string_from_bytes(key_ptr, key_len as usize);
    LinString::store_hash(key_str, khash);
    #[cfg(feature = "shared-rc")]
    if (*map).refcount >= crate::string::IMMORTAL_RC {
        crate::frozen::immortalize_stored(crate::tagged::TAG_STR, key_str as u64);
    }
    order_push(map, key_str as u64);
    *ctrl_byte = h2;
    set_slot_key(slot, key_str as u64);
    // Zero the value region so the caller sees TAG_NULL (0) on payload read.
    std::ptr::write_bytes(slot.add(SLOT_VAL_OFF), 0, val_bytes);
    (*map).len += 1;
    *is_new_out = 1;
    slot
}

/// Whether a fused read-modify-write may hold a raw slot of `map` for a value of `value_tag`: the
/// map must be a hash table of `want_kind` keys whose values are stored as bare 8-byte payloads of
/// exactly that tag (or not yet committed). A MIXED map stores 16-byte tagged values and a map of
/// another tag would be converted by the first write, so the caller falls back to the plain
/// get/set instead. Changes nothing.
unsafe fn upsert_slot_usable(map: *const LinMap, want_kind: u32, value_tag: u8) -> bool {
    // A map with a shape takes every store through the setters, which check it.
    if map.is_null() || (*map).key_kind != want_kind || !crate::shape::map_shape(map).is_null() {
        return false;
    }
    let vk = (*map).value_kind;
    vk == VKIND_UNINIT || vk == value_tag as u32
}

/// `lin_map_upsert_slot_bytes` for a `LinString` key: get-or-insert the slot of `key`, returning the
/// raw slot pointer and writing `1` / `0` into `*is_new_out` for fresh / existing. Returns null
/// (changing nothing) when the map cannot hand out a bare-payload slot for `value_tag` (see
/// `upsert_slot_usable`); the caller then does an ordinary get and set. A fresh slot
/// retains `key` (as `lin_map_set` does), has its value region zeroed and is appended to the
/// insertion order. The slot pointer stays valid until the next mutation of the map.
#[no_mangle]
pub unsafe extern "C" fn lin_map_upsert_slot(
    map: *mut LinMap,
    key: *mut LinString,
    value_tag: u8,
    is_new_out: *mut u8,
) -> *mut u8 {
    *is_new_out = 0;
    if key.is_null() || map.is_null() {
        return std::ptr::null_mut();
    }
    normalize_float_kind(map, value_tag);
    if !upsert_slot_usable(map, KEY_KIND_STRING, value_tag) {
        return std::ptr::null_mut();
    }
    note_value_tag(map, value_tag);
    ensure_capacity(map);
    let khash = hash_string_key(key);
    let vk = (*map).value_kind;
    let idx = find_slot_string(map, key, khash);
    let ctrl_byte = (*map).ctrl.add(idx);
    let slot = slot_at((*map).slots, idx, slot_stride(vk));
    if *ctrl_byte != CTRL_EMPTY {
        return slot;
    }
    #[cfg(feature = "shared-rc")]
    if (*map).refcount >= crate::string::IMMORTAL_RC {
        crate::frozen::immortalize_stored(crate::tagged::TAG_STR, key as u64);
    }
    order_push(map, key as u64);
    *ctrl_byte = h2_of(khash);
    lin_string_inc_ref(key);
    set_slot_key(slot, key as u64);
    std::ptr::write_bytes(slot.add(SLOT_VAL_OFF), 0, value_bytes(vk));
    (*map).len += 1;
    *is_new_out = 1;
    slot
}

/// `lin_map_upsert_slot` for an integer-keyed (non-dense) map, with the same decline rules.
#[no_mangle]
pub unsafe extern "C" fn lin_map_upsert_slot_int(
    map: *mut LinMap,
    key: i64,
    value_tag: u8,
    is_new_out: *mut u8,
) -> *mut u8 {
    *is_new_out = 0;
    if map.is_null() {
        return std::ptr::null_mut();
    }
    normalize_float_kind(map, value_tag);
    if !upsert_slot_usable(map, KEY_KIND_INT, value_tag) {
        return std::ptr::null_mut();
    }
    note_value_tag(map, value_tag);
    ensure_capacity(map);
    let key_bits = key as u64;
    let khash = int_key_hash(key_bits);
    let h2 = h2_of(khash);
    let vk = (*map).value_kind;
    let stride = slot_stride(vk);
    let mask = (*map).cap as usize - 1;
    let mut idx = (khash as usize) & mask;
    for _ in 0..=mask {
        let ctrl_byte = (*map).ctrl.add(idx);
        let c = *ctrl_byte;
        if c == CTRL_EMPTY {
            order_push(map, key_bits);
            *ctrl_byte = h2;
            let slot = slot_at((*map).slots, idx, stride);
            set_slot_key(slot, key_bits);
            std::ptr::write_bytes(slot.add(SLOT_VAL_OFF), 0, value_bytes(vk));
            (*map).len += 1;
            *is_new_out = 1;
            return slot;
        }
        if c == h2 {
            let slot = slot_at((*map).slots, idx, stride);
            if slot_key(slot) == key_bits {
                return slot;
            }
        }
        idx = (idx + 1) & mask;
    }
    std::ptr::null_mut()
}

#[no_mangle]
pub unsafe extern "C" fn lin_map_has(map: *const LinMap, key: *const LinString) -> u8 {
    map_value(map, key).is_some() as u8
}

#[no_mangle]
pub unsafe extern "C" fn lin_map_length(map: *const LinMap) -> i64 {
    if map.is_null() { 0 } else { (*map).len as i64 }
}

/// Return a `LinArray*` of all keys. For String maps: TAG_STR strings. For Int maps: TAG_INT64.
#[no_mangle]
pub unsafe extern "C" fn lin_map_keys(map: *const LinMap) -> *mut crate::array::LinArray {
    let len = if map.is_null() { 0 } else { (*map).len };
    let arr = crate::array::lin_array_alloc(len as u64);
    if !map.is_null() && len > 0 && !(*map).order.is_null() {
        let is_int = map_is_int_keyed(map);
        for i in 0..len as usize {
            let key = order_key(map, i);
            let dst = (*arr).data.add(i);
            if is_int {
                // An unsigned-keyed map's keys are read back unsigned (`UInt64` ≥ 2^63).
                (*dst).tag = if (*map).key_unsigned() { crate::tagged::TAG_UINT64 } else { crate::tagged::TAG_INT64 };
                (*dst).payload = key;
            } else {
                let key_ptr = key as *mut LinString;
                lin_string_inc_ref(key_ptr);
                (*dst).tag = crate::tagged::TAG_STR;
                (*dst).payload = key;
            }
        }
    }
    (*arr).len = len as u64;
    arr
}

/// Return a `LinArray*` of all values in insertion order.
#[no_mangle]
pub unsafe extern "C" fn lin_map_values(map: *const LinMap) -> *mut crate::array::LinArray {
    let len = if map.is_null() { 0 } else { (*map).len };
    let arr = crate::array::lin_array_alloc(len as u64);
    if !map.is_null() && len > 0 && !(*map).order.is_null() {
        let is_int = map_is_int_keyed(map);
        for i in 0..len as usize {
            let key = order_key(map, i);
            let v = if is_int {
                map_value_int(map, key as i64).unwrap_or(TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 })
            } else {
                map_value(map, key as *const LinString).unwrap_or(TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 })
            };
            let dst = (*arr).data.add(i) as *mut TaggedVal;
            (*dst).tag = v.tag;
            (*dst).payload = v.payload;
            crate::tagged::retain_tagged_payload_pub(&v);
        }
    }
    (*arr).len = len as u64;
    arr
}

/// Return a `LinArray*` of `[key, value]` pair arrays in insertion order.
#[no_mangle]
pub unsafe extern "C" fn lin_map_entries(map: *const LinMap) -> *mut crate::array::LinArray {
    let len = if map.is_null() { 0 } else { (*map).len };
    let out = crate::array::lin_array_alloc(len as u64);
    if !map.is_null() && len > 0 && !(*map).order.is_null() {
        let is_int = map_is_int_keyed(map);
        for i in 0..len as usize {
            let key = order_key(map, i);
            let pair = crate::array::lin_array_alloc(2);
            if is_int {
                (*(*pair).data.add(0)).tag = if (*map).key_unsigned() { crate::tagged::TAG_UINT64 } else { crate::tagged::TAG_INT64 };
                (*(*pair).data.add(0)).payload = key;
            } else {
                let key_ptr = key as *mut LinString;
                lin_string_inc_ref(key_ptr);
                (*(*pair).data.add(0)).tag = crate::tagged::TAG_STR;
                (*(*pair).data.add(0)).payload = key;
            }
            let v = if is_int {
                map_value_int(map, key as i64).unwrap_or(TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 })
            } else {
                map_value(map, key as *const LinString).unwrap_or(TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 })
            };
            let val_dst = (*pair).data.add(1) as *mut TaggedVal;
            (*val_dst).tag = v.tag;
            (*val_dst).payload = v.payload;
            crate::tagged::retain_tagged_payload_pub(&v);
            (*pair).len = 2;
            let dst = (*out).data.add(i);
            (*dst).tag = crate::tagged::TAG_ARRAY;
            (*dst).payload = pair as u64;
        }
    }
    (*out).len = len as u64;
    out
}

/// Decrement the refcount; on reaching zero, release every key + value payload and free.
#[no_mangle]
pub unsafe extern "C" fn lin_map_release(map: *mut LinMap) {
    if map.is_null() {
        return;
    }
    crate::string::rc_dec_then!(map as *mut u32, {
        release_map(map);
    });
}

/// The refcount-hit-zero half of `lin_map_release`, out of line so the common "still shared"
/// decrement is a prologue-free leaf.
#[inline(never)]
unsafe fn release_map(map: *mut LinMap) {
    crate::deep::release(crate::deep::Release::Map(map));
}

/// Whether every value of `map` is a scalar or a string.
#[inline(always)]
pub(crate) unsafe fn values_are_leaves(map: *const LinMap) -> bool {
    let kind = (*map).value_kind;
    (*map).key_kind != KEY_KIND_DENSE && (kind == crate::tagged::TAG_STR as u32 || kind < 32 && is_scalar_tag(kind as u8))
}

#[inline(always)]
pub(crate) unsafe fn drop_map(map: *mut LinMap) {
    let cap = (*map).cap;
    if (*map).key_kind > KEY_KIND_INT {
        if (*map).key_kind == KEY_KIND_NARROW {
            narrow_drop(map);
            return;
        }
        // Dense map: release values via bitmap-guided walk, free flat arrays.
        if cap > 0 {
            dense_release_entries(map);
        }
    } else if cap > 0 && !(*map).ctrl.is_null() {
        let is_int = (*map).key_kind == KEY_KIND_INT;
        let vk = (*map).value_kind;
        let stride = slot_stride(vk);
        let ctrl = (*map).ctrl;
        let base = (*map).slots;
        for i in 0..cap as usize {
            if *ctrl.add(i) == CTRL_EMPTY {
                continue;
            }
            let slot = slot_at(base, i, stride);
            if !is_int {
                lin_string_release(slot_key(slot) as *mut LinString);
            }
            let v = slot_value_owned(slot, vk);
            crate::tagged::release_tagged_payload_pub(&v);
        }
        dealloc(ctrl, ctrl_layout(cap));
        if !base.is_null() {
            dealloc(base, slots_layout(cap, stride));
        }
    }
    let skip = (*map).order_skip();
    let cap_order = (*map).cap_order + skip;
    if crate::map_order::has_side(map) {
        crate::map_order::free(map);
    } else if cap_order > 0 && !(*map).order.is_null() {
        dealloc((*map).order.sub(skip as usize) as *mut u8, order_layout(cap_order));
    }
    dealloc(map as *mut u8, map_header_layout());
}

#[no_mangle]
pub unsafe extern "C" fn lin_map_retain(map: *mut LinMap) {
    if !map.is_null() {
        crate::string::rc_inc!(map as *mut u32);
    }
}

// ── Tag-aware bridges: keys/values/entries over a BOXED value (`TaggedVal*`) ──────────────

use crate::tagged::{TAG_MAP, TAG_RECORD};

unsafe fn stringify_int_key_slot(dst: *mut crate::array::LinArrayElem) {
    let dst = dst as *mut TaggedVal;
    // An unsigned-keyed map's keys arrive as TAG_UINT64 (see `lin_map_keys`): format unsigned.
    if (*dst).tag == crate::tagged::TAG_INT64 || (*dst).tag == crate::tagged::TAG_UINT64 {
        let s = if (*dst).tag == crate::tagged::TAG_UINT64 {
            (*dst).payload.to_string()
        } else {
            ((*dst).payload as i64).to_string()
        };
        let ls = crate::string::lin_string_from_bytes(s.as_ptr(), s.len());
        (*dst).tag = crate::tagged::TAG_STR;
        (*dst).payload = ls as u64;
    }
}

unsafe fn stringify_int_keys(arr: *mut crate::array::LinArray) {
    if arr.is_null() { return; }
    let len = (*arr).len as usize;
    for i in 0..len {
        stringify_int_key_slot((*arr).data.add(i));
    }
}

#[no_mangle]
pub unsafe extern "C" fn lin_keys_any(p: *const u8) -> *mut crate::array::LinArray {
    if p.is_null() {
        return crate::array::lin_array_alloc(0);
    }
    let tv = &*(p as *const TaggedVal);
    match tv.tag {
        TAG_MAP => {
            let arr = lin_map_keys(tv.payload as *const LinMap);
            stringify_int_keys(arr);
            arr
        }
        TAG_RECORD => {
            let sealed = tv.payload as *mut u8;
            if sealed.is_null() { return crate::array::lin_array_alloc(0); }
            let named_desc = *((sealed.add(16)) as *const *const u8);
            if named_desc.is_null() { return crate::array::lin_array_alloc(0); }
            let field_count = u32::from_le_bytes([
                *named_desc, *named_desc.add(1), *named_desc.add(2), *named_desc.add(3),
            ]) as u64;
            let arr = crate::array::lin_array_alloc(field_count);
            (*arr).len = field_count;
            let mut i = 0usize;
            crate::sealed::record_walk_fields(named_desc, |name_bytes, _offset, _nkind, _nested| {
                let ls = crate::string::lin_string_from_bytes(name_bytes.as_ptr(), name_bytes.len());
                let dst = (*arr).data.add(i) as *mut TaggedVal;
                (*dst).tag = crate::tagged::TAG_STR;
                (*dst).payload = ls as u64;
                i += 1;
            });
            arr
        }
        crate::tagged::TAG_SUMNODE => crate::tagged::lin_tagged_keys(p),
        _ => crate::array::lin_array_alloc(0),
    }
}

#[no_mangle]
pub unsafe extern "C" fn lin_keys_flat(map: *const LinMap, elem_tag: u8) -> *mut crate::array::LinArray {
    let len: u64 = if map.is_null() { 0 } else { (*map).len as u64 };
    if len == 0 || (*map).order.is_null() {
        return crate::array::lin_flat_array_from_i64_keys(std::ptr::null(), 0, elem_tag);
    }
    if (*map).key_kind == KEY_KIND_NARROW {
        let keys = (*map).order as *const i32;
        return crate::array::flat_array_of_keys(len, elem_tag, |i| *keys.add(i) as i64);
    }
    crate::array::lin_flat_array_from_i64_keys((*map).order as *const i64, len, elem_tag)
}

#[no_mangle]
pub unsafe extern "C" fn lin_map_raw_len(map: *const LinMap) -> i64 {
    if map.is_null() { 0 } else { (*map).len as i64 }
}

#[no_mangle]
pub unsafe extern "C" fn lin_map_raw_key_at(map: *const LinMap, i: i64) -> *mut u8 {
    if map.is_null() || i < 0 || i >= (*map).len as i64 || (*map).order.is_null() {
        return crate::tagged::alloc_tagged(crate::tagged::TAG_NULL, 0);
    }
    let key = order_key(map, i as usize);
    if map_is_int_keyed(map) {
        // An unsigned-keyed map's keys are read back unsigned (`UInt64` ≥ 2^63), as in
        // `lin_map_keys` / `lin_map_entries`.
        let tag = if (*map).key_unsigned() { crate::tagged::TAG_UINT64 } else { crate::tagged::TAG_INT64 };
        crate::tagged::alloc_tagged(tag, key)
    } else {
        lin_string_inc_ref(key as *mut LinString);
        crate::tagged::alloc_tagged(crate::tagged::TAG_STR, key)
    }
}

#[no_mangle]
pub unsafe extern "C" fn lin_map_raw_value_at(map: *const LinMap, i: i64) -> *mut u8 {
    let v = raw_value(map, i);
    crate::tagged::alloc_tagged(v.tag, v.payload)
}

/// [`lin_map_raw_value_at`] without the box: the tag and payload, returned in registers, with a
/// reference of their own. Release them with `lin_tagged_drop_value`.
#[no_mangle]
pub unsafe extern "C" fn lin_map_raw_value_words(map: *const LinMap, i: i64) -> crate::tagged::TaggedWords {
    let v = raw_value(map, i);
    crate::tagged::TaggedWords { tag: v.tag as u64, payload: v.payload }
}

/// [`lin_map_raw_value_words`] with no reference for the caller, which holds the map and writes
/// nothing while it reads the value. Release with `lin_tagged_drop_borrowed`.
#[no_mangle]
pub unsafe extern "C" fn lin_map_raw_value_borrow(map: *const LinMap, i: i64) -> crate::tagged::TaggedWords {
    let v = slot_value(map, i);
    crate::tagged::TaggedWords { tag: v.tag as u64, payload: v.payload }
}

/// The `i`th value in iteration order, with a reference for the caller.
#[inline]
unsafe fn raw_value(map: *const LinMap, i: i64) -> crate::tagged::TaggedVal {
    let v = slot_value(map, i);
    crate::tagged::retain_tagged_payload_pub(&v);
    v
}

/// The `i`th value in iteration order, as the map holds it.
#[inline]
unsafe fn slot_value(map: *const LinMap, i: i64) -> crate::tagged::TaggedVal {
    let null = crate::tagged::TaggedVal { tag: crate::tagged::TAG_NULL, _pad: [0; 7], payload: 0 };
    if map.is_null() || i < 0 || i >= (*map).len as i64 || (*map).order.is_null() {
        return null;
    }
    value_at(map, i)
}

/// The `i`th key in iteration order, unboxed: the walk behind `entries(([k, v]) => ...)` when the key
/// type is known. `i` is below the length read before the walk; a map never shrinks.
#[no_mangle]
pub unsafe extern "C" fn lin_map_key_i64_at(map: *const LinMap, i: i64) -> i64 {
    order_key(map, i as usize) as i64
}

/// [`lin_map_key_i64_at`] for a string key, with a reference for the caller.
#[no_mangle]
pub unsafe extern "C" fn lin_map_key_str_at(map: *const LinMap, i: i64) -> *mut LinString {
    let key = wide_order_key(map, i as usize) as *mut LinString;
    lin_string_inc_ref(key);
    key
}

/// `keys(map)[i]` of a String-keyed map, with a reference for the caller; faults as the list's own
/// read does. An integer-keyed map read through `AnyVal` has its key formatted.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_key_at(map: *const LinMap, i: i64) -> *mut LinString {
    let len = if map.is_null() { 0 } else { (*map).len as i64 };
    if i < 0 || i >= len {
        crate::fault::runtime_fault(&format!("Runtime error: array index {} out of bounds (len {})", i, len));
    }
    let key = order_key(map, i as usize);
    if map_is_int_keyed(map) {
        let text = fmt_int_map_key(map, key);
        return crate::string::lin_string_from_bytes(text.as_ptr(), text.len());
    }
    lin_string_inc_ref(key as *mut LinString);
    key as *mut LinString
}

/// [`lin_map_key_str_at`] with no reference for the caller.
#[no_mangle]
pub unsafe extern "C" fn lin_map_key_str_borrow(map: *const LinMap, i: i64) -> *mut LinString {
    wide_order_key(map, i as usize) as *mut LinString
}

/// [`lin_map_value_str_at`] with no reference for the caller.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_value_str_borrow(map: *const LinMap, i: i64) -> *mut LinString {
    value_at(map, i).payload as *mut LinString
}

/// The value under the `i`th key, borrowed from the map by value: no retain. `i` is below the length.
#[inline(always)]
unsafe fn value_at(map: *const LinMap, i: i64) -> TaggedVal {
    if (*map).key_kind > KEY_KIND_INT {
        return map_value_int(map, order_key(map, i as usize) as i64).unwrap_unchecked();
    }
    let key = wide_order_key(map, i as usize);
    let hash = if (*map).key_kind == KEY_KIND_STRING {
        hash_string_key(key as *const LinString)
    } else {
        int_key_hash(key)
    };
    // The key is in the table, and a string key is the very object the slot holds.
    let vk = (*map).value_kind;
    let (ctrl, base, stride) = ((*map).ctrl, (*map).slots, slot_stride(vk));
    let mask = (*map).cap as usize - 1;
    let h2 = h2_of(hash);
    let mut idx = hash as usize & mask;
    loop {
        let slot = slot_at(base, idx, stride);
        if *ctrl.add(idx) == h2 && slot_key(slot) == key {
            return slot_value_owned(slot, vk);
        }
        idx = (idx + 1) & mask;
    }
}

/// The `i`th value of a map of integers, unboxed.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_value_i64_at(map: *const LinMap, i: i64) -> i64 {
    let v = value_at(map, i);
    crate::tagged::lin_unbox_int64(&v as *const TaggedVal as *const u8)
}

/// The `i`th value of a map of floats, unboxed.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_value_f64_at(map: *const LinMap, i: i64) -> f64 {
    let v = value_at(map, i);
    crate::tagged::lin_unbox_float64(&v as *const TaggedVal as *const u8)
}

/// The `i`th value of a map of strings, with a reference for the caller.
#[no_mangle]
pub unsafe extern "C" fn lin_map_value_str_at(map: *const LinMap, i: i64) -> *mut LinString {
    let s = value_at(map, i).payload as *mut LinString;
    lin_string_inc_ref(s);
    s
}

#[no_mangle]
pub unsafe extern "C" fn lin_to_map(p: *const u8) -> *mut LinMap {
    dynamic_to_map(p as *const TaggedVal)
}

/// [`lin_to_map`] for a union value read through a map type, where the program shares records into
/// such unions: the map a record is copied into is read-only, since a write would not reach it.
#[no_mangle]
pub unsafe extern "C" fn lin_to_map_view(p: *const u8) -> *mut LinMap {
    let tv = p as *const TaggedVal;
    let map = dynamic_to_map(tv);
    if !tv.is_null() && (*tv).tag == TAG_RECORD {
        (*map).read_only |= MAP_READ_ONLY | MAP_RECORD_COPY;
    }
    map
}

// ── object.rs-parity ops ─────────────────────────────────────────────────────────────────────

/// Structural, order-independent equality of two maps.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_eq(a: *const LinMap, b: *const LinMap) -> u8 {
    crate::deep::walk_into(a as usize, b as usize, || {
        if a == b { return 1; }
        if a.is_null() || b.is_null() { return 0; }
        // Dense and SwissTable maps with same key_kind=DENSE are treated equally by content.
        // Mixed key-kinds (DENSE vs INT) should still compare equal if content matches.
        if (*a).len != (*b).len { return 0; }
        if (*a).len > 0 && map_is_int_keyed(a) != map_is_int_keyed(b) { return 0; }
        // Dense path: iterate via order list, check each key in b.
        if (*a).key_kind > KEY_KIND_INT || (*b).key_kind > KEY_KIND_INT {
            // Walk a's entries, look up in b.
            let len = (*a).len as usize;
            if len == 0 { return 1; }
            if (*a).order.is_null() { return 1; }
            for i in 0..len {
                let key = order_key(a, i);
                let Some(av) = map_value_int(a, key as i64) else { return 0 };
                // Get value from b (supports both key_kind).
                let Some(bv) = map_value_int(b, key as i64) else { return 0 };
                let av_ptr = &av as *const TaggedVal as *const u8;
                if crate::tagged::lin_tagged_eq(av_ptr, &bv as *const TaggedVal as *const u8) == 0 {
                    return 0;
                }
            }
            return 1;
        }
        if (*a).ctrl.is_null() { return 1; } // len matched and a is empty → equal
        let cap = (*a).cap as usize;
        let is_int = (*a).key_kind == KEY_KIND_INT;
        let vk = (*a).value_kind;
        let stride = slot_stride(vk);
        let ctrl = (*a).ctrl;
        let base = (*a).slots;
        for i in 0..cap {
            if *ctrl.add(i) == CTRL_EMPTY { continue; }
            let slot = slot_at(base, i, stride);
            let av = slot_value_owned(slot, vk);
            let bval = if is_int {
                map_value_int(b, slot_key(slot) as i64)
            } else {
                map_value(b, slot_key(slot) as *const LinString)
            };
            let Some(bv) = bval else { return 0 };
            let av_ptr = &av as *const TaggedVal as *const u8;
            if crate::tagged::lin_tagged_eq(av_ptr, &bv as *const TaggedVal as *const u8) == 0 {
                return 0;
            }
        }
        1
    })
}

/// Merge `src` into `dst` (object spread). Iterates in insertion order.
/// [`crate::array::lin_array_take`] for the map a spread literal merges first.
#[no_mangle]
pub unsafe extern "C" fn lin_map_take(src: *mut LinMap, expected: u32, slot: *const *mut LinMap) -> *mut LinMap {
    if expected == 0
        || src.is_null()
        || crate::string::rc_peek(src as *const u32) != expected
        || (!slot.is_null() && *slot != src)
        || (*src).read_only & crate::map::MAP_READ_ONLY != 0
        || !crate::shape::map_shape(src).is_null()
    {
        return std::ptr::null_mut();
    }
    (*src).refcount = expected + 1;
    #[cfg(feature = "leak-count")]
    crate::leak_count::note_in_place();
    src
}

/// The String-keyed map `src` without the entries under `keys`, a list of strings. As with
/// [`lin_map_take`], `src` itself, with the entries removed, when nothing else holds it; else a copy.
/// The result carries a reference for the caller.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_omit(
    src: *mut LinMap,
    keys: *const crate::array::LinArray,
    expected: u32,
    slot: *const *mut LinMap,
) -> *mut LinMap {
    let count = if keys.is_null() { 0 } else { (*keys).len };
    // Borrowed from the list: a list of strings builds no value to read one.
    let names = (0..count).map(|i| crate::elem_read::lin_array_borrow_value(keys, i as i64).payload as *const LinString);
    // An integer-keyed map read through `AnyVal` is copied to a String-keyed one.
    let strings = !src.is_null() && (*src).key_kind == KEY_KIND_STRING;
    if strings && !lin_map_take(src, expected, slot).is_null() {
        for name in names {
            remove_string_key(src, name);
        }
        return src;
    }
    let out = lin_map_alloc(0, KEY_KIND_STRING);
    let excluded: Vec<*const LinString> = names.collect();
    // A long list of keys is looked up in a map of them.
    if strings && excluded.len() > 8 {
        let skip = lin_map_alloc(excluded.len() as u32, KEY_KIND_STRING);
        let mark = TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 };
        for &name in &excluded {
            lin_map_set(skip, name as *mut LinString, &mark);
        }
        for i in 0..(*src).len as usize {
            let key = order_key(src, i);
            if lin_map_has(skip, key as *const LinString) == 0 {
                copy_map_entry(out, src, key);
            }
        }
        lin_map_release(skip);
    } else {
        lin_map_copy_except(out, src, excluded.as_ptr(), excluded.len() as u32);
    }
    out
}

/// [`lin_map_omit`] for a list of the one key `name`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_omit_key(
    src: *mut LinMap,
    name: *const LinString,
    expected: u32,
    slot: *const *mut LinMap,
) -> *mut LinMap {
    // An integer-keyed map read through `AnyVal` is copied to a String-keyed one.
    let strings = !src.is_null() && (*src).key_kind == KEY_KIND_STRING;
    if strings && !lin_map_take(src, expected, slot).is_null() {
        remove_string_key(src, name);
        return src;
    }
    let out = lin_map_alloc(0, KEY_KIND_STRING);
    lin_map_copy_except(out, src, &name, 1);
    out
}

/// Remove `name` and its value from a String-keyed hash table, keeping the order of the rest. The
/// table has no tombstones: entries probing past the freed slot move back into it.
unsafe fn remove_string_key(map: *mut LinMap, name: *const LinString) {
    if (*map).len == 0 || (*map).ctrl.is_null() {
        return;
    }
    let mut hole = find_slot_string(map, name, hash_string_key(name));
    let ctrl = (*map).ctrl;
    if *ctrl.add(hole) == CTRL_EMPTY {
        return;
    }
    let vk = (*map).value_kind;
    let (stride, base, mask) = (slot_stride(vk), (*map).slots, (*map).cap as usize - 1);
    let gone = slot_at(base, hole, stride);
    let key = slot_key(gone);
    let value = slot_value_owned(gone, vk);
    let place = crate::map_order::locate(map, key, hole);
    let indexed = matches!(place, crate::map_order::At::Side(_));
    let mut at = (hole + 1) & mask;
    while *ctrl.add(at) != CTRL_EMPTY {
        let slot = slot_at(base, at, stride);
        let home = hash_string_key(slot_key(slot) as *const LinString) as usize & mask;
        if at.wrapping_sub(home) & mask >= at.wrapping_sub(hole) & mask {
            *ctrl.add(hole) = *ctrl.add(at);
            std::ptr::copy_nonoverlapping(slot, slot_at(base, hole, stride), stride);
            if indexed {
                crate::map_order::slot_moved(map, at, hole);
            }
            hole = at;
        }
        at = (at + 1) & mask;
    }
    *ctrl.add(hole) = CTRL_EMPTY;
    crate::map_order::remove(map, key, place);
    lin_string_release(key as *mut LinString);
    crate::tagged::release_tagged_payload_pub(&value);
}

#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_merge(dst: *mut LinMap, src: *const LinMap) {
    if !dst.is_null() && (*dst).read_only & crate::map::MAP_READ_ONLY != 0 {
        crate::view::fault_read_only_map(dst);
    }
    if src.is_null() || dst.is_null() { return; }
    let len = (*src).len as usize;
    if (*src).order.is_null() || len == 0 { return; }
    check_merge_key_kinds(dst, src);
    if copy_tables(dst, src) {
        return;
    }
    for i in 0..len {
        copy_map_entry(dst, src, order_key(src, i));
    }
}

/// Fill the fresh map `dst` with a copy of the tables of `src`, so that no key is hashed again.
/// Only for two plain String-keyed maps; the entries and their order are those an insert per key
/// would give.
#[inline]
unsafe fn copy_tables(dst: *mut LinMap, src: *const LinMap) -> bool {
    if (*dst).len != 0
        || !(*dst).ctrl.is_null()
        || (*dst).value_kind != VKIND_UNINIT
        || (*dst).key_kind != KEY_KIND_STRING
        || (*src).key_kind != KEY_KIND_STRING
        || (*src).ctrl.is_null()
        || (*src).read_only != 0
        || !crate::shape::map_shape(src).is_null()
        || !crate::shape::map_shape(dst).is_null()
    {
        return false;
    }
    let (cap, vk) = ((*src).cap, (*src).value_kind);
    let stride = slot_stride(vk);
    let ctrl = alloc_ctrl(cap);
    std::ptr::copy_nonoverlapping((*src).ctrl, ctrl, cap as usize);
    let slots = alloc_slots(cap, stride);
    std::ptr::copy_nonoverlapping((*src).slots, slots, stride * cap as usize);
    let order = alloc_order(cap);
    settle_order(src, (*src).len as usize);
    std::ptr::copy_nonoverlapping((*src).order, order, (*src).len as usize);
    dealloc((*dst).order as *mut u8, order_layout((*dst).cap_order));
    (*dst).order = order;
    (*dst).cap_order = cap;
    (*dst).cap = cap;
    (*dst).ctrl = ctrl;
    (*dst).slots = slots;
    (*dst).value_kind = vk;
    (*dst).len = (*src).len;
    for i in 0..cap as usize {
        if *ctrl.add(i) != CTRL_EMPTY {
            let slot = slot_at(slots, i, stride);
            lin_string_inc_ref(slot_key(slot) as *mut LinString);
            crate::tagged::retain_tagged_payload_pub(&slot_value_owned(slot, vk));
        }
    }
    true
}

/// Fault (before any entry is copied, so `dst` is never left partially filled) when a
/// String-keyed `src` would be merged into an int-keyed `dst` — see `copy_map_entry`.
unsafe fn check_merge_key_kinds(dst: *const LinMap, src: *const LinMap) {
    if !map_is_int_keyed(src) && map_is_int_keyed(dst) && (*src).len > 0 {
        let first = order_key(src, 0);
        let key_ptr = first as *const LinString;
        let ks = if key_ptr.is_null() { "" } else { (*key_ptr).as_str() };
        crate::fault::runtime_fault(&format!(
            "Runtime error: cannot spread a String-keyed object (key {:?}) into an integer-keyed map",
            ks
        ));
    }
}

/// Copy one entry (identified by its raw order-array key bits) from `src` into `dst`,
/// reconciling the two maps' KEY KINDS (ADR-027). The checker types every merge, but a source
/// that is statically a generic `T` / `AnyVal` can be a map of the other key kind at runtime:
/// - same kind: copied verbatim;
/// - int-keyed `src` → String-keyed `dst`: the integer key becomes its decimal string (signed or
///   unsigned per `src.key_unsigned`) — lossless, and exactly how display / JSON show it;
/// - String-keyed `src` → int-keyed `dst`: a RUNTIME FAULT (an `Error` at an `async` boundary).
///   No string→int conversion is attempted: it would need the destination's key width and
///   signedness to range-check, and no well-typed program reaches it (a String-keyed spread
///   source is a type error beside integer keys).
unsafe fn copy_map_entry(dst: *mut LinMap, src: *const LinMap, key: u64) {
    let null_tv = TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 };
    if map_is_int_keyed(src) {
        let v = map_value_int(src, key as i64).unwrap_or(null_tv);
        if map_is_int_keyed(dst) {
            lin_map_set_int(dst, key as i64, &v);
        } else {
            let s = fmt_int_map_key(src, key);
            let ks = crate::string::lin_string_from_bytes(s.as_ptr(), s.len());
            lin_map_set(dst, ks, &v);
            crate::string::lin_string_release(ks);
        }
    } else if map_is_int_keyed(dst) {
        // Callers run `check_merge_key_kinds` first; this is a defensive backstop.
        check_merge_key_kinds(dst, src);
    } else {
        let v = map_value(src, key as *const LinString).unwrap_or(null_tv);
        lin_map_set(dst, key as *mut LinString, &v);
    }
}

/// Copy every entry of `src` into `dst` except those whose key is in `excluded` (rest
/// destructuring `{ "a": x, ...rest }`). An int-keyed `src` is compared and copied by the
/// decimal string of each key (see `copy_map_entry`) — never by reinterpreting key bits as a
/// `LinString*`.
#[no_mangle]
pub unsafe extern "C-unwind" fn lin_map_copy_except(
    dst: *mut LinMap,
    src: *const LinMap,
    excluded: *const *const LinString,
    n_excluded: u32,
) {
    if src.is_null() || dst.is_null() { return; }
    let len = (*src).len as usize;
    if (*src).order.is_null() || len == 0 { return; }
    let src_int = map_is_int_keyed(src);
    check_merge_key_kinds(dst, src);
    'outer: for i in 0..len {
        let raw = order_key(src, i);
        // An int key is compared by its decimal string — formatted once per entry.
        let int_key_str = if src_int { Some(fmt_int_map_key(src, raw)) } else { None };
        for j in 0..n_excluded {
            let ex = *excluded.add(j as usize);
            let is_excluded = match &int_key_str {
                Some(ks) => !ex.is_null() && (*ex).as_str() == ks.as_str(),
                None => string_key_eq(raw as *const LinString, ex),
            };
            if is_excluded {
                continue 'outer;
            }
        }
        copy_map_entry(dst, src, raw);
    }
}

/// Normalize ANY dynamic-object representation to a fresh owned `LinMap` (+1).
pub(crate) unsafe fn dynamic_to_map(tv: *const TaggedVal) -> *mut LinMap {
    crate::repr_verify::repr_note("dynamic_to_map");
    if tv.is_null() { return lin_map_alloc(0, KEY_KIND_STRING); }
    match (*tv).tag {
        TAG_MAP => {
            let m = (*tv).payload as *mut LinMap;
            lin_map_retain(m);
            m
        }
        TAG_RECORD => {
            let sealed = (*tv).payload as *mut u8;
            if sealed.is_null() { return lin_map_alloc(0, KEY_KIND_STRING); }
            let named_desc = *((sealed.add(16)) as *const *const u8);
            if named_desc.is_null() { return lin_map_alloc(0, KEY_KIND_STRING); }
            let field_count = u32::from_le_bytes([
                *named_desc, *named_desc.add(1), *named_desc.add(2), *named_desc.add(3),
            ]);
            let m = lin_map_alloc(field_count, KEY_KIND_STRING);
            crate::sealed::record_walk_fields(named_desc, |name_bytes, offset, nkind, nested| {
                // RC: lin_string_from_bytes → rc=1 (ours). lin_map_set inc_refs key → map owns +1.
                let key_str = crate::string::lin_string_from_bytes(name_bytes.as_ptr(), name_bytes.len());
                // RC: box_field_value → OWNED +1 TaggedVal*. lin_map_set retains payload → +2.
                // lin_tagged_release → releases payload -1 + frees box shell → map owns +1.
                let boxed = crate::sealed::box_field_value(sealed, offset, nkind, nested);
                let null_tv = TaggedVal { tag: crate::tagged::TAG_NULL, _pad: [0; 7], payload: 0 };
                let tv_val: &TaggedVal = if boxed.is_null() { &null_tv } else { &*(boxed as *const TaggedVal) };
                map_store(m, key_str as *mut crate::string::LinString, tv_val);
                if !boxed.is_null() { crate::tagged::lin_tagged_release(boxed); }
                crate::string::lin_string_release(key_str);
            });
            if crate::sealed::header_flags(sealed) & crate::sealed::UNION_COPIES_BIT != 0 {
                (*m).read_only |= MAP_UNION_COPIES;
            }
            m
        }
        t if t == crate::tagged::TAG_SUMNODE => {
            let m = crate::sumnode::lin_sumnode_materialize((*tv).payload as *mut u8);
            if m.is_null() { return lin_map_alloc(0, KEY_KIND_STRING); }
            // A record or node built from this view is a copy of the node: read-only.
            let m = m as *mut LinMap;
            (*m).read_only |= MAP_UNION_COPIES;
            m
        }
        _ => lin_map_alloc(0, KEY_KIND_STRING),
    }
}

#[no_mangle]
pub unsafe extern "C" fn lin_union_force_to_map(tv: *const u8) -> *mut LinMap {
    crate::repr_verify::repr_note("lin_union_force_to_map");
    dynamic_to_map(tv as *const TaggedVal)
}

/// Whether storing into `map` the value an entry already holds does nothing: the map may be written
/// and has no element type to check or convert what it is given.
#[no_mangle]
pub unsafe extern "C" fn lin_map_plain(map: *const LinMap) -> bool {
    !map.is_null() && (*map).read_only == 0 && crate::shape::map_shape(map).is_null()
}

/// The map a `{ K: V } | Null` box holds, with a reference of its own, or null for `Null`. A record in
/// the box is materialised as [`dynamic_to_map`] does.
#[no_mangle]
pub unsafe extern "C" fn lin_map_or_null(tv: *const u8) -> *mut LinMap {
    let tv = tv as *const TaggedVal;
    if tv.is_null() || (*tv).tag == crate::tagged::TAG_NULL {
        return std::ptr::null_mut();
    }
    dynamic_to_map(tv)
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe fn int32(n: i32) -> TaggedVal {
        narrow_value(n)
    }

    unsafe fn entries_of(map: *const LinMap) -> Vec<(i64, u8, i64)> {
        (0..(*map).len as i64)
            .map(|i| {
                let key = lin_map_key_i64_at(map, i);
                let value = map_value_int(map, key).unwrap();
                (key, value.tag, value.payload as i64)
            })
            .collect()
    }

    #[test]
    fn a_narrow_map_holds_what_an_int_map_holds() {
        unsafe {
            let narrow = lin_map_alloc(0, KEY_KIND_NARROW);
            let wide = lin_map_alloc(0, KEY_KIND_INT);
            let keys = [i32::MIN, i32::MAX, -1, 0].into_iter().chain(1..200).chain((1..50).map(|k| k << 16));
            for (n, key) in keys.enumerate() {
                for map in [narrow, wide] {
                    lin_map_set_int(map, key as i64, &int32(n as i32 - 3));
                    lin_map_set_int(map, i32::MIN as i64, &int32(n as i32));
                }
            }
            assert_eq!((*narrow).key_kind, KEY_KIND_NARROW);
            assert_eq!(entries_of(narrow), entries_of(wide));
            assert_eq!(lin_map_eq(narrow, wide), 1);
            assert_eq!(lin_map_eq(wide, narrow), 1);
            let mut out = int32(0);
            for absent in [500, i32::MAX as i64 + 1, i32::MIN as i64 - 1, (1i64 << 32) + 1] {
                assert!(lin_map_get_int_into(narrow, absent, &mut out).is_null());
            }
            let copy = lin_map_alloc_like(narrow);
            lin_map_merge(copy, narrow);
            assert_eq!((*copy).key_kind, KEY_KIND_NARROW);
            assert_eq!(entries_of(copy), entries_of(wide));
            for map in [narrow, wide, copy] {
                lin_map_release(map);
            }
        }
    }

    #[test]
    fn a_narrow_map_widens_for_what_it_cannot_hold() {
        unsafe {
            let wide_key = (i32::MAX as i64 + 1, int32(5));
            let wide_value = (7, TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 });
            for (key, value) in [wide_key, wide_value] {
                for filled in [0i32, 3, 40] {
                    let map = lin_map_alloc(0, KEY_KIND_NARROW);
                    let same = lin_map_alloc(0, KEY_KIND_INT);
                    for k in 0..filled {
                        lin_map_set_int(map, (k - 1) as i64, &int32(-k));
                        lin_map_set_int(same, (k - 1) as i64, &int32(-k));
                    }
                    lin_map_set_int(map, key, &value);
                    lin_map_set_int(same, key, &value);
                    assert_eq!((*map).key_kind, KEY_KIND_INT);
                    assert_eq!(entries_of(map), entries_of(same));
                    assert_eq!(lin_map_eq(map, same), 1);
                    lin_map_release(map);
                    lin_map_release(same);
                }
            }
        }
    }

    #[test]
    fn the_value_word_of_an_int32_map_is_as_wide_as_the_map() {
        unsafe {
            for (kind, is_narrow) in [(KEY_KIND_NARROW, 1), (KEY_KIND_INT, 0)] {
                let map = lin_map_alloc(0, kind);
                let mut out = [9u8; 2];
                for round in 0..3 {
                    for key in -20..20 {
                        let value = lin_map_upsert_value_i32(map, key, &mut out);
                        assert_eq!(out, [(round == 0) as u8, is_narrow]);
                        *(value as *mut i32) += key as i32;
                    }
                }
                for key in -20..20 {
                    assert_eq!(map_value_int(map, key).unwrap().payload as i32, 3 * key as i32);
                }
                lin_map_release(map);
            }
        }
    }

    /// A lookup into storage of its own, leaked so that the assertions can hold any number.
    unsafe fn slot() -> *mut TaggedVal {
        Box::into_raw(Box::new(TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 }))
    }
    unsafe fn lin_map_get(map: *const LinMap, key: *const LinString) -> *const TaggedVal {
        lin_map_get_into(map, key, slot())
    }
    unsafe fn lin_map_get_int(map: *const LinMap, key: i64) -> *const TaggedVal {
        lin_map_get_int_into(map, key, slot())
    }
    unsafe fn lin_map_get_bytes(map: *const LinMap, key: *const u8, len: u32) -> *const TaggedVal {
        lin_map_get_bytes_into(map, key, len, slot())
    }
    unsafe fn lin_map_get_tagged_key(map: *const LinMap, key: *const TaggedVal) -> *const TaggedVal {
        lin_map_get_tagged_key_into(map, key, slot())
    }
    use crate::string::lin_string_alloc;
    use crate::tagged::{TaggedVal, TAG_INT32, TAG_STR, TAG_INT64};

    unsafe fn str_key(s: &str) -> *mut LinString {
        let bytes = s.as_bytes();
        let ptr = lin_string_alloc(bytes.len());
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), (*ptr).data.as_mut_ptr(), bytes.len());
        ptr
    }

    unsafe fn int_val(n: i32) -> TaggedVal {
        TaggedVal { tag: TAG_INT32, _pad: [0; 7], payload: n as u32 as u64 }
    }

    unsafe fn str_tagged_val(s: &str) -> (*mut LinString, TaggedVal) {
        let ptr = str_key(s);
        let tv = TaggedVal { tag: TAG_STR, _pad: [0; 7], payload: ptr as u64 };
        (ptr, tv)
    }

    /// A list value into a map committed to lists: a fresh insert takes one reference, an overwrite
    /// releases the replaced list, and releasing the map releases the rest.
    #[test]
    fn counted_values_insert_and_overwrite_balance_their_references() {
        unsafe {
            let m = lin_map_alloc(4, KEY_KIND_STRING);
            let keys: Vec<*mut LinString> = (0..6).map(|i| str_key(&format!("k{i}"))).collect();
            for &k in &keys {
                hash_string_key(k);
            }
            let lists: Vec<_> = (0..6).map(|_| crate::array::lin_array_alloc(1)).collect();
            let value = |i: usize| TaggedVal { tag: crate::tagged::TAG_ARRAY, _pad: [0; 7], payload: lists[i] as u64 };
            for (i, &k) in keys.iter().enumerate() {
                lin_map_set(m, k, &value(i));
            }
            assert_eq!((*m).len, 6);
            assert!(lists.iter().all(|&a| (*a).refcount == 2));
            lin_map_set(m, keys[2], &value(3));
            assert_eq!((*lists[2]).refcount, 1);
            assert_eq!((*lists[3]).refcount, 3);
            lin_map_release(m);
            assert!(lists.iter().all(|&a| (*a).refcount == 1));
            for &a in &lists {
                crate::array::lin_array_release(a);
            }
        }
    }

    /// A string value into a map committed to strings: a fresh insert retains the value once, an overwrite
    /// replaces it and releases the old one, and every value stays readable.
    #[test]
    fn string_values_insert_and_overwrite_balance_their_references() {
        unsafe {
            let m = lin_map_alloc_str_values(4);
            let keys: Vec<*mut LinString> = (0..6).map(|i| str_key(&format!("k{i}"))).collect();
            for &k in &keys {
                crate::string::LinString::load_hash(k);
                let _ = hash_string_key(k);
            }
            let vals: Vec<(*mut LinString, TaggedVal)> = (0..6).map(|i| str_tagged_val(&format!("v{i}"))).collect();
            for (i, &k) in keys.iter().enumerate() {
                lin_map_set(m, k, &vals[i].1);
            }
            assert_eq!((*m).len, 6);
            for (i, &(v, _)) in vals.iter().enumerate() {
                assert_eq!((*v).refcount, 2, "value {i} is held by the map and by this test");
            }
            let (repl, repl_tv) = str_tagged_val("replacement");
            lin_map_set(m, keys[2], &repl_tv);
            assert_eq!((*m).len, 6);
            assert_eq!((*vals[2].0).refcount, 1, "the overwritten string was released");
            assert_eq!((*repl).refcount, 2);
            let got = lin_map_get(m, keys[2]);
            assert_eq!((*got).payload, repl as u64);
            lin_map_release(m);
            for &(v, _) in &vals {
                assert!((*v).refcount <= 1);
            }
            assert_eq!((*repl).refcount, 1);
        }
    }

    /// ADR-027: a String-keyed source merged into an int-keyed map is a RUNTIME FAULT (an Error
    /// at an async boundary — never `process::exit` there, never a silent key conversion that
    /// could wrap `"18446744073709551615"` to -1 or drop a key out of the destination's range).
    #[test]
    fn merge_string_keys_into_int_map_faults_catchably() {
        crate::fault::install_quiet_fault_hook();
        unsafe {
            let src = lin_map_alloc(4, KEY_KIND_STRING);
            let k = str_key("18446744073709551615");
            lin_map_set(src, k, &int_val(7));
            let dst = lin_map_alloc(4, KEY_KIND_INT);
            lin_map_set_int(dst, -1, &int_val(1));
            let r = crate::fault::with_async_boundary(|| lin_map_merge(dst, src));
            let msg = r.expect_err("merge must fault");
            assert!(msg.contains("String-keyed") && msg.contains("integer-keyed"), "{msg}");
            // The destination is untouched: no wrapped -1 overwrite.
            assert_eq!((*dst).len, 1);
            let p = lin_map_get_int(dst, -1);
            assert_eq!((*p).payload as u32 as i32, 1);
        }
    }

    /// ADR-027: an int-keyed source merged into a String-keyed map converts each key to its
    /// decimal string — unsigned when the source map is unsigned-keyed.
    #[test]
    fn merge_int_keys_into_string_map_stringifies() {
        unsafe {
            let src = lin_map_alloc(4, KEY_KIND_INT | KEY_FLAG_UNSIGNED);
            lin_map_set_int(src, -1, &int_val(5)); // bits of u64::MAX
            lin_map_set_int(src, 3, &int_val(6));
            let dst = lin_map_alloc(4, KEY_KIND_STRING);
            lin_map_merge(dst, src);
            assert_eq!((*dst).len, 2);
            let p = lin_map_get(dst, str_key("18446744073709551615"));
            assert!(!p.is_null());
            assert_eq!((*p).payload as u32 as i32, 5);
            assert!(!lin_map_get(dst, str_key("3")).is_null());
        }
    }

    /// Rest destructuring over an int-keyed source compares/copies keys by their decimal string
    /// instead of reinterpreting key bits as a `LinString*`.
    #[test]
    fn copy_except_over_int_keyed_source() {
        unsafe {
            let src = lin_map_alloc(4, KEY_KIND_INT);
            lin_map_set_int(src, 1, &int_val(10));
            lin_map_set_int(src, 2, &int_val(20));
            let dst = lin_map_alloc(4, KEY_KIND_STRING);
            let ex = [str_key("1") as *const LinString];
            lin_map_copy_except(dst, src, ex.as_ptr(), 1);
            assert_eq!((*dst).len, 1);
            let p = lin_map_get(dst, str_key("2"));
            assert!(!p.is_null());
            assert_eq!((*p).payload as u32 as i32, 20);
        }
    }

    #[test]
    fn test_string_map_regression() {
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_STRING);
            assert_eq!((*m).key_kind, KEY_KIND_STRING);
            for i in 0..200i32 {
                let k = str_key(&format!("k{i}"));
                let v = int_val(i * 10);
                lin_map_set(m, k, &v);
                lin_string_release(k);
            }
            assert_eq!(lin_map_length(m), 200);
            assert_eq!((*m).value_kind, TAG_INT32 as u32);
            for i in 0..200i32 {
                let k = str_key(&format!("k{i}"));
                let got = lin_map_get(m, k);
                assert!(!got.is_null(), "k{i} missing");
                assert_eq!((*got).tag, TAG_INT32);
                assert_eq!((*got).payload as u32 as i32, i * 10);
                lin_string_release(k);
            }
            // Overwrite.
            let k = str_key("k5");
            let v = int_val(999);
            lin_map_set(m, k, &v);
            lin_string_release(k);
            assert_eq!(lin_map_length(m), 200);
            let k = str_key("k5");
            assert_eq!((*lin_map_get(m, k)).payload as u32 as i32, 999);
            lin_string_release(k);
            // Miss.
            let k = str_key("nope");
            assert!(lin_map_get(m, k).is_null());
            lin_string_release(k);
            lin_map_release(m);
        }
    }

    #[test]
    fn test_int_map_basic() {
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_INT);
            assert_eq!((*m).key_kind, KEY_KIND_INT);

            let v0 = int_val(100);
            lin_map_set_int(m, 0, &v0);
            let vm1 = int_val(200);
            lin_map_set_int(m, -1, &vm1);
            let v42 = int_val(300);
            lin_map_set_int(m, 42, &v42);
            let v1m = int_val(400);
            lin_map_set_int(m, 1_000_000, &v1m);

            assert_eq!(lin_map_length(m), 4);

            let r0 = lin_map_get_int(m, 0);
            assert!(!r0.is_null(), "key 0 missing");
            assert_eq!((*r0).payload as u32 as i32, 100);

            let rm1 = lin_map_get_int(m, -1);
            assert!(!rm1.is_null(), "key -1 missing");
            assert_eq!((*rm1).payload as u32 as i32, 200);

            let r42 = lin_map_get_int(m, 42);
            assert!(!r42.is_null(), "key 42 missing");
            assert_eq!((*r42).payload as u32 as i32, 300);

            let r1m = lin_map_get_int(m, 1_000_000);
            assert!(!r1m.is_null(), "key 1_000_000 missing");
            assert_eq!((*r1m).payload as u32 as i32, 400);

            assert!(lin_map_get_int(m, 7).is_null(), "key 7 should be absent");

            let v42b = int_val(999);
            lin_map_set_int(m, 42, &v42b);
            assert_eq!(lin_map_length(m), 4);
            let r42b = lin_map_get_int(m, 42);
            assert!(!r42b.is_null());
            assert_eq!((*r42b).payload as u32 as i32, 999);

            lin_map_release(m);
        }
    }

    #[test]
    fn test_int_map_keys_returns_int64() {
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_INT);
            lin_map_set_int(m, 10, &int_val(1));
            lin_map_set_int(m, 20, &int_val(2));
            let keys = lin_map_keys(m);
            assert_eq!((*keys).len, 2);
            for i in 0..2usize {
                let tv = &*(*keys).data.add(i);
                assert_eq!(tv.tag, TAG_INT64);
            }
            crate::array::lin_array_release(keys);
            lin_map_release(m);
        }
    }

    #[test]
    fn test_keys_flat_narrows_to_element_width() {
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_INT);
            lin_map_set_int(m, 3, &int_val(30));
            lin_map_set_int(m, 10, &int_val(100));
            let keys = lin_keys_flat(m, crate::tagged::TAG_UINT8);
            assert_eq!((*keys).len, 2);
            assert_eq!((*keys).elem_tag, crate::tagged::TAG_UINT8);
            assert_eq!(crate::array::lin_flat_array_get_u8(keys, 0), 3);
            assert_eq!(crate::array::lin_flat_array_get_u8(keys, 1), 10);
            crate::array::lin_array_release(keys);
            lin_map_release(m);
        }
    }

    #[test]
    fn test_tagged_key_set_recommits_empty_map_and_reads_back() {
        // ADR-026: a type-erased `{ K: V }` map is allocated String-keyed; the first int key
        // re-commits it (empty, no storage) to an Int map, and the tagged-key read finds it.
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_STRING);
            let k = TaggedVal { tag: TAG_INT64, _pad: [0; 7], payload: 7 };
            lin_map_set_tagged_key(m, &k, &int_val(70));
            assert_eq!((*m).key_kind, KEY_KIND_INT);
            let r = lin_map_get_tagged_key(m, &k);
            assert!(!r.is_null());
            assert_eq!((*r).payload as u32 as i32, 70);
            // A String key against the now non-empty Int map reads as absent (the get side).
            let s = crate::string::lin_string_from_bytes(b"x".as_ptr(), 1);
            let sk = TaggedVal { tag: crate::tagged::TAG_STR, _pad: [0; 7], payload: s as u64 };
            assert!(lin_map_get_tagged_key(m, &sk).is_null());
            lin_map_release(m);

            // An empty Dense map re-commits to String on a String key.
            let d = lin_map_alloc(0, KEY_KIND_DENSE);
            lin_map_set_tagged_key(d, &sk, &int_val(1));
            assert_eq!((*d).key_kind, KEY_KIND_STRING);
            assert!(!lin_map_get_tagged_key(d, &sk).is_null());
            lin_map_release(d);
            crate::string::lin_string_release(s);
        }
    }

    #[test]
    fn test_int_map_grows() {
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_INT);
            for i in 0..300i64 {
                let v = int_val(i as i32);
                lin_map_set_int(m, i, &v);
            }
            assert_eq!(lin_map_length(m), 300);
            for i in 0..300i64 {
                let r = lin_map_get_int(m, i);
                assert!(!r.is_null(), "key {i} missing after grow");
                assert_eq!((*r).payload as u32 as i32, i as i32);
            }
            lin_map_release(m);
        }
    }

    #[test]
    fn string_values_rc_balanced() {
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_STRING);
            for i in 0..50i32 {
                let k = str_key(&format!("s{i}"));
                let (sv, v) = str_tagged_val(&format!("val{i}"));
                lin_map_set(m, k, &v);
                lin_string_release(k);
                lin_string_release(sv);
            }
            assert_eq!((*m).value_kind, TAG_STR as u32);
            let keys = lin_map_keys(m);
            let vals = lin_map_values(m);
            let ents = lin_map_entries(m);
            assert_eq!((*keys).len, 50);
            assert_eq!((*vals).len, 50);
            assert_eq!((*ents).len, 50);
            crate::array::lin_array_release(keys);
            crate::array::lin_array_release(vals);
            crate::array::lin_array_release(ents);
            lin_map_release(m);
        }
    }

    #[test]
    fn heterogeneous_values_upgrade_to_mixed() {
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_STRING);
            let ka = str_key("a");
            let va = int_val(7);
            lin_map_set(m, ka, &va);
            lin_string_release(ka);
            assert_eq!((*m).value_kind, TAG_INT32 as u32, "first insert sets homogeneous kind");

            let kb = str_key("b");
            let (sv, vb) = str_tagged_val("hello");
            lin_map_set(m, kb, &vb);
            lin_string_release(kb);
            lin_string_release(sv);
            assert_eq!((*m).value_kind, VKIND_MIXED, "tag mismatch upgrades to MIXED");

            let ka2 = str_key("a");
            let ga = lin_map_get(m, ka2);
            assert!(!ga.is_null());
            assert_eq!((*ga).tag, TAG_INT32);
            assert_eq!((*ga).payload as u32 as i32, 7);
            lin_string_release(ka2);

            let kb2 = str_key("b");
            let gb = lin_map_get(m, kb2);
            assert!(!gb.is_null());
            assert_eq!((*gb).tag, TAG_STR);
            let s = (*gb).payload as *const LinString;
            assert_eq!((*s).as_str(), "hello");
            lin_string_release(kb2);

            assert_eq!(lin_map_length(m), 2);
            lin_map_release(m);
        }
    }

    #[test]
    fn many_string_values_no_leak_after_release() {
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_STRING);
            let mut handles: Vec<*mut LinString> = Vec::new();
            for i in 0..30i32 {
                let k = str_key(&format!("k{i}"));
                let (sv, v) = str_tagged_val(&format!("v{i}"));
                lin_map_set(m, k, &v);
                lin_string_release(k);
                assert_eq!((*sv).refcount, 2, "value held by map + our handle");
                handles.push(sv);
            }
            lin_map_release(m);
            for sv in handles {
                assert_eq!((*sv).refcount, 1, "map over-retained or leaked a value");
                lin_string_release(sv);
            }
        }
    }

    #[test]
    fn map_eq_structural_order_independent() {
        unsafe {
            let a = lin_map_alloc(0, KEY_KIND_STRING);
            let b = lin_map_alloc(0, KEY_KIND_STRING);
            for i in 0..30i32 {
                let k = str_key(&format!("k{i}"));
                let v = int_val(i);
                lin_map_set(a, k, &v);
                lin_string_release(k);
            }
            for i in (0..30i32).rev() {
                let k = str_key(&format!("k{i}"));
                let v = int_val(i);
                lin_map_set(b, k, &v);
                lin_string_release(k);
            }
            assert_eq!(lin_map_eq(a, b), 1, "same content diff order should be equal");
            let k = str_key("k7");
            let v = int_val(999);
            lin_map_set(b, k, &v);
            lin_string_release(k);
            assert_eq!(lin_map_eq(a, b), 0, "differing value should be unequal");
            lin_map_release(a);
            lin_map_release(b);
        }
    }

    #[test]
    fn map_eq_len_and_keykind() {
        unsafe {
            let a = lin_map_alloc(0, KEY_KIND_STRING);
            let b = lin_map_alloc(0, KEY_KIND_STRING);
            let k = str_key("x");
            let v = int_val(1);
            lin_map_set(a, k, &v);
            lin_string_release(k);
            assert_eq!(lin_map_eq(a, b), 0, "different lengths unequal");
            let c = lin_map_alloc(0, KEY_KIND_INT);
            assert_eq!(lin_map_eq(a, c), 0, "string vs int map unequal");
            lin_map_release(a);
            lin_map_release(b);
            lin_map_release(c);
        }
    }

    #[test]
    fn map_eq_swiss_int_vs_dense() {
        unsafe {
            let swiss = lin_map_alloc(0, KEY_KIND_INT);
            let dense = lin_map_alloc(0, KEY_KIND_DENSE);
            for (k, v) in [(3i64, 10), (5, 20), (70, 30)] {
                lin_map_set_int(swiss, k, &int_val(v));
                lin_map_set_int(dense, k, &int_val(v));
            }
            assert_eq!((*swiss).key_kind, KEY_KIND_INT);
            assert_eq!((*dense).key_kind, KEY_KIND_DENSE);
            assert_eq!(lin_map_eq(swiss, dense), 1);
            assert_eq!(lin_map_eq(dense, swiss), 1);
            lin_map_set_int(dense, 5, &int_val(99));
            assert_eq!(lin_map_eq(swiss, dense), 0);
            assert_eq!(lin_map_eq(dense, swiss), 0);
            lin_map_release(swiss);
            lin_map_release(dense);

            let neg = lin_map_alloc(0, KEY_KIND_INT);
            let dense2 = lin_map_alloc(0, KEY_KIND_DENSE);
            lin_map_set_int(neg, -1, &int_val(1));
            lin_map_set_int(dense2, 1, &int_val(1));
            assert_eq!(lin_map_eq(neg, dense2), 0);
            assert_eq!(lin_map_eq(dense2, neg), 0);
            lin_map_release(neg);
            lin_map_release(dense2);

            let sm = lin_map_alloc(0, KEY_KIND_STRING);
            let d3 = lin_map_alloc(0, KEY_KIND_DENSE);
            let k = str_key("x");
            lin_map_set(sm, k, &int_val(1));
            lin_string_release(k);
            lin_map_set_int(d3, 1, &int_val(1));
            assert_eq!(lin_map_eq(sm, d3), 0);
            assert_eq!(lin_map_eq(d3, sm), 0);
            lin_map_release(sm);
            lin_map_release(d3);
        }
    }

    #[test]
    fn map_merge_overwrites() {
        unsafe {
            let dst = lin_map_alloc(0, KEY_KIND_STRING);
            let src = lin_map_alloc(0, KEY_KIND_STRING);
            let ka = str_key("a"); let va = int_val(1); lin_map_set(dst, ka, &va); lin_string_release(ka);
            let kb = str_key("b"); let vb = int_val(2); lin_map_set(dst, kb, &vb); lin_string_release(kb);
            let kb2 = str_key("b"); let vb2 = int_val(20); lin_map_set(src, kb2, &vb2); lin_string_release(kb2);
            let kc = str_key("c"); let vc = int_val(3); lin_map_set(src, kc, &vc); lin_string_release(kc);
            lin_map_merge(dst, src);
            assert_eq!(lin_map_length(dst), 3);
            let kb3 = str_key("b");
            assert_eq!((*lin_map_get(dst, kb3)).payload as u32 as i32, 20, "b overwritten");
            lin_string_release(kb3);
            let kc2 = str_key("c");
            assert_eq!((*lin_map_get(dst, kc2)).payload as u32 as i32, 3, "c added");
            lin_string_release(kc2);
            lin_map_release(dst);
            lin_map_release(src);
        }
    }

    #[test]
    fn map_copy_except_excludes() {
        unsafe {
            let src = lin_map_alloc(0, KEY_KIND_STRING);
            for n in ["a", "b", "c", "d"] {
                let k = str_key(n); let v = int_val(1); lin_map_set(src, k, &v); lin_string_release(k);
            }
            let dst = lin_map_alloc(0, KEY_KIND_STRING);
            let ex_b = str_key("b");
            let ex_d = str_key("d");
            let excluded: [*const LinString; 2] = [ex_b as *const LinString, ex_d as *const LinString];
            lin_map_copy_except(dst, src, excluded.as_ptr(), 2);
            assert_eq!(lin_map_length(dst), 2, "b and d excluded");
            let ka = str_key("a"); assert!(!lin_map_get(dst, ka).is_null()); lin_string_release(ka);
            let kb = str_key("b"); assert!(lin_map_get(dst, kb).is_null(), "b excluded"); lin_string_release(kb);
            lin_string_release(ex_b);
            lin_string_release(ex_d);
            lin_map_release(src);
            lin_map_release(dst);
        }
    }

    /// Stress test: insert 10,000 string keys and verify all round-trip correctly after multiple grows.
    #[test]
    fn large_string_map_stress() {
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_STRING);
            let n = 10_000i32;
            for i in 0..n {
                let k = str_key(&format!("stop_{i:05}"));
                let v = int_val(i * 7);
                lin_map_set(m, k, &v);
                lin_string_release(k);
            }
            assert_eq!(lin_map_length(m), n as i64);
            for i in 0..n {
                let k = str_key(&format!("stop_{i:05}"));
                let got = lin_map_get(m, k);
                assert!(!got.is_null(), "stop_{i:05} missing");
                assert_eq!((*got).payload as u32 as i32, i * 7);
                lin_string_release(k);
            }
            // Miss
            let k = str_key("stop_99999");
            assert!(lin_map_get(m, k).is_null());
            lin_string_release(k);
            lin_map_release(m);
        }
    }

    /// Verify insertion order is preserved across grows.
    #[test]
    fn insertion_order_preserved() {
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_STRING);
            let keys = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta",
                        "iota", "kappa", "lambda", "mu", "nu", "xi", "omicron", "pi"];
            for (i, &kname) in keys.iter().enumerate() {
                let k = str_key(kname);
                let v = int_val(i as i32);
                lin_map_set(m, k, &v);
                lin_string_release(k);
            }
            let karr = lin_map_keys(m);
            assert_eq!((*karr).len, keys.len() as u64);
            for (i, &expected) in keys.iter().enumerate() {
                let elem = (*karr).data.add(i);
                assert_eq!((*elem).tag, TAG_STR);
                let s = (*elem).payload as *const LinString;
                assert_eq!((*s).as_str(), expected, "order mismatch at position {i}");
            }
            crate::array::lin_array_release(karr);
            lin_map_release(m);
        }
    }

    /// Collision stress: keys that map to the same h2 (7-bit hash) should still round-trip.
    #[test]
    fn h2_collision_stress() {
        unsafe {
            // Insert enough keys that h2 collisions are statistically guaranteed (pigeonhole).
            let m = lin_map_alloc(0, KEY_KIND_STRING);
            let n = 500i32; // 128 h2 values → guaranteed collisions
            for i in 0..n {
                let k = str_key(&format!("route_{i}"));
                let v = int_val(i);
                lin_map_set(m, k, &v);
                lin_string_release(k);
            }
            assert_eq!(lin_map_length(m), n as i64);
            for i in 0..n {
                let k = str_key(&format!("route_{i}"));
                let got = lin_map_get(m, k);
                assert!(!got.is_null(), "route_{i} missing");
                assert_eq!((*got).payload as u32 as i32, i);
                lin_string_release(k);
            }
            lin_map_release(m);
        }
    }

    // Test the nested dense-map pattern used by RAPTOR kConnections:
    // outer = { StopIndex (u32): { UInt8: LinMap* } }
    // Simulates setTrip / getJourneyLegs round-trip.
    #[test]
    fn nested_dense_map_round_trip() {
        unsafe {
            use crate::tagged::*;
            // Build outer dense map (kConnections)
            let outer = lin_map_alloc(1, KEY_KIND_DENSE);

            // Store inner maps at stop indices 0, 100, 5000.
            let stop_indices: &[i64] = &[0, 100, 5000];
            let mut inners: Vec<*mut LinMap> = Vec::new();
            for &stop in stop_indices {
                // Create inner dense map (round → tagged int value)
                let inner = lin_map_alloc(1, KEY_KIND_DENSE);
                inners.push(inner);
                // Store int 42 at round 1
                let v = TaggedVal { tag: TAG_INT32, _pad: [0; 7], payload: 42 };
                lin_map_set_int(inner, 1i64, &v);
                // Store inner in outer via a TaggedVal(TAG_MAP, inner)
                let tv_inner = TaggedVal { tag: TAG_MAP, _pad: [0; 7], payload: inner as u64 };
                lin_map_set_int(outer, stop, &tv_inner);
            }

            // Now retrieve each stop and verify inner map round-trip
            for (idx, &stop) in stop_indices.iter().enumerate() {
                let got = lin_map_get_int(outer, stop);
                assert!(!got.is_null(), "stop {} not found in outer dense map", stop);
                assert_eq!((*got).tag, TAG_MAP, "outer value should be TAG_MAP for stop {}", stop);
                let inner_ptr = (*got).payload as *const LinMap;
                assert!(!inner_ptr.is_null(), "inner map ptr null for stop {}", stop);
                assert_eq!(inner_ptr, inners[idx] as *const LinMap, "wrong inner map returned for stop {}", stop);
                // Check inner map has round 1
                let inner_got = lin_map_get_int(inner_ptr, 1i64);
                assert!(!inner_got.is_null(), "round 1 not found in inner map for stop {}", stop);
                assert_eq!((*inner_got).payload as i32, 42i32, "wrong value in inner map for stop {}", stop);
            }

            // Cleanup: release outer (its dense_set retained inners; release balances)
            // We must release the inners ourselves since they were passed to set but also still in inners vec.
            for inner in &inners {
                lin_map_release(*inner);
            }
            lin_map_release(outer);
        }
    }

    #[test]
    fn overwrite_with_own_sole_owned_string_value() {
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_STRING);
            let k = str_key("k");
            let v = str_key("heap value");
            let tv = TaggedVal { tag: TAG_STR, _pad: [0; 7], payload: v as u64 };
            lin_map_set(m, k, &tv);
            crate::string::lin_string_release(v);
            lin_map_set(m, k, lin_map_get(m, k));
            let p = lin_map_get(m, k);
            assert_eq!((*p).tag, TAG_STR);
            assert_eq!((*((*p).payload as *const LinString)).len, 10);
            assert_eq!((*((*p).payload as *const LinString)).refcount, 1);
            let bytes = b"kb";
            lin_map_set_bytes(m, bytes.as_ptr(), 2, lin_map_get(m, k));
            lin_map_set_bytes(m, bytes.as_ptr(), 2, lin_map_get_bytes(m, bytes.as_ptr(), 2));
            lin_map_release(m);
            crate::string::lin_string_release(k);
        }
    }

    #[test]
    fn int_and_dense_overwrite_with_own_sole_owned_value() {
        unsafe {
            for kind in [KEY_KIND_INT, KEY_KIND_DENSE] {
                let m = lin_map_alloc(0, kind);
                let v = str_key("heap value");
                let tv = TaggedVal { tag: TAG_STR, _pad: [0; 7], payload: v as u64 };
                lin_map_set_int(m, 3, &tv);
                crate::string::lin_string_release(v);
                lin_map_set_int(m, 3, lin_map_get_int(m, 3));
                let p = lin_map_get_int(m, 3);
                assert_eq!((*((*p).payload as *const LinString)).refcount, 1);
                assert_eq!((*((*p).payload as *const LinString)).len, 10);
                lin_map_release(m);
            }
        }
    }

    #[test]
    fn dense_spill_with_value_from_own_slot() {
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_DENSE);
            let v = str_key("heap value");
            let tv = TaggedVal { tag: TAG_STR, _pad: [0; 7], payload: v as u64 };
            lin_map_set_int(m, 1, &tv);
            crate::string::lin_string_release(v);
            lin_map_set_int(m, -5, lin_map_get_int(m, 1));
            assert_eq!((*m).key_kind, KEY_KIND_INT);
            assert_eq!((*m).len, 2);
            assert_eq!((*lin_map_get_int(m, -5)).tag, TAG_STR);
            assert_eq!((*lin_map_get_int(m, 1)).tag, TAG_STR);
            lin_map_release(m);
        }
    }

    #[test]
    fn new_tag_from_own_slot_switches_to_mixed() {
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_STRING);
            let k0 = str_key("k0");
            let k1 = str_key("k1");
            let k2 = str_key("k2");
            let (s, sv) = str_tagged_val("payload");
            lin_map_set(m, k0, &sv);
            lin_map_set(m, k1, &int_val(1));
            assert_eq!((*m).value_kind, VKIND_MIXED);
            lin_map_set(m, k2, lin_map_get(m, k0));
            assert_eq!((*lin_map_get(m, k2)).tag, TAG_STR);
            lin_map_release(m);
            for k in [k0, k1, k2] { crate::string::lin_string_release(k); }
            crate::string::lin_string_release(s);
        }
    }

    #[test]
    fn homogeneous_to_mixed_with_value_from_own_slot() {
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_STRING);
            let k0 = str_key("k0");
            let k1 = str_key("k1");
            lin_map_set(m, k0, &int_val(5));
            let tv = TaggedVal { tag: TAG_INT64, _pad: [0; 7], payload: 9 };
            lin_map_set(m, k1, &tv);
            lin_map_set(m, k0, lin_map_get(m, k1));
            assert_eq!((*lin_map_get(m, k0)).payload, 9);
            lin_map_release(m);
            crate::string::lin_string_release(k0);
            crate::string::lin_string_release(k1);
        }
    }

    #[test]
    fn mixed_set_from_own_slot_while_growing() {
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_STRING);
            let (s, sv) = str_tagged_val("payload");
            let k0 = str_key("k0");
            let ki = str_key("ki");
            lin_map_set(m, ki, &int_val(7));
            lin_map_set(m, k0, &sv);
            assert_eq!((*m).value_kind, VKIND_MIXED);
            for i in 1..64 {
                let k = str_key(&format!("k{}", i));
                lin_map_set(m, k, lin_map_get(m, k0));
                crate::string::lin_string_release(k);
            }
            assert_eq!((*m).len, 65);
            assert_eq!((*lin_map_get(m, k0)).tag, TAG_STR);
            lin_map_release(m);
            crate::string::lin_string_release(k0);
            crate::string::lin_string_release(ki);
            crate::string::lin_string_release(s);
        }
    }

    /// Get-set fusion reads/writes the raw slot payload under the STATIC element tag. A map
    /// decoded from JSON (zero-copy) holds TAG_FLOAT64 payloads even when the static type is
    /// `{ String: Float32 }`; the upsert must re-tag the map to TAG_FLOAT32 (f32 bits) instead of
    /// converting it to MIXED (24-byte slots) while codegen still writes 8 bytes at slot+8.
    #[test]
    fn upsert_slot_bytes_normalizes_float64_map_to_float32() {
        use crate::tagged::{TAG_FLOAT32, TAG_FLOAT64};
        unsafe {
            let m = lin_map_alloc(4, KEY_KIND_STRING);
            let k = str_key("a");
            let v = TaggedVal { tag: TAG_FLOAT64, _pad: [0; 7], payload: 1.5f64.to_bits() };
            lin_map_set(m, k, &v);
            assert_eq!((*m).value_kind, TAG_FLOAT64 as u32);
            let mut is_new = 0u8;
            let slot = lin_map_upsert_slot_bytes(m, b"a".as_ptr(), 1, TAG_FLOAT32, &mut is_new);
            assert_eq!(is_new, 0);
            assert_eq!((*m).value_kind, TAG_FLOAT32 as u32, "must stay homogeneous, not MIXED");
            let payload = *(slot.add(SLOT_VAL_OFF) as *const u64);
            assert_eq!(f32::from_bits(payload as u32), 1.5f32, "payload must be re-encoded as f32 bits");
            // The fused write (8 bytes at slot+8) then lands in a correctly-sized slot.
            *(slot.add(SLOT_VAL_OFF) as *mut u64) = 2.5f32.to_bits() as u64;
            let got = lin_map_get_bytes(m, b"a".as_ptr(), 1);
            assert_eq!((*got).tag, TAG_FLOAT32);
            assert_eq!(f32::from_bits((*got).payload as u32), 2.5f32);
            // And the reverse: a Float32 map upserted under Float64 widens exactly.
            let _ = lin_map_upsert_slot_bytes(m, b"a".as_ptr(), 1, TAG_FLOAT64, &mut is_new);
            assert_eq!((*m).value_kind, TAG_FLOAT64 as u32);
            let got = lin_map_get_bytes(m, b"a".as_ptr(), 1);
            assert_eq!(f64::from_bits((*got).payload), 2.5f64);
            lin_map_release(m);
        }
    }
    /// The scalar fast paths of `lin_map_set` / `lin_map_set_int` insert, overwrite and cross the
    /// growth threshold (falling back to the general path) without disturbing insertion order.
    #[test]
    fn scalar_fast_paths_keep_order_and_cross_growth() {
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_STRING);
            let mut keys = Vec::new();
            for i in 0..200 {
                let k = str_key(&format!("key{i}"));
                LinString::get_or_init_hash(k);
                lin_map_set(m, k, &int_val(i));
                keys.push(k);
            }
            for (i, &k) in keys.iter().enumerate() {
                lin_map_set(m, k, &int_val(i as i32 + 1000));
            }
            assert_eq!((*m).len, 200);
            for (i, &k) in keys.iter().enumerate() {
                assert_eq!((*lin_map_get(m, k)).payload, i as u64 + 1000);
                assert_eq!(*(*m).order.add(i), k as u64);
            }
            lin_map_release(m);
            for k in keys {
                crate::string::lin_string_release(k);
            }

            let m = lin_map_alloc(0, KEY_KIND_INT);
            for i in 0..300i64 {
                lin_map_set_int(m, i * 7 - 50, &int_val(i as i32));
            }
            for i in 0..300i64 {
                lin_map_set_int(m, i * 7 - 50, &int_val(i as i32 + 5));
            }
            assert_eq!((*m).len, 300);
            for i in 0..300i64 {
                assert_eq!((*lin_map_get_int(m, i * 7 - 50)).payload, i as u64 + 5);
                assert_eq!(*(*m).order.add(i as usize), (i * 7 - 50) as u64);
            }
            assert!(lin_map_get_int(m, 1).is_null());
            lin_map_release(m);
        }
    }

    /// A scalar of another tag, or a heap value, into a homogeneous scalar map still upgrades the
    /// map to MIXED through the general path.
    #[test]
    fn scalar_fast_path_declines_mismatched_tags() {
        unsafe {
            let m = lin_map_alloc(0, KEY_KIND_INT);
            lin_map_set_int(m, 1, &int_val(1));
            lin_map_set_int(m, 2, &int_val(2));
            let (s, sv) = str_tagged_val("x");
            lin_map_set_int(m, 3, &sv);
            assert_eq!((*m).value_kind, VKIND_MIXED);
            assert_eq!((*lin_map_get_int(m, 1)).tag, TAG_INT32);
            assert_eq!((*lin_map_get_int(m, 3)).tag, TAG_STR);
            lin_map_set_int(m, 3, &int_val(9));
            assert_eq!((*lin_map_get_int(m, 3)).payload, 9);
            lin_map_release(m);
            crate::string::lin_string_release(s);
        }
    }

    #[test]
    fn get_int_into_matches_get_int_for_every_layout() {
        unsafe {
            for kind in [KEY_KIND_INT, KEY_KIND_DENSE] {
                let m = lin_map_alloc(0, kind);
                for i in 0..40i64 {
                    lin_map_set_int(m, i * 3, &int_val(i as i32));
                }
                let mut out = TaggedVal { tag: TAG_NULL, _pad: [0; 7], payload: 0 };
                for i in 0..130i64 {
                    let a = lin_map_get_int(m, i);
                    let b = lin_map_get_int_into(m, i, &mut out);
                    assert_eq!(a.is_null(), b.is_null(), "key {i}");
                    if !a.is_null() {
                        assert_eq!(((*a).tag, (*a).payload), ((*b).tag, (*b).payload));
                    }
                }
                let (s, sv) = str_tagged_val("mix");
                lin_map_set_int(m, 1, &sv);
                let b = lin_map_get_int_into(m, 3, &mut out);
                assert_eq!((*b).payload, 1);
                assert!(!std::ptr::eq(b, &out));
                lin_map_release(m);
                crate::string::lin_string_release(s);
            }
        }
    }

    /// The fused read-modify-write holds a bare 8-byte payload slot, so a MIXED map, a map of another
    /// value tag, or a map of the wrong key kind gets no slot and is left untouched.
    #[test]
    fn upsert_slot_declines_maps_it_cannot_hold_as_bare_payloads() {
        use crate::tagged::TAG_INT64;
        unsafe {
            let mut is_new = 7u8;
            let mixed = lin_map_alloc(0, KEY_KIND_STRING);
            let ka = str_key("a");
            let (s, sv) = str_tagged_val("x");
            lin_map_set(mixed, ka, &int_val(1));
            lin_map_set(mixed, ka, &sv);
            assert_eq!((*mixed).value_kind, VKIND_MIXED);
            assert!(lin_map_upsert_slot(mixed, ka, TAG_INT32, &mut is_new).is_null());
            assert_eq!(is_new, 0);
            assert_eq!((*mixed).len, 1);

            let other = lin_map_alloc(0, KEY_KIND_STRING);
            lin_map_set(other, ka, &int_val(1));
            assert!(lin_map_upsert_slot(other, ka, TAG_INT64, &mut is_new).is_null());
            assert_eq!((*other).value_kind, TAG_INT32 as u32);
            assert_eq!((*other).len, 1);

            let int_keyed = lin_map_alloc(0, KEY_KIND_INT);
            assert!(lin_map_upsert_slot(int_keyed, ka, TAG_INT32, &mut is_new).is_null());
            assert!(lin_map_upsert_slot(std::ptr::null_mut(), ka, TAG_INT32, &mut is_new).is_null());

            let fresh = lin_map_alloc(0, KEY_KIND_STRING);
            let slot = lin_map_upsert_slot(fresh, ka, TAG_INT32, &mut is_new);
            assert!(!slot.is_null());
            assert_eq!(is_new, 1);
            assert_eq!((*fresh).len, 1);
            let again = lin_map_upsert_slot(fresh, ka, TAG_INT32, &mut is_new);
            assert_eq!((again, is_new), (slot, 0));

            lin_map_release(mixed);
            lin_map_release(other);
            lin_map_release(int_keyed);
            lin_map_release(fresh);
            crate::string::lin_string_release(ka);
            crate::string::lin_string_release(s);
        }
    }

    #[test]
    fn upsert_slot_int_declines_what_it_cannot_hold_and_fuses_the_rest() {
        use crate::tagged::TAG_INT64;
        unsafe {
            let mut is_new = 7u8;
            let (s, sv) = str_tagged_val("x");
            let mixed = lin_map_alloc(0, KEY_KIND_INT);
            lin_map_set_int(mixed, 1, &int_val(1));
            lin_map_set_int(mixed, 2, &sv);
            assert_eq!((*mixed).value_kind, VKIND_MIXED);
            assert!(lin_map_upsert_slot_int(mixed, 1, TAG_INT32, &mut is_new).is_null());
            assert_eq!((is_new, (*mixed).len), (0, 2));

            let other = lin_map_alloc(0, KEY_KIND_INT);
            lin_map_set_int(other, 1, &int_val(1));
            assert!(lin_map_upsert_slot_int(other, 1, TAG_INT64, &mut is_new).is_null());
            assert_eq!((*other).value_kind, TAG_INT32 as u32);

            let string_keyed = lin_map_alloc(0, KEY_KIND_STRING);
            assert!(lin_map_upsert_slot_int(string_keyed, 1, TAG_INT32, &mut is_new).is_null());
            let dense = lin_map_alloc(0, KEY_KIND_DENSE);
            assert!(lin_map_upsert_slot_int(dense, 1, TAG_INT32, &mut is_new).is_null());
            assert!(lin_map_upsert_slot_int(std::ptr::null_mut(), 1, TAG_INT32, &mut is_new).is_null());

            let fresh = lin_map_alloc(0, KEY_KIND_INT);
            let mut slots = Vec::new();
            for k in [-5i64, 0, 9, 1 << 40] {
                let slot = lin_map_upsert_slot_int(fresh, k, TAG_INT32, &mut is_new);
                assert!(!slot.is_null());
                assert_eq!(is_new, 1);
                slots.push((k, slot));
            }
            assert_eq!((*fresh).len, 4);
            for k in [-5i64, 0, 9, 1 << 40] {
                let slot = lin_map_upsert_slot_int(fresh, k, TAG_INT32, &mut is_new);
                assert_eq!(is_new, 0);
                let pos = slots.iter().position(|(kk, _)| *kk == k).unwrap();
                assert_eq!(*(*fresh).order.add(pos), k as u64);
                assert_eq!(slot, slots[pos].1);
            }

            lin_map_release(mixed);
            lin_map_release(other);
            lin_map_release(string_keyed);
            lin_map_release(dense);
            lin_map_release(fresh);
            crate::string::lin_string_release(s);
        }
    }

    #[test]
    fn int_key_hash_spreads_sequential_and_strided_keys() {
        for stride in [1u64, 5, 16, 1024] {
            let mut idx = std::collections::HashSet::new();
            let mut ctl = std::collections::HashSet::new();
            for i in 0..4096u64 {
                let h = int_key_hash(i * stride);
                idx.insert(h & 0x1fff);
                ctl.insert(h >> 57);
            }
            assert!(idx.len() > 2950, "stride {stride}: index bits cluster ({})", idx.len());
            assert_eq!(ctl.len(), 128, "stride {stride}");
        }
    }

    fn next_random(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    /// The group probe returns the slot a byte-at-a-time linear probe does, over tables full of
    /// repeated control bytes, long runs and probes that wrap.
    #[test]
    fn probe_ctrl_matches_a_bytewise_probe() {
        let mut state = 0x1234_5678_9abc_def1u64;
        for round in 0..40_000 {
            let cap = 1usize << (1 + round % 9);
            let mask = cap - 1;
            let empties = 1 + next_random(&mut state) as usize % (1 + cap / [2, 4, 8, 64][round / 9 % 4]);
            let mut ctrl: Vec<u8> = (0..cap).map(|_| 0x80 | (next_random(&mut state) % 3) as u8).collect();
            for _ in 0..empties {
                ctrl[next_random(&mut state) as usize % cap] = CTRL_EMPTY;
            }
            let h2 = 0x80 | (next_random(&mut state) % 3) as u8;
            let home = next_random(&mut state) as usize & mask;
            let target = if round % 2 == 0 { next_random(&mut state) as usize & mask } else { cap };
            let expected = (0..cap)
                .map(|step| (home + step) & mask)
                .find(|&i| ctrl[i] == CTRL_EMPTY || ctrl[i] == h2 && i == target)
                .unwrap();
            let mut tried = Vec::new();
            let got = unsafe {
                probe_ctrl(ctrl.as_ptr(), mask, h2, home, |i| {
                    tried.push(i);
                    i == target
                })
            };
            assert_eq!(got, expected, "cap {cap} home {home} ctrl {ctrl:?}");
            let candidates: Vec<usize> = (0..cap)
                .map(|step| (home + step) & mask)
                .take_while(|&i| ctrl[i] != CTRL_EMPTY)
                .filter(|&i| ctrl[i] == h2)
                .take(tried.len())
                .collect();
            assert_eq!(tried, candidates);
        }
    }

    #[test]
    fn bytes_eq_agrees_with_slice_equality() {
        for len in 0..40usize {
            let a: Vec<u8> = (0..len as u8).collect();
            assert!(bytes_eq(&a, &a.clone()));
            assert!(!bytes_eq(&a, &[&a[..], b"x"].concat()));
            for at in 0..len {
                let mut b = a.clone();
                b[at] ^= 0x40;
                assert!(!bytes_eq(&a, &b), "len {len} at {at}");
            }
        }
    }

    /// Random stores, lookups and removals through every String entry point, against a list of
    /// pairs kept in insertion order.
    #[test]
    fn a_string_map_holds_what_a_list_of_pairs_holds() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for round in 0..300 {
            unsafe {
                let span = [3, 12, 40, 200, 1500][round % 5];
                let name = |n: u64| {
                    let pad = [0usize, 1, 5, 7, 15, 28, 97][n as usize % 7];
                    if n == 0 { String::new() } else { format!("{}{n}", "k".repeat(pad)) }
                };
                let map = lin_map_alloc(0, KEY_KIND_STRING);
                let mut pairs: Vec<(String, i32)> = Vec::new();
                for step in 0..span * 3 {
                    let text = name(next_random(&mut state) % span);
                    let key = str_key(&text);
                    let at = pairs.iter().position(|(k, _)| *k == text);
                    let value = step as i32;
                    match next_random(&mut state) % 9 {
                        0 | 1 => {
                            lin_map_set(map, key, &int_val(value));
                            match at {
                                Some(i) => pairs[i].1 = value,
                                None => pairs.push((text.clone(), value)),
                            }
                        }
                        2 => {
                            lin_map_set_bytes(map, text.as_ptr(), text.len() as u32, &int_val(value));
                            match at {
                                Some(i) => pairs[i].1 = value,
                                None => pairs.push((text.clone(), value)),
                            }
                        }
                        3 | 4 => {
                            let mut is_new = 9u8;
                            // The byte form declines "".
                            let slot = if step % 2 == 0 || text.is_empty() {
                                lin_map_upsert_slot(map, key, TAG_INT32, &mut is_new)
                            } else {
                                lin_map_upsert_slot_bytes(map, text.as_ptr(), text.len() as u32, TAG_INT32, &mut is_new)
                            };
                            assert!(!slot.is_null());
                            assert_eq!(is_new != 0, at.is_none());
                            *(slot.add(SLOT_VAL_OFF) as *mut u64) = value as u32 as u64;
                            match at {
                                Some(i) => pairs[i].1 = value,
                                None => pairs.push((text.clone(), value)),
                            }
                        }
                        5 => {
                            remove_string_key(map, key);
                            if let Some(i) = at {
                                pairs.remove(i);
                            }
                        }
                        _ => {
                            let expected = at.map(|i| pairs[i].1 as u32 as u64);
                            assert_eq!(map_value(map, key).map(|v| v.payload), expected, "{text}");
                            assert_eq!(map_value_bytes(map, text.as_ptr(), text.len() as u32).map(|v| v.payload), expected);
                            assert_eq!(lin_map_has(map, key) != 0, at.is_some());
                        }
                    }
                    crate::string::lin_string_release(key);
                }
                assert_eq!((*map).len as usize, pairs.len());
                for (i, (text, value)) in pairs.iter().enumerate() {
                    let stored = *(*map).order.add(i) as *const LinString;
                    let bytes = std::slice::from_raw_parts((*stored).data.as_ptr(), (*stored).len as usize);
                    assert_eq!(bytes, text.as_bytes());
                    assert_eq!(map_value(map, stored).unwrap().payload, *value as u32 as u64);
                }
                lin_map_release(map);
            }
        }
    }
}
